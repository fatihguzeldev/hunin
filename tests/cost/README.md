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

## GPU controls

on Apple Silicon, run the following commands with the same build. use `--device cuda` without `--counter timestamp` on a Linux host with CUDA 12.9 and CUPTI. repeat `--counter` there to request several metrics in a single hardware pass.

```sh
python3 tests/gpu_cost.py --device metal --counter timestamp --retain target/metal-cost
python3 tests/gpu_cost.py --verify target/metal-cost
```

the two rounds reverse the order of direct execution, empty capture, process accounting, GPU collection and combined capture. each invocation runs the same checked probe once. Metal renders overlapping draws and checks three compute buffers. CUDA checks graph and direct launches in two streams. the application timer starts after setup and an 80 ms sampling window. it includes input initialization, device work, output checks and any in-process collection through pass completion. worker measurements are snapshots and can miss final drain. the application log checks the work independently of the recorder. verification reads the log, compiled inputs, recordings and saved observations without starting the GPU workload.
