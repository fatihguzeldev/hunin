"""One process-local PyPy JIT notification stream, independent of profiling hooks."""

import itertools
import json
import os
import sys
import threading
import time
import types
import weakref

import pypyjit

owner = os.getpid()
lock = threading.Lock()
workers = itertools.count(1)
local = threading.local()
codes = {}
instances = itertools.count(1)
addresses = {}
counts = {"jit_compile": 0, "jit_abort": 0, "jit_trace_too_long": 0}
events = dropped = used = 0
begin = sink = error = None


def location(driver, key):
    # PyPy builds differ in greenkey order. Only resolve an unambiguous
    # Python code object and bytecode position. Bridges may have no key.
    if driver != "pypyjit" or not isinstance(key, tuple) or len(key) != 3:
        return {}
    code = next((x for x in key if isinstance(x, types.CodeType)), None)
    position = next((x for x in key if type(x) is int), None)
    profiled = next((x for x in key if type(x) is bool), None)
    if code is None or position is None or profiled is None:
        return {}
    address = id(code)
    if address not in codes or codes[address][0]() is not code:
        # A weak identity avoids extending the code's lifetime. A recycled
        # Python object address will receive a new recording-local number.
        codes[address] = weakref.ref(code), next(instances)
    return dict(
        code_instance=codes[address][1],
        function=code.co_name,
        file=code.co_filename,
        definition=code.co_firstlineno,
        bytecode_position=position,
        profiled=profiled,
    )


def report(name, driver, key, info=None, reason=None):
    global events, dropped, used, error
    if begin is None or os.getpid() != owner:
        return
    with lock:
        if begin is None:
            return
        if events + dropped >= 8192 or used >= 15 << 20:
            dropped += 1
            return
        try:
            stamp = time.monotonic_ns()
            if not hasattr(local, "worker"):
                local.worker = next(workers)
            row = dict(
                kind="event",
                name=name,
                pid=owner,
                sequence=events + 1,
                source_ns=stamp,
                clock="time.monotonic_ns",
                worker=local.worker,
                ident=str(threading.get_ident()),
                native_tid=getattr(threading,"get_native_id",lambda:None)(),
                jitdriver=driver,
                **location(driver, key),
            )
            if info is not None:
                row.update(
                    trace_type=info.type,
                    loop_no=info.loop_no,
                    generation=events + 1,
                    retired_ns=None,
                )
                if info.type == "bridge":
                    row["bridge_no"] = info.bridge_no
                if info.asmaddr > 0 and info.asmlen > 0:
                    pc = hex(info.asmaddr)
                    row.update(assembly_address=pc, assembly_bytes=info.asmlen)
                    if pc in addresses:
                        row["prior_generation_at_address"] = addresses[pc]
            if reason is not None:
                row["reason"] = reason
            line = json.dumps(row) + "\n"
            if used + len(line) > 15 << 20:
                dropped += 1
                return
            sink.write(line)
            events += 1
            if "assembly_address" in row:
                addresses[row["assembly_address"]] = events
            counts[name] += 1
            used += len(line)
        except Exception as exc:
            dropped += 1
            error = type(exc).__name__


def arm(output):
    global sink
    if sys.implementation.name != "pypy":
        raise RuntimeError("PyPy JIT hooks required")
    sink = output
    pypyjit.set_compile_hook(
        lambda info: report("jit_compile", info.jitdriver_name, info.greenkey, info=info),
        operations=False,
    )
    pypyjit.set_abort_hook(
        lambda driver, key, reason, operations: report("jit_abort", driver, key, reason=reason)
    )
    pypyjit.set_trace_too_long_hook(lambda driver, key: report("jit_trace_too_long", driver, key))


def finish(completed):
    global begin
    # The setters expose no previous value. Gate our callbacks and leave
    # any replacements intact for the target's atexit handlers and workers.
    start, begin = begin, None
    if os.getpid() != owner:
        return
    with lock:
        end = time.monotonic_ns()
        summary = dict(
            kind="event",
            name="jit_end",
            pid=owner,
            sequence=events + 1,
            source_ns=end,
            clock="time.monotonic_ns",
            start_source_ns=start,
            end_source_ns=end,
            events=events,
            dropped=dropped,
            counts=counts,
            error=error,
            complete=completed,
            coverage="unknown",
            interpreter=sys.version,
            scope="JIT callback notifications during runpy, including imports and helper activity",
            limits="non-reentrant hooks may be replaced. execution and code retirement unknown",
        )
        sink.write(json.dumps(summary) + "\n")
