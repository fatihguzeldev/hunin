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

- `monitor` reads the latest readings of a rolling session. it includes per-source time bounds, evictions, known gaps and the age since the worker received a metric. receipt age uses a host monotonic clock. it cannot establish the age of an earlier event inside a producer. `control` with action `save` copies the retained members of a half-open interval into a recording. unsaved history expires. only saved intervals can be queried.
- `schedule` previews a chosen method. `experiment` runs the finite schedule. declare cases, checks, warmups, repetitions and permitted differences. use `compare_saved` for existing observations. a profiling run describes the observed configuration. use matched unprofiled controls to assess the unprofiled application.
- for fixed work, select `workload.elapsed_ns` and declare `completed_work`. for fixed duration, use `workload.units_per_second` and `budget_ns`. require the sdk in prepared mode and include a stdout or stderr check in `required_checks`. emit exactly one custom sdk event named `workload` with `completed_work`, `elapsed_ns` and, for throughput, `budget_ns`. hunin checks the declared output independently. the application reports work and time. see [the executable controls](tests/experiments.py).

## data and authority

use a private directory on a local filesystem. `project.sqlite` holds evidence, history and request receipts. `dispatch.sqlite` guards against repeating an effect after rollback of the project database. keep both files. new projects verify both file identities when reopened for writing. older journals verify only the project file at open. restoring both files in place can bypass this guard. copied stores lack live authority. export a closed recording and restore it into another project to transfer evidence. restoring a recording does not grant control over its original target.

`space` reports in-use and reusable pages, original payloads, the current filesystem sample and pending owners. the project quota covers in-use project pages. cleanup and final status writes can exceed it. working files, journals and outputs written by external programs need additional space. portable json bundles are limited to 64 MiB. a retained original can also be exported separately.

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
python3 tests/matrix.py --run python > target/python-controls.json
python3 tests/report.py target/python-controls.json > target/acceptance.json
```

the default suite uses the debug build. opt-in controls run real workloads. `tests/matrix.py` lists 46 host/runtime pairs across 184 mode entries with separate javascript and typescript variants. use `--run` only with installed toolchains. `tests/report.py` keeps all attempts in input order and separates alternate environments. smoke results demonstrate the checks in that configuration. full support also requires source attribution, negative controls, coverage and loss evidence. `python3 tests/cost.py` measures a bounded local workload including a rolling reader stall. run it on an idle host for time comparisons.

current limits include incomplete cross-platform attribution, browser context and worker coverage, native stack unwinding, scheduler and device evidence. safari collection requires preparation. its process readings belong to the node coordinator. the gpu helpers and offline readers cover selected measurements. device replay and achieved occupancy remain unavailable. windows execution and nvidia hardware require separate live validation.
