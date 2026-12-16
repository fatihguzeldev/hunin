# when to use hunin

use hunin when a repeatable local workload fits its capture boundary and you need to revisit a profile, check outputs across changes or follow observed calls. check the connected MCP server's tools and configured workload first. if wrapping the program would lose its real startup, worker topology or device context, keep the original invocation. use its native profiler, a scoped counter or an event trace for the missing evidence. continue without hunin if unavailable.

## choose evidence for a configured probe

on `hunin mcp`, call `prepare` without running anything. read `default_collector` and `collectors`. for an SDK probe, pass its `project` and `request_id` to `measure` with `input`. select one offered `collector` for the question.

- use `metrics` for project counters and timing controls. keep the input, work and output check fixed. a profile can change the timing.
- use `wall` for Python or Ruby stacks, including blocked threads. check rounds, losses and truncation. interpreter locks can delay the first 10 ms poll. on PyPy, the extra thread alone can slow a tight loop. a snapshot counts once per thread, even if a name recurs. use Node `cpu` for sampled JavaScript leaves.
- use `calls` for cProfile counts, `events` for Ruby ordering or `costs` for Xdebug cost rows. PHP `monitor` requires one case-sensitive `function` and buffers every match. use an SDK counter for high volume. both PHP profilers ignore php.ini.
- for `browser`, check the recorded target, process and window before attributing a name to the page.

add `"function":"fold"` to check an exact reported name in a code profile. read `evidence_quality.scope`, `unit`, `observed` and `matches`. a hit may belong to a namesake. a miss or an empty profile cannot rule out execution. check `partial` results for loss. use `sources` and `records` to inspect the reported schema. recover via `request` with the same project and request id. changing collector requires a fresh request and another execution. check that repeating is safe.

## capture a checkable result

for the separate capture server, the stdio launch form is `hunin-mcp [--cpython|--go|--java] DATA_ROOT EXECUTABLE WORKLOAD`. omit the flag for Node. pass the corresponding `node`, `python`, `go` or `java` executable. use absolute paths and a private project data directory. trusted workloads run with local permissions. paths, output and errors can persist.

call `capture` with `{"input":"tiles-v2","expected":{"tiles":64}}` if that is the entire independently expected JSON result. `input` labels the dataset. the workload must load it. include a digest in the result and expectation if tile count misses corruption. record imported code revisions separately from the executable and entry hashes.

keep the returned `run`. inspect `application_success`, `collection_complete`, `warnings` and `output_check` separately. a successful capture can lack an output check. the finish timeout is 60 seconds. replace example identifiers below with values from the same run.

## ask the runtime a question it can answer

- **Node** defaults to a CommonJS entry exporting `run()`, optionally async. `hotspots` with `{"run":"R"}` ranks main-isolate sampled leaves including setup, runtime and idle. use a row's `sample` in `evidence` with `{"run":"R","sample":"S"}` for one leaf-first stack. check `stack_truncated`. one observed caller may explain only some hits. if a hot path disappears, check whether it moved to a worker, a native pool or a child process. trace the handoff and measure the receiving side before attributing savings.
- **CPython** takes a synchronous `run()`. `functions` with `{"run":"R"}` ranks cProfile exclusive elapsed seconds. totals include descendants. pass a row's `id` to `callers` with `{"run":"R","function_id":7}` for direct edge counts and times. inspect `unresolved_edges_in_profile` and `thread_coverage`. chronology and CPU attribution remain unknown.
- **Go** takes one `package main` file defining `func run() any`. `functions` with `{"run":"R"}` uses pprof `samples/count` weights including inline frames.
- **Java** takes a default-package `Workload.java` defining `public class Workload` with `public static Object run()` and a full JDK. `functions` counts `jdk.ExecutionSample` events. keep descriptors and class ids distinct.

for Go and Java, inspect `unresolved_samples` within `total_samples`. self counts leaves, inclusive counts each function once per sampled stack. these recording-wide samples cannot establish calls, elapsed time or per-request CPU. page with `next_offset` as `offset` where offered.

## optional Node HTTP evidence

add `"http":true` to capture for in-process HTTP. call `requests` with `{"run":"R"}`, then `{"run":"R","request":1}`. check `http.coverage`, dropped requests and calls, completion and missing ends. in the detail response, `request.client_time.in_flight_ms` counts overlapping client intervals once, covering only retained pg and ioredis calls with observed ends. queues and scheduling contribute. database execution time and exclusive waiting remain unknown. at a promise join, `request.calls[].resumed_via` may show only the last input. verify the remaining dependencies in source or a trace.

## compare

call `compare_runs` with `{"baseline":["A1","A2"],"changed":["B1","B2"],"metric":"cpu"}`. inspect status, conditions, inputs and output checks before interpreting the ratio of means. process CPU and capture `elapsed` can include helper and profiler costs. Node capture elapsed time includes profile export. verify the original goal independently without profiling.
