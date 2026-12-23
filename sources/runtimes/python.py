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

jit = None
if os.environ.get("HUNIN_PYPY_JIT") == "1":
    import _hunin_jit as jit

script = Path(sys.argv[1]).resolve()
sys.argv = sys.argv[1:]
sys.path[0] = str(script.parent)
sink = open(os.environ["HUNIN_STREAM"], "a", encoding="utf8", buffering=1)
ready = Path(os.environ["HUNIN_READY"])
release = Path(os.environ["HUNIN_GO"])
name = os.environ["HUNIN_FUNCTION"]
period = int(os.environ["HUNIN_INTERVAL_MS"]) / 1000
stop = threading.Event()
root = os.getpid()
active = False
locations = {}
events = []
dropped = omitted_calls = 0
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


def emit(**row):
    sink.write(json.dumps(dict(row, pid=os.getpid())) + "\n")


def sample():
    numbers = {}
    while not stop.wait(period):
        sample_once(numbers)


def sample_once(numbers):
    before = {t.ident: t for t in threading.enumerate()}
    stamp = time.monotonic_ns()
    seen = sys._current_frames()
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
        emit(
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


if jit:
    jit.arm(sink)
elif name:
    thread_profile = getattr(threading, "getprofile", None)
    if sys.getprofile() is not None or (
        thread_profile and thread_profile() is not None
    ):
        raise RuntimeError("existing Python profiler")
else:
    if not hasattr(sys, "_current_frames"):
        raise RuntimeError("Python thread stack access unavailable")
    sampler = threading.Thread(target=sample, daemon=True)

deadline = time.monotonic() + int(os.environ["HUNIN_PREPARATION_MS"]) / 1000
ready.write_text(sys.version)
while not (release.is_file() and release.read_bytes() == b"release"):
    if time.monotonic() >= deadline or not ready.exists():
        raise RuntimeError("coordinator gone")
    time.sleep(0.001)

if not name and not jit:
    sampler.start()
begin = time.monotonic_ns()
if jit:
    jit.begin = begin
elif name:
    # Probe the actual interpreter, as builtins are not necessarily native.
    native_sum = False

    def probe(frame, event, arg):
        global native_sum
        if event == "c_call" and arg is sum:
            native_sum = True

    sys.setprofile(probe)
    sum(())
    sys.setprofile(None)
    begin = time.monotonic_ns()
    # Older threading modules cannot identify the current worker hook.
    if thread_profile:
        threading.setprofile(count)
    sys.setprofile(count)
    active = True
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
    else:
        stop.set()
        sampler.join()
    sink.close()
