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

run the protocol tests with `cargo test -p hunin-app --test mcp --locked`. include live node captures with `HUNIN_NODE="$(command -v node)" cargo test -p hunin-app --test mcp --locked -- --include-ignored`.
