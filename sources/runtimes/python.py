"""Run a Python script with call profiling, wall sampling or PyPy JIT notifications."""

import itertools
import json
import os
import runpy
import sys
import threading
import time
import weakref
from pathlib import Path

import _hunin_gate as gate

script = Path(sys.argv[1]).resolve()
sys.argv = sys.argv[1:]
jit = None
if os.environ.get("HUNIN_PYPY_JIT") == "1":
    try:
        import _hunin_jit as jit
    except ImportError:
        sys.path[0] = str(script.parent)
        gate.unavailable("pypy.jit", "PyPy JIT hooks unavailable")
sys.path[0] = str(script.parent)
sink = open(os.environ["HUNIN_STREAM"], "a", encoding="utf8", buffering=1)
name = os.environ["HUNIN_FUNCTION"]
period = int(os.environ["HUNIN_INTERVAL_MS"]) / 1000
stop = threading.Event()
root = os.getpid()
active = False
locations = {}
events = []
dropped = omitted_calls = 0
samples = sample_bytes = 0
sampler_error = None
workers = itertools.count(1)
local = threading.local()
lock = threading.Lock()
codes = {}
instances = itertools.count(1)
native_tid = getattr(threading, "get_native_id", lambda: None)
jit_api = getattr(sys, "_jit", None)


def identity_for(item, table, counter):
    # Compare identities without invoking user equality or retaining the
    # target's code and Thread instances. Object addresses can be reused.
    key = id(item)
    if key not in table or table[key][0]() is not item:

        def forget(reference):
            if key in table and table[key][0] is reference:
                del table[key]

        table[key] = weakref.ref(item, forget), next(counter)
    return table[key][1]


def code_instance(code):
    return identity_for(code, codes, instances)


def jit_settings():
    # These describe interpreter settings only. The callback runs outside
    # the measured frame and cannot prove a JIT executed that frame.
    if jit_api is None:
        return None
    return {"available": jit_api.is_available(), "enabled": jit_api.is_enabled()}


settings = jit_settings()


def count(frame, event, arg):
    global dropped, omitted_calls
    if not active or os.getpid() != root:
        return
    code = frame.f_code
    native = event.startswith("c_")
    function = getattr(arg, "__name__", None) if native else code.co_name
    selected = function == name
    if not selected and not (native and code.co_name == name):
        return
    with lock:
        if not active:
            return
        if not hasattr(local, "worker"):
            local.worker = next(workers)
        identity = code_instance(code)
        module = getattr(arg, "__module__", None) if native else None
        qualname = getattr(arg, "__qualname__", None) if native else None
        if selected and event in ("call", "c_call"):
            key = (
                code.co_filename,
                code.co_firstlineno,
                local.worker,
                event,
                identity,
                module,
                qualname,
            )
            if len(locations) < 8192 or key in locations:
                locations[key] = locations.get(key, 0) + 1
            else:
                omitted_calls += 1
        if len(events) == 8192:
            dropped += 1
            return
        stamp = time.monotonic_ns()
        caller = frame if native else frame.f_back
        edge = None
        if caller is not None:
            edge = dict(
                name=caller.f_code.co_name,
                file=caller.f_code.co_filename,
                line=caller.f_lineno,
                code_instance=code_instance(caller.f_code),
            )
        events.append(
            dict(
                kind="event",
                name=event,
                function=function,
                selected=selected,
                file=code.co_filename,
                line=frame.f_lineno,
                definition=code.co_firstlineno,
                worker=local.worker,
                frame_code_instance=identity,
                domain="native_call" if native else "python_frame",
                native_module=module,
                native_qualname=qualname,
                native_tid=native_tid(),
                ident=str(threading.get_ident()),
                caller=edge,
                runtime="native" if native else sys.implementation.name,
                sequence=len(events) + 1,
                source_ns=stamp,
                clock="time.monotonic_ns",
            )
        )


def encode(**row):
    return json.dumps(dict(row, pid=os.getpid())) + "\n"


def emit(**row):
    sink.write(encode(**row))


def sample():
    global sampler_error, dropped
    numbers = {}
    try:
        released.wait()
        while not stop.wait(period):
            if getattr(sys, "_current_frames", None) is not snapshot:
                sampler_error = "thread snapshot hook changed"
                dropped += 1
                return
            sample_once(numbers)
    except BaseException as error:
        sampler_error = type(error).__name__
        dropped += 1


def sample_once(numbers):
    global samples, sample_bytes
    before = {t.ident: t for t in threading.enumerate()}
    stamp = time.monotonic_ns()
    seen = snapshot()
    seen.pop(threading.get_ident(), None)
    after = {t.ident: t for t in threading.enumerate()}
    for ident, frame in seen.items():
        thread = before.get(ident)
        if thread is None or thread is not after.get(ident):
            # An untracked or exiting OS thread has no proven lifetime.
            worker = next(workers)
            thread = None
        else:
            worker = identity_for(thread, numbers, workers)
        frames = []
        while frame is not None and len(frames) < 512:
            code = frame.f_code
            frames.append(
                dict(
                    name=code.co_name,
                    file=code.co_filename,
                    line=frame.f_lineno,
                    code_instance=code_instance(code),
                    domain="python_frame",
                )
            )
            frame = frame.f_back
        line = encode(
            sequence=samples + 1,
            name="wall",
            kind="sample",
            unit="count",
            value=1,
            worker=str(worker),
            ident=str(ident),
            native_tid=getattr(thread, "native_id", None),
            lifetime="thread object" if thread is not None else "single snapshot",
            interpreter=sys.implementation.name,
            jit_settings=settings,
            source_ns=stamp,
            stack=frames[::-1],
            truncated=frame is not None,
        )
        # dumps produces ASCII. Reserve room for the closing report.
        size = len(line) + len(os.linesep) - 1
        if sample_bytes + size > 15 << 20:
            raise OverflowError("wall sample byte limit")
        sink.write(line)
        sample_bytes += size
        samples += 1


if jit:
    # PyPy has no getters to restore prior hooks after a partial install.
    # Decline before changing anything if any required setter is missing.
    if not all(
        callable(getattr(jit.pypyjit, hook, None))
        for hook in ("set_compile_hook", "set_abort_hook", "set_trace_too_long_hook")
    ):
        gate.unavailable("pypy.jit", "PyPy JIT hooks unavailable")
    jit.arm(sink)
elif name:
    thread_profile = getattr(threading, "getprofile", None)
    if sys.getprofile() is not None or (
        thread_profile and thread_profile() is not None
    ):
        gate.unavailable("python.calls", "existing Python profiler")
    native_sum = False

    def probe(frame, event, arg):
        global native_sum
        if event == "c_call" and arg is sum:
            native_sum = True

    try:
        # Probe the actual interpreter, as builtins are not necessarily native.
        sys.setprofile(probe)
        sum(())
        sys.setprofile(count)
        if thread_profile:
            threading.setprofile(count)
        if sys.getprofile() is not count or (thread_profile and thread_profile() is not count):
            raise RuntimeError("profiling hook not installed")
    except Exception:
        if sys.getprofile() is probe or sys.getprofile() is count:
            sys.setprofile(None)
        if thread_profile and thread_profile() is count:
            threading.setprofile(None)
        gate.unavailable("python.calls", "Python profiling hook unavailable")
else:
    snapshot = getattr(sys, "_current_frames", None)
    released = threading.Event()
    try:
        if threading.get_ident() not in snapshot():
            raise RuntimeError("current thread not visible")
        sampler = threading.Thread(target=sample, daemon=True)
        sampler.start()
    except Exception:
        stop.set()
        released.set()
        gate.unavailable("python.wall", "Python thread snapshots unavailable")

gate.wait()
begin = time.monotonic_ns()
if jit:
    jit.begin = begin
elif name:
    active = True
else:
    released.set()
completed = False
try:
    runpy.run_path(str(script), run_name="__main__")
    completed = True
except SystemExit:
    # A script can finish via sys.exit(main()). Record the closed interval
    # independently of the exit status checked by the coordinator.
    completed = True
    raise
finally:
    active = False
    if jit:
        jit.finish(completed)
    elif name:
        main_valid = sys.getprofile() is count
        if main_valid:
            sys.setprofile(None)
        workers_valid = thread_profile is not None and thread_profile() is count
        if workers_valid:
            threading.setprofile(None)
        if os.getpid() == root:
            with lock:
                # Bracket callbacks already in progress when runpy ended.
                end = time.monotonic_ns()
                emit(
                    kind="total",
                    interpreter=sys.implementation.name,
                    jit_settings=settings,
                    builtin_sum_c_call=native_sum,
                    scope=(
                        "profile events on main and new threading workers"
                        if thread_profile
                        else "main only, threading.getprofile unavailable"
                    ),
                    main_hook_at_end=main_valid,
                    worker_hook_at_end=workers_valid,
                    name=name,
                    value=sum(locations.values()) + omitted_calls,
                    calls_without_location=omitted_calls,
                    unit="calls",
                    start_source_ns=begin,
                    end_source_ns=end,
                    events=len(events),
                    dropped=dropped,
                    locations=[
                        dict(
                            file=f,
                            line=n,
                            worker=w,
                            event=k,
                            calls=c,
                            frame_code_instance=identity,
                            native_module=module,
                            native_qualname=qualname,
                        )
                        for (
                            f,
                            n,
                            w,
                            k,
                            identity,
                            module,
                            qualname,
                        ), c in locations.items()
                    ],
                    complete=completed and main_valid and workers_valid,
                )
                for row in events:
                    emit(**row)
    elif os.getpid() == root:
        stop.set()
        sampler.join()
        emit(
            kind="event",
            name="wall_end",
            sequence=samples + 1,
            samples=samples,
            sample_bytes=sample_bytes,
            dropped=dropped,
            error=sampler_error,
            complete=completed and samples > 0 and not dropped,
            source_ns=time.monotonic_ns(),
            start_source_ns=begin,
            clock="time.monotonic_ns",
        )
    sink.close()
