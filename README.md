# hunin

hunin is a local performance engineering workspace for people and agents. record a command or attach to a process, inspect the underlying observations and original profiler files, compare runs and keep a decision linked to its evidence. the cli, mcp server and browser interface use the same project.

v3 is under development. it starts with a new project and has no v2 reader. available measurements depend on the host, toolchain, target, preparation and permissions.

## run locally

build with rust and a native c toolchain. this example uses a posix shell and python 3. run it from a directory where you want to create a private project.

```sh
cargo build --workspace --locked
export PATH="$PWD/target/debug:$PATH"
hunin --project .hunin init
hunin --project .hunin discover
hunin --project .hunin discover '{"runtime":"python","mode":"prepared","observation":"calls"}'
input='{"plan":{"argv":["python3","-c","print(sum(range(10000000)))"],"sources":["process"],"interval_ms":10,"checks":{"exit_code":0,"stdout":"49999995000000\n"}}}'
hunin --project .hunin preview "$input"
hunin --project .hunin record --request sum-1 --wait "$input"
hunin --project .hunin status
hunin --project .hunin space
```

`preview` checks the target and selected sources without starting the command. `record` authorizes one execution. to require an exact match with a reviewed preview, pass its complete json output as `preview` alongside `plan` in the record request. use `--json` for structured replies and `-` to read the input object from stdin. each selected source is required by default.

keep the request id. repeat the same request after a lost reply or look it up with `hunin --project .hunin request '{"request":"sum-1"}'`. a fresh id authorizes new work. ending a wait, closing a browser tab or disconnecting mcp leaves accepted work with its worker. check the execution, each output check and each source's delivery and coverage. a short run can finish between samples.

use the returned recording id to inspect the rows or start a client.

```sh
hunin --project .hunin query '{"id":"RECORDING_ID","source":"process","limit":10}'
hunin --project .hunin gui
hunin --project .hunin mcp
```

run the clients separately. `gui` prints a private loopback link and serves until interrupted. configure an mcp host to run the last command over stdio with absolute paths. the [client guide](clients/README.md) covers selection, comparison, project history and controls. the [source guide](sources/README.md) lists profiler setup, sdk bundles, side effects and limits.

## recording and experiments

- `discover` lists matching sources, blocked alternatives and supported settings without attaching. inspect `plan_fields`, `defaults` and `choices` where provided. `live_change` identifies sources that can join or leave a running target. use `control` with `add_source` or `remove_source` and check the effective time and generation. a source added later cannot recover earlier observations.
- pass a running program's `pid` to `discover` for its visible executable mappings and attach candidates. keep the returned `targets.attach` fields when adding sources to the plan. `lifetime` rejects a replacement process even before the first preview. a module path alone cannot identify the runtime, code version or request that did the work.
- enable `rolling` in a recording plan to keep temporary history. set `max_rows` and `max_bytes` there or use the limits in the graphical editor. `discover` lists defaults and maximums under `rolling`. check each source's `monitoring` for live units and timing. an empty metric list means only status and time bounds are available live. preview a rolling plan to see the selected linux counter names and units.
- `monitor` shows the latest readings, per-source time bounds, evictions, known gaps and the age since the worker received a metric. receipt age uses a host monotonic clock. it cannot establish the age of an earlier event inside a producer. `control` with action `save` copies the retained members of a half-open interval into a recording. unsaved history expires. only saved intervals can be queried.
- `schedule` previews a chosen method. `experiment` runs the finite schedule. declare cases, checks, warmups, repetitions and permitted differences. use `compare_saved` for existing observations. a profiling run describes the observed configuration. use matched unprofiled controls to assess the unprofiled application.
- for fixed work, select `workload.elapsed_ns` and declare `completed_work`. for fixed duration, use `workload.units_per_second` and `budget_ns`. require the sdk in prepared mode and include a stdout or stderr check in `required_checks`. emit exactly one custom sdk event named `workload` with `completed_work`, `elapsed_ns` and, for throughput, `budget_ns`. hunin checks the declared output independently. the application reports work and time. see [the executable controls](tests/experiments.py).

## data and authority

use a private directory on a local filesystem. `project.sqlite` holds evidence, history and request receipts. `dispatch.sqlite` guards against repeating an effect after rollback of the project database. keep both files. new projects verify both file identities when reopened for writing. older journals verify only the project file at open. restoring both files in place can bypass this guard. copied stores lack live authority. export a closed recording and restore it into another project to transfer evidence. restoring a recording does not grant control over its original target.

before a linux writer opens the project, hunin checks file and byte-range locks using a temporary `.hunin-lock-*` file. reads skip this check. some shared mounts handle newly created files and reopened files in separate lock domains. hunin guards both and refuses to recover an older worker whose lock cannot be verified. if locking fails, use a local volume that enforces exclusive locks.

`space` reports in-use and reusable pages, original payloads, the current filesystem sample and pending owners. the project quota covers in-use project pages. cleanup and final status writes can exceed it. working files, journals and outputs written by external programs need additional space.

export uses json for small recordings and a streaming format for large ones. `restore` recognizes either encoding. json bundles have a 64 MiB limit. streamed recordings can contain up to 1,000,000 observations and 10,000 originals within 2 GiB. each original is limited to 64 MiB and can also be exported separately. pass the export's `sha256` to `restore` to check the whole file against that receipt. the recipient can inspect both delivery into the new project and historical source outcomes.

new json exports include a checksum of the recording and its observations. earlier json bundles remain readable. checksums detect damage. verify the sender separately. when restoring overlapping windows, hunin uses the reporting project's identity and source generation to match events across imports. `portable:v3:` is reserved for imported generations. a local event and its imported copy can overlap. hunin withholds combined event totals in that case. select one copy or request `population: "rows"` to count reports.

treat the project, mcp connection, gui link, profiles and exported files as sensitive. full access allows local execution. set `HUNIN_PERMISSIONS` to a comma-separated subset of `read,write,execute,control,export,remove`. removal also requires read access. read permission includes host discovery and local file inspection. for delegated project reads, set `HUNIN_SCOPE_FILE` to a trusted file outside the project. a grant can allow a whole item or selected fields from one source.

```json
{"project":"PROJECT_ID","items":{"ITEM_ID":true,"RECORDING_ID":{"sources":{"api":["queue.delay","value"]}}}}
```

to receive observations from a separately operated producer, open an external recording with `contribute`, `rows: []`, `close: false` and a unique `generation`. give the producer a host policy for that recording. the example permits publication only.

```json
{"project":"PROJECT_ID","publish":{"id":"RECORDING_ID","source":"api","generation":"RUN_ID"}}
```

the producer supplies the matching `id`, `source`, `generation`, a unique `request`, `rows` and `close: false` with each contribution. retry a lost reply with identical arguments. add `"completion":true` to the grant to permit exact collection declarations or `"close":true` to let the producer end the recording. omitting `close` in a contribution requests closure. the host's `write` permission is also required.

these restrictions apply to hunin requests. protect direct filesystem and process access separately. recorded plans redact explicit environment and stdin values. specify private argument indices in `plan.redact_args`, counting the executable as index zero. paths, output and profiler data can still contain secrets.

## verification

```sh
python3 scripts/test.py default
python3 scripts/test.py list
python3 tests/matrix.py
run_dir=$(mktemp -d target/check.XXXXXXXX)
python3 tests/matrix.py --run python --controls --repeat --retain "$run_dir/python"
python3 tests/matrix.py --verify "$run_dir/python"
python3 tests/report.py "$run_dir/python/matrix.json" > "$run_dir/acceptance.json"
```

the default suite uses the debug build. opt-in controls run real workloads. `tests/matrix.py` lists 46 host/runtime pairs across 184 mode entries with separate javascript and typescript variants. use `--run` only with installed toolchains. for non-browser runtimes, `--controls` adds a file handshake to the fixture. the independent driver brackets three operations on the host clock and checks for at least one entirely between process reads. it also checks stale attach previews, changed or missing prepared inputs and distinct driver and application failures. `--verify` recomputes the brackets from the retained witness logs and process readings. `--repeat` makes a second combined recording and compares saved operation durations after reopening both recordings. `--retain` keeps private projects, inputs, an attempt journal and the final report in a new directory. keep the same binary for `--verify`. it checks recording receipts and saved comparisons with read access. to keep just the journal use `--journal` with a fresh path.

`tests/report.py` keeps attempts in input order and separates alternate environments. `latest_primary_by_host` shows which builds supplied the latest smoke results and how many earlier verification attempts failed. smoke results demonstrate the checks in that configuration. full support also requires source attribution, negative controls, coverage and loss evidence.

for the separate headless browser short-work controls, set `HUNIN_CHROMIUM` and `HUNIN_FIREFOX` to the test executables and put `tsc` on the path. run `python3 tests/js_controls.py --retain "$run_dir/browsers"` and then `python3 tests/js_controls.py --verify "$run_dir/browsers"` with the same hunin binary. capture uses fresh profiles for javascript and typescript in all four modes. verification starts no browsers. it checks the independent loopback request log or the selected browser network-log timestamps against both CPU and resident-memory acquisition windows. the result retains the sample endpoints and combined-mode SDK events. a gap between readings cannot establish the operation’s CPU cost. keep the project private.

the [tests workflow](.github/workflows/tests.yml) runs the workspace checks and a noninteractive python control on linux, macos and windows. `--require-passing` returns a failure after writing the report if any selected smoke check fails or is blocked. a verification pass reopens the projects in the same job. the workflow does not upload the recording directories.

- use `HUNIN_CHROMIUM` and `HUNIN_FIREFOX` for headless browser controls. the separate safari suite uses a visible WebDriver session. it requires prior automation permission and `HUNIN_SAFARI_NODE`.
- linux perf access depends on kernel policy and container permissions. for native windows controls use a developer command prompt with the compiler and matching pdb files. `HUNIN_TEST_ETW=system` opts into system-wide ETW tracing. use it only with authorization to record other processes.
- run `python3 tests/portable.py` for large transfers. the [cost controls](tests/cost/README.md) retain workload logs and project evidence for independent reopening. use an idle host for time comparisons.

coverage still varies by provider and build. general stack unwinding, late image changes, scheduler evidence, browser contexts and device metrics have gaps. gpu counter passes require explicit settings and replay approval where applicable. validate windows execution and nvidia measurements on their respective hosts.
