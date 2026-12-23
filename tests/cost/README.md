# observation cost controls

use an idle macos or linux host with python 3, sqlite support and a c compiler. choose a new evidence directory for each run. use the same hunin executable when reopening.

```sh
cargo build --release --locked
export HUNIN_BIN="$PWD/target/release/hunin"
python3 tests/cost.py --platform --retain target/cost-run </dev/null
```

keep the entire directory, including the isolated projects, workload, attempt logs and `cost.json`. the report includes the platform, discovered sources, compiler, input and executable hashes, limits and all attempts. it can contain local paths and host details. keep the executable separately. in a fresh session, restore these artifacts and run the following command.

```sh
HUNIN_BIN="$PWD/target/release/hunin" python3 tests/cost.py --verify target/cost-run </dev/null
```

verification reopens the recordings, compares the saved summaries and every page of observations, checks the live series against their recorded prefixes and confirms that no workload ran again. it fails on a changed hunin binary, a changed workload result or a failed attempt. the hashes check consistency with the supplied report. they do not authenticate it.

## what the numbers cover

- the program touches 8 mib and computes a fixed sum of squares. the driver checks the completed count, checksum and a single program entry for every attempt. two ordinary rounds reverse the order of direct execution, empty capture, individual sources and combined capture. `--rounds` changes the number of ordinary rounds.
- `--platform` adds hardware accounting, host storage counters and socket snapshots. on macos it also measures host, virtual memory and network counters. on linux it includes images, host, file activity, virtual memory, cgroup and perf. the combined platform group requests these together with process and thread observations. inspect each source status, missed intervals, gaps and rejected rows. a permission failure measures that failed attempt only.
- in every `--platform` attempt, including direct execution, the workload queues a 1024-byte UDP datagram over loopback before starting the timed loop. it checks the received payload after the loop. a socket snapshot can therefore observe a nonempty queue. the platform's queue accounting may include overhead beyond the payload size.
- a longer round repeats direct execution, reads process cpu time and named resident memory during collection, then runs with a rolling buffer. a slow reader holds a read transaction on the isolated project. the driver checks for a journal, reported sampling gaps, bounded snapshots and wraparound before and after a partial save. stop latency includes control delivery and closure. the program finishes its work independently after observation stops.
- `application_ns` and `application_cpu_ns` cover the loop. `application_delta_ns` compares wall time with the direct attempt for that round. worker cpu and peak memory are snapshots at program output. linux uses procfs ticks and peak resident memory, macos uses lifetime cpu and peak physical footprint. zero ticks can mean work below the clock resolution. the snapshot excludes final drain. no separate collector helper is requested.
- `cli_cpu_ns` covers reaped client processes through the first result page. `disk_growth_bytes` counts project file length changes after initialization. `query_ns` includes client startup and first page decoding. `all_rows_ready_ns` counts time from submission through the last page.

on linux, `application_peak_rss_bytes` reports `getrusage` and can include memory from the launcher before exec. compare `application_image_peak_rss_bytes` when available for the current image's approximate high water mark from procfs `VmHWM`. historical reports with only the first field cannot isolate the two contributions.

the report records local environment markers. setting `CI=true` alone cannot establish a ci runner result. repeat the control on each deployment and keep its job record. this workload does not establish costs for other collectors, runtimes or hosts.

## runtime controls

use a release build with the interpreters, compilers and runtime helpers on the machine. `--run` selects installed runtimes. without it the command requests all 13 non-browser runtimes for macOS or Linux. use `HUNIN_XDEBUG` and `HUNIN_TRACE_EXPORT` for PHP and CoreCLR and put `jfr` on `PATH` for HotSpot. see the [source requirements](../../sources/README.md).

```sh
python3 tests/runtime_cost.py --run go node python --retain target/runtime-cost
python3 tests/runtime_cost.py --verify target/runtime-cost
```

the default two rounds reverse the order of direct execution, empty capture, process, SDK, both together, each runtime profile alone and with process and SDK. the JavaScript controls include compatible profile groups. `--interval-ms` sets the requested sample period, initially 15 ms. the independent process sampler runs at a nominal 15 ms. the harness stops if it cannot confirm exit. partial recording results and failed attempts remain in `cost.json`. the command and verification fail on partial recordings unless you specify `--allow-partial`. check `partial_recordings`, per-source reasons, rejected deliveries and sampling gaps before interpreting costs.

the program appends its process ID before work and writes the number of iterations, result and elapsed nanoseconds after it. each runtime has a fixed input across its own controls. Ruby sums repeated bytes with a bounded number of TracePoint transitions. the other programs compute the same integer recurrence with runtime-specific counts. compare only matched runs. the SDK example's separate 1777 output checks completion. direct execution includes the same linked code and inactive SDK calls.

`application_ns` is the program's workload timer. `submit_to_closed_ns` includes launch, work, drain and conversion. `submit_to_result_ns` ends at the first query page for recorded runs and at process exit for direct runs. `observer.processes` keeps separate CPU and peak memory samples for the worker, application and any helpers seen. a short helper or final drain can escape a snapshot. `rows_by_source` counts decoded evidence. one file delivery can produce many rows. verification checks attempt order, application logs, input hashes, recording identities, original metadata, summaries and every page with read access.

## GPU controls

on Apple Silicon, run the following commands with the same build. use `--device cuda` without `--counter timestamp` on a Linux host with CUDA 12.9 and CUPTI. repeat `--counter` there to request several metrics in a single hardware pass.

```sh
python3 tests/gpu_cost.py --device metal --counter timestamp --retain target/metal-cost
python3 tests/gpu_cost.py --verify target/metal-cost
```

the two rounds reverse the order of direct execution, empty capture, process accounting, GPU collection and combined capture. each invocation runs the same checked probe once. Metal renders overlapping draws and checks three compute buffers. CUDA checks graph and direct launches in two streams. the application timer starts after setup and an 80 ms sampling window. it includes input initialization, device work, output checks and any in-process collection through pass completion. worker measurements are snapshots and can miss final drain. the application log checks the work independently of the recorder. verification reads the log, compiled inputs, recordings and saved observations without starting the GPU workload.

## headless browser controls

choose isolated headless executables in `HUNIN_CHROMIUM` and `HUNIN_FIREFOX`. use Node.js 22 or newer for the Chromium fixture and put `tsc` on `PATH` for TypeScript. use a new private directory and the same release build for both commands.

```sh
python3 tests/js_cost.py --variants js ts --retain target/browser-cost
python3 tests/js_cost.py --verify target/browser-cost
```

`--run chromium` or `--run firefox` selects a single engine. each round runs the same checked loop in direct execution, ordinary launch with zero or one source, and prepared launch with the engine profiler alone or combined with process accounting, SDK reports or both. Chromium adds a separate direct baseline and four attachment controls in a fresh, already running headless browser. the fixture releases its waiting document once observation starts. it checks that stopping observation leaves the browser alive, then closes its own process.

`application_ns` spans two synchronous loopback request markers in the browser's network log. the second request depends on the exact loop count and checksum. the interval includes the first request, work and any synchronous SDK writes. Chromium uses network ticks and Firefox uses wall timestamps, which can move with clock adjustments. `application_delta_ns` uses the corresponding direct baseline within the same round. serving setup and host load can differ. process snapshots at 25 ms can miss short-lived helpers and the final drain. reviews should include per-source gaps.

fresh verification checks script digests, scheduling, workload markers, saved recording summaries, original metadata, the first 100 rows and representative per-source results with counts. it does not replay browser work or compare every row of large engine profiles. keep the projects private, as browser observations can contain URLs.
