# hunin

a sidecar that lets agents observe and measure running software.

## local node investigations over mcp

build the stdio server with `cargo build --release --locked --bin hunin-mcp`.
configure an mcp client to launch the resulting executable with three arguments, in order.

```json
{
  "mcpServers": {
    "hunin": {
      "command": "/absolute/path/to/hunin/target/release/hunin-mcp",
      "args": ["/absolute/path/to/data", "/absolute/path/to/node", "/absolute/path/to/workload.cjs"]
    }
  }
}
```

use a separate data directory per project. the server speaks mcp 2025-11-25 over stdio and handles one request at a time. it runs the configured file with local user permissions. use trusted code and keep the data directory private. captures can retain file paths, application output and errors.

the commonjs entry must export `run()`. it can return a promise. resolve local data relative to `__dirname` and return a small json result that can be checked independently. for example, a workload next to a package can contain

```js
const { processBatch } = require('./index.js');
const input = require('./input.json');
exports.run = async () => {
  const rows = await processBatch(input);
  return { count: rows.length };
};
```

1. call `capture` with `{"input":"batch-v1","expected":{"count":288}}`. keep the returned run id. `input` declares the dataset identity and does not supply data to the program. use a digest if the data can change. `expected` checks the entire json result. include an output digest if the count alone is insufficient.
2. call `hotspots` with `{"run":"RUN_ID","limit":10}`. the counts show how often each function and location was the sampled leaf on the main isolate. setup, runtime and idle samples are included.
3. call `evidence` with `{"run":"RUN_ID","sample":"SAMPLE_FROM_HOTSPOTS"}` to inspect one observed call stack, starting at the leaf.
4. capture at least twice per variant. call `compare_runs` with `{"baseline":["A1","A2"],"changed":["B1","B2"],"metric":"cpu"}`. the result includes means in milliseconds, the changed-to-baseline ratio, conditions and output check status. `cpu` measures process cpu time. `elapsed` includes the helper's profile export. both include profiling overhead.

check the reported conditions and collection status. the executable and workload entry are fingerprinted. record the revision of imported code separately. keep the same data directory to query retained runs after restarting. the server accepts lines up to 1 MiB and limits each structured tool result to 256 KiB. the capture finish timeout is 60 seconds.

run the protocol tests with `cargo test -p hunin-app --test mcp --locked`. include live node, cpython, go and java captures with `HUNIN_NODE="$(command -v node)" HUNIN_PYTHON="$(command -v python3)" HUNIN_GO="$(command -v go)" HUNIN_JAVA="$(command -v java)" cargo test -p hunin-app --test mcp --locked -- --include-ignored`.

### overlapping http requests

for a trusted node workload that starts an http server in the captured process, use `capture` with `{"input":"mixed-v1","http":true}`. the opt-in observer wraps the node http server’s request dispatch and tracks async context through response finish or close. it loads the commonjs copies of `pg` and `ioredis` resolved from the workload and observes their client query and command methods when available. it restores the hooks after the workload. instrumentation can affect timing and module initialization.

call `requests` with `{"run":"RUN_ID"}` to list incoming requests in arrival order. use `{"run":"RUN_ID","request":3}` for one request’s dispatch sequence and counts by operation. ids start at 1 in each capture. if a detail response includes a non-null `next_offset`, call again with the same run and request and pass that value as `offset`. counts cover all retained calls across pages. check `complete` before comparing times. server elapsed time ends at response finish, close or the end of observation.

- `at_ms` and `end_ms` are offsets from request entry. subtract them for client duration. `completion` identifies a native promise settlement, a positional pg callback entering, or a synchronous throw. both end fields are null if no end was observed before the request closed. custom thenables, streams and promises already settled before dispatch may lack an end.
- `client_time.timed_calls` counts retained calls with observed ends. `in_flight_ms` counts wall time with at least one such call in progress. `pg_ms` and `redis_ms` apply the same rule separately. `overlap_ms` counts time with at least two in progress and `peak` is the highest concurrency. client intervals include queuing, scheduling and instrumentation. they can overlap cpu work. they do not establish database execution time, exclusive waiting or network round trips.
- `continued_from` refers to a call `id` within this request. hunin observes calls made directly inside a pg callback or a continuation of the returned native promise.
- `resumed_via` traces an indirect chain when a callback or continuation settles another promise. for example, an orm can resolve a promise from a pg callback and resume application code through several awaits. after `Promise.all` the chain may show only the input that settled the join. neither field lists every dependency. missing links leave the cause unknown. consecutive timestamps alone do not establish a link.
- `site` is the first eligible frame among 32 v8 frames, including available async frames. it uses a path relative to the workload directory and one-based line and column numbers in executed code. dependencies under `node_modules`, outside files and unsupported paths are skipped. the field is null if no frame qualifies. earlier captures may contain only dispatch offsets and labels.

check `http.coverage` for attached hooks. other driver copies, other processes and work outside the observed async context can be missed. the observer keeps at most 64 requests and 1,500 call details per capture. inspect `dropped_requests` and each row’s `dropped_calls` alongside `collection_complete`. call totals include omitted details. the operation summary counts the first 128 distinct labels. further labels remain in the dispatch sequence and their occurrences contribute to `unaggregated_calls`. route templates and simple relation or command names can be retained. labels are approximate. this observer omits raw urls, headers, sql text, bindings and redis arguments.

run `node --test runtimes/tests/requests.cjs runtimes/tests/callsite.cjs` for the observer checks.

## local cpython investigations over mcp

use the same stdio server with `--cpython` before the three launch arguments. pass the virtual environment's interpreter path directly if the workload depends on installed packages.

```sh
target/release/hunin-mcp --cpython /absolute/path/to/data /absolute/path/to/.venv/bin/python /absolute/path/to/workload.py
```

the trusted module must define a synchronous `run()` returning a small json value. its directory is on the import path. use a separate data root per project. the server launches a new interpreter for each capture. it retains cProfile aggregates, which can include source paths, module initialization and setup. keep this data private.

1. call `capture` with `{"input":"batch-v1","expected":{"count":288}}` for a workload that returns this count. as with node, input is a label. check the run outcome, warnings and collection status.
2. call `functions` with `{"run":"RUN_ID","limit":10}`. rows are sorted by exclusive elapsed time (`self_seconds`). `total_seconds` includes descendants. counts include recursion. times unavailable from the profiler are null.
3. call `callers` with `{"run":"RUN_ID","function_id":7}`, replacing 7 with an id from the same run. each row names a direct caller. its counts and times describe that caller's edge to the requested function. check `unresolved_edges_in_profile` for edges without a resolved callee anywhere in the capture.
4. both queries accept `limit` from 1 to 30 and a zero-based `offset`. use the returned `next_offset` until it is null. `compare_runs` accepts the same groups and metrics as in node.

cProfile aggregates do not identify individual requests, threads or the order of invocations. overlapping totals can double-count elapsed time. measure changes outside the profiler as well. http tracing and sampled node stacks are available only in node mode.

## local go and java investigations over mcp

use a separate data root for each project. pass a go toolchain executable or the java executable of a full jdk with javac and flight recorder.

```sh
target/release/hunin-mcp --go /absolute/path/to/data /absolute/path/to/go /absolute/path/to/workload.go
target/release/hunin-mcp --java /absolute/path/to/data /absolute/path/to/java /absolute/path/to/Workload.java
```

supply one trusted source file. go needs `package main` and `func run() any`. the helper provides `main`. java needs a default-package `public class Workload` with `public static Object run()`. return a small json-compatible result. compilation and execution run locally with the user's permissions.

1. call `capture` with a dataset label in `input` and optionally an exact json result in `expected`. the label is metadata. check the output, warnings and collection status.
2. call `functions` with `{"run":"RUN_ID","limit":10}`. use `next_offset` as `offset` to continue. limits range from 1 to 30. go uses pprof samples/count weights including inline frames. java counts jdk.ExecutionSample events, distinguishing overloads by descriptor and loaded classes by class id.
3. check `unresolved_samples` for samples without a resolved leaf. `total_samples` includes them. rows rank by `self_samples` at the leaf. `inclusive_samples` includes descendants and counts recursion once per stack. both measures cover the recording, including runtime frames. short methods can be missed and truncated stacks can omit callers. these counts cannot establish elapsed time or attribute cpu to an individual request.
4. use `compare_runs` for process cpu or elapsed measurements across comparable runs from the same runtime. the recorded measurements can include profiler and helper work.
