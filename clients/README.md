# using the workspace

build with `cargo build --locked -p hunin`. the examples below use `hunin` for the executable in `target/debug`. use the same project directory for every client.

```sh
hunin --project .hunin init
hunin help
hunin help query
hunin --project .hunin status --json
hunin --project .hunin gui
```

open the private link printed by `gui` in a modern browser. the server binds only to loopback. anyone who holds the link and can reach the server can use its permissions, including local execution if enabled. keep the link private. stop serving with ctrl-c. closing a tab or stopping the interface leaves accepted work running.

## inspect a recording

open a recording from the left pane. select a view and inspect it. for a flame graph with multiple weights, enter the exact type and unit, such as `cpu/nanoseconds`. the graph uses the paths on the current page. use the table to inspect overlapping marks and small frames. edit the query to restrict a source or field, for example `{"op":"count","where":{"queue.delay":{"min":7,"unit":"ns"}},"group_by":"queue.delay"}`.

the displayed evidence stays at the indicated revision. use **inspect latest** for a fresh read or **follow publications** for an active recording. monitoring the project updates its sidebar independently. save a selection after applying the intended filters. **copy citation** copies arguments for `get` in the CLI or MCP. paste the citation into the search box and choose **open** to use it in another browser session.

use **all operations** for the complete catalog. review the selected project, arguments and effect before confirming. a file inspection is temporary. importing the original keeps the full file. a rolling session requires an explicit window save before analysis.

## scripts and agents

provide an argument object directly or use `-` for standard input. the CLI writes JSON to redirected output or with `--json`. diagnostics and submission identities go to standard error.

```sh
hunin --project .hunin contribute --request demo-1 '{"source":"example","rows":[{"value":7,"unit":"ns"}]}'
hunin --project .hunin request '{"request":"demo-1"}'
hunin --project .hunin query '{"id":"RECORDING_ID","query":{"op":"rows"}}'
```

choose a fresh request identity for deliberate new work. keep it for recovery after a lost response. `record`, `experiment` and `control` return after acceptance. `--wait` follows for up to 30 seconds, or specify `--wait-ms N` up to the app limit. exit 0 covers completed reads and accepted submissions. inspect the returned status, checks and coverage separately. exit 1 indicates failure, 2 invalid command syntax and 3 an expired wait or uncertain outcome.

configure an MCP client to run the absolute binary path with arguments `["--project","/absolute/project/path","mcp"]`. use `tools/list` for static discovery, `help` for one operation and `status` to browse. the text in tool results preserves exact integer digits even when a client rounds JSON numbers. use `read` or `original` for byte ranges. `read_response` pages large read results. it repeats the authorized read and verifies its digest on each page. a changing result requires a fixed revision or a fresh read.

## checks

run `cargo test --locked -p hunin`. for the browser test, build the binary, make `playwright-core` available to node, set `HUNIN_CHROMIUM` to a Chromium executable and run `node --test clients/gui/test.cjs`. the test uses a temporary project and a local server.

with Go on `PATH`, run `node --test --test-concurrency=1 clients/gui/test.cjs clients/gui/handoff.cjs` after building. the handoff test adds a test-only work log and finalization barrier to the generated Go example. it checks live process and SDK observations before profile delivery, keeps a selection and investigation in the browser, closes the GUI, then follows the references in a fresh MCP session. it compares the same query through the CLI and the retained weights against `go tool pprof -raw`. this checks agreement with the original instrument and a single entry into the measured loop.

when the host delegates access with `HUNIN_SCOPE_FILE`, the GUI checks the current scope even with monitoring paused. a policy change clears the displayed workspace on the next check and reloads the permitted view. data already copied outside the workspace stays with its recipient.
