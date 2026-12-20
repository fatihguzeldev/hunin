import cProfile
import importlib.util
import json
import os
from pathlib import Path
import platform
import runpy
import sys
import time
import traceback


def code_key(code):
    if isinstance(code, str):
        return ("builtin", code)
    return ("python", code.co_filename, code.co_firstlineno, code.co_name)


def export(profiler, stream):
    entries = profiler.getstats()
    identities = {}
    object_identities = {}
    for index, entry in enumerate(entries):
        identities.setdefault(code_key(entry.code), []).append(index)
        object_identities.setdefault(id(entry.code), []).append(index)
    stream.write('{"functions":[')
    resolution_counts = {}
    for index, entry in enumerate(entries):
        code = entry.code
        function = {
            "id": index,
            "name": code if isinstance(code, str) else code.co_name,
            "file": None if isinstance(code, str) else code.co_filename,
            "line": None if isinstance(code, str) else code.co_firstlineno,
            "builtin": isinstance(code, str),
            "calls": entry.callcount,
            "recursive_calls": entry.reccallcount,
            "total_seconds": entry.totaltime,
            "self_seconds": entry.inlinetime,
            "callees": [],
        }
        for call in entry.calls or []:
            targets = object_identities.get(id(call.code), [])
            resolution = "object_identity"
            if len(targets) != 1 and isinstance(call.code, str):
                targets = identities.get(code_key(call.code), [])
                resolution = (
                    "unique_builtin_name"
                    if len(targets) == 1
                    else "missing_aggregate"
                    if not targets
                    else "ambiguous_builtin_name"
                )
            elif len(targets) != 1:
                resolution = "missing_code_object" if not targets else "ambiguous_code_object"
            resolution_counts[resolution] = resolution_counts.get(resolution, 0) + 1
            function["callees"].append(
                {
                    "callee": targets[0] if len(targets) == 1 else None,
                    "callee_resolution": resolution,
                    "callee_code": list(code_key(call.code)),
                    "calls": call.callcount,
                    "recursive_calls": call.reccallcount,
                    "total_seconds": call.totaltime,
                    "self_seconds": call.inlinetime,
                }
            )
        if index:
            stream.write(",")
        json.dump(function, stream, allow_nan=False, separators=(",", ":"))
    header = {
        "runtime": platform.python_implementation().lower(),
        "version": platform.python_version(),
        "vm_version": list(sys.pypy_version_info)
        if hasattr(sys, "pypy_version_info")
        else list(sys.version_info),
        "pid": os.getpid(),
        "callee_resolution_counts": resolution_counts,
        "thread_coverage": "unknown",
        "timer": "cProfile default timer",
        "units": {
            "total_seconds": "profiler elapsed seconds",
            "self_seconds": "profiler elapsed seconds",
        },
    }
    stream.write("],")
    stream.write(json.dumps(header, allow_nan=False)[1:])


def main():
    expected = os.environ.get("HUNIN_PYTHON_IMPLEMENTATION")
    if expected and sys.implementation.name != expected:
        raise RuntimeError(f"expected {expected}, got {sys.implementation.name}")
    control_token = os.environ["HUNIN_CONTROL_TOKEN"]
    finalize_gate = os.environ.get("HUNIN_FINALIZE_GATE") == "1"
    control_write, control_flush = sys.stdout.write, sys.stdout.flush
    control_read = sys.stdin.readline

    def control_line(name):
        control_write(name + " " + control_token + "\n")
        control_flush()

    if os.environ.get("HUNIN_CONTROL_PROTOCOL") == "nonce-start-lines":
        control_line("HUNIN_STARTED")
    project = sys.argv[1] == "--project"
    if project:
        del sys.argv[1]
    workload, profile_path, report_path = [Path(p) for p in sys.argv[1:4]]
    if not all(p.is_absolute() for p in [workload, profile_path, report_path]):
        raise ValueError("helper paths must be absolute")
    sdk_probe = sys.argv[4:5] == ["--sdk-v1"]
    if sdk_probe:
        from hunin import Hunin
    profiler = cProfile.Profile()
    start_before_ns = start_after_ns = stop_ns = None
    control_line("HUNIN_READY")
    command = control_read().rstrip("\r\n")
    output = None
    application_error = None
    outcome = "stopped_before_work"
    work_start_ns = None
    work_end_ns = None
    try:
        if command == "HUNIN_GO":
            sys.path.insert(0, str(workload.parent))
            if project:
                verify = runpy.run_path(str(Path(__file__).with_name("hunin-project.py")))["verify"]
            if sdk_probe:
                probe = runpy.run_path(str(workload))["run"]
                recorder = Hunin()
            if project:
                verify(required=False)
            start_before_ns = time.perf_counter_ns()
            profiler.enable()
            work_start_ns = start_after_ns = time.perf_counter_ns()
            try:
                if sdk_probe:
                    output = probe(recorder)
                elif sys.argv[4:5] == ["--script"]:
                    sys.argv = [str(workload), *sys.argv[5:]]
                    try:
                        runpy.run_path(str(workload), run_name="__main__")
                    except SystemExit as exit_result:
                        if exit_result.code not in (None, 0):
                            raise
                else:
                    spec = importlib.util.spec_from_file_location(
                        "hunin_prepared_workload", workload
                    )
                    module = importlib.util.module_from_spec(spec)
                    sys.modules[spec.name] = module
                    # load this file even when a same-size edit still matches cached bytecode.
                    code = compile(workload.read_bytes(), str(workload), "exec", dont_inherit=True)
                    exec(code, module.__dict__)
                    output = module.run()
            finally:
                work_end_ns = time.perf_counter_ns()
                profiler.disable()
                stop_ns = time.perf_counter_ns()
            if sdk_probe:
                output = recorder.finish(output)
            if project:
                verify(required=True)
            outcome = "completed"
        elif command not in ["HUNIN_STOP", ""]:
            raise ValueError("invalid prepared-work gate command")
    except BaseException:
        outcome = "application_failed"
        application_error = traceback.format_exc()
    with profile_path.open("x") as stream:
        export(profiler, stream)
        stream.flush()
        os.fsync(stream.fileno())
    with report_path.open("x", encoding="utf-8") as stream:
        json.dump(
            {
                "outcome": outcome,
                "output": output,
                "application_error": application_error,
                "helper_clock": "time.perf_counter_ns",
                "start_before_ns": start_before_ns,
                "start_after_ns": start_after_ns,
                "stop_ns": stop_ns,
                "work_start_ns": work_start_ns,
                "work_end_ns": work_end_ns,
            },
            stream,
            ensure_ascii=False,
            separators=(",", ":"),
            allow_nan=False,
        )
        stream.flush()
        os.fsync(stream.fileno())
    if finalize_gate:
        control_line("HUNIN_WORK_COMPLETE")
        finish = control_read().rstrip("\r\n")
        if finish not in ["HUNIN_EXIT", "HUNIN_STOP", ""]:
            raise ValueError("invalid finalize gate command")
    return 1 if application_error else 0


if __name__ == "__main__":
    sys.exit(main())
