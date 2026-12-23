# recording sources

start with the [workspace commands](../clients/README.md). these reads list the current host, return an integration example and check a proposed launch. they do not run the program.

```sh
hunin --project .hunin discover
hunin --project .hunin sdk '{"language":"python"}'
hunin --project .hunin preview '{"plan":{"argv":["python3","probe.py"],"mode":"prepared","sources":["process","sdk","python.wall"],"interval_ms":20,"checks":{"exit_code":0,"stdout":"1777\n","sdk":{"checksum":1777}}}}'
```

before previewing the last example, copy the sdk response's `files` into an empty directory and set the plan's `cwd` to that directory. run `prepare` and then `build` there when the response includes these argument arrays. the checksum probe may finish before the first wall sample. use a longer workload for stack measurements. to authorize a run, pass the same plan and the returned preview to `record` with a fresh request id. inspect execution, output checks and each source separately.

## choose scope and lifetime

- `launch` runs `argv` directly, once. `prepared` also allows startup flags, helpers and instrumentation. a source with `hold_before_work` waits for its preparation handshake before releasing the workload. startup code can run before that boundary.
- `attach` takes a `pid` instead of a command. inspection requires operating system access. the process lifetime is checked again at dispatch. an observed executable change within that lifetime has a separate image identity. use explicit `peers` or `descendants: true` for additional process accounting. snapshots can miss short processes, threads and image changes.
- the default source is `process`. each selected source is required unless marked optional, for example `{"id":"hardware","optional":true}`. preview checks the selected mode, resolved executable, declared inputs and known incompatibilities. tool versions, device access and permissions can still fail during acquisition.
- `interval_ms` defaults to 50 and `preparation_ms` to 5000. omit `duration_ms` to observe until exit, target loss or a control request. supplied millisecond settings range from 1 through 86400000. profile engines may use their own sample period. preparation includes binding checks, so a large binary may need a higher deadline.
- `stop` and a duration limit end observation. a released program may continue and write output. a held launch is cancelled before release. `terminate` targets the owned root only. existing processes and their descendants remain outside that authority. `pending_cleanup` indicates temporary output retained until the owned root exits.
- `process`, `threads` and `hardware` can join or leave during observation. rejoining starts a new generation. a late source has no observations from before it joined.

## operating system sources

| id | measurement and limits |
| --- | --- |
| `process` | cumulative user and kernel cpu time in ns, resident memory in bytes and available native accounting fields. inspect the definition and units on the rows. resident memory uses procfs rss on linux, process accounting on macos and working set on windows. |
| `threads` | cumulative per-thread cpu time in the root process. linux includes last CPU, state, priority, scheduling policy and visible `schedstat` runtime and runqueue wait. zero wait can reflect disabled accounting. macos thread handles have snapshot scope. missing thread reads can leave partial results. |
| `hardware` | macOS process cycles and instructions from `proc_pid_rusage`, Windows process cycles from `QueryProcessCycleTime` and system processor frequency states where available, Linux leader-thread counts via `perf_event_open`. see [CPU counters](#cpu-counters). |
| `macos.vm` | samples the root process's virtual size, resident bytes, physical footprint and cumulative faults. `lifetime_peak_footprint` can include work before recording began. the largest sampled value covers only the observed reads. `vm_regions` lists at most 1024 mappings per snapshot, with addresses and counts of private, shared and swapped pages. shared pages can appear in several mappings. the scan is non-atomic. inspect `vm_incomplete` for missing data. process memory limits and commit charge remain unknown. `host_vm` reports system page size, memory, swap and raw pressure level separately. see the [reserve, touch, share and release control](../engine/capture/tests/macos_vm.rs). |
| `macos.sockets` | reads TCP and UDP descriptors from the selected process with libproc. the recording includes numeric IP addresses and ports. it retains state, queue sizes and high-water marks in bytes without reading payloads. a descriptor can be reused and several descriptors can share a socket. the kernel generation is metadata. snapshots cannot establish a lifetime or a transfer total. a full list of 2048 descriptors, more than 256 socket descriptors or a failed socket read marks the snapshot incomplete. |
| `macos.nettop` | explicitly runs `/usr/bin/nettop` for the selected process on each read and once to check a late join. this can delay sampling across sources. each read allows 500 ms, 1 MiB of input and 256 TCP or UDP entries. `connection_traffic` keeps numeric endpoints, reported byte counts, TCP round-trip times in ms and native fields including `re-tx`. `process_traffic` overlaps those rows. totals can predate recording and the set of sockets can change. an empty snapshot leaves traffic unknown. no payloads or DNS lookups. the [local transfer control](../tests/external.py) checks two connections, cancellation and reuse. |
| `macos.instruments` | requires Xcode profiling access. `instruments` selects `time`, `system`, `counters` or `metal`. see [recording with Instruments](#recording-with-instruments). |
| `macos.unwind` | prepared wall stack snapshots of native arm64 and x86-64 programs. each thread pauses briefly for a register and stack copy. requires the [linked helper](#macos-thread-stacks). |
| `macos.sample` | one `/usr/bin/sample` run for one second at 5 ms. this can pause the target. it yields aggregate thread wall stacks with full paths. optimized callers may be absent. a live recording binds the matching reported pid to a target only if the same process instance is still visible after the report. otherwise inspect `target_unverified`. imports retain report metadata without inferring an instance. rank by `wall/count`. individual sample times and cpu ownership are unavailable. list files under `.dSYM/Contents/Resources/DWARF/` explicitly in `inputs` to add file, line and inline information. the reader checks SHA-256, matches the binary image UUID and accounts for the slide. aggregate frames with several addresses keep their reported precision. 32 MiB input limit. |
| `linux.unwind` | opt in to temporarily stopping threads for wall stack snapshots on aarch64 and x86-64. requires same-user `ptrace` and `process_vm_readv` access during recording. no target helper or frame pointers required when the build supplies unwind tables. synthetic controls run with `python3 scripts/test.py native-unwind`. |
| `linux.perf` | samples the software task clock or a [hardware event](#cpu-counters) via `perf_event_open` for up to 64 visible root threads. `interval_ms` selects the software sampling period and thread discovery interval. preserves user instruction pointers, up to 128 raw user frames, CPU IDs, preemption flags, migration, elapsed time between adjacent switches, throttling, inline losses and final counters where supported. a gap breaks the interval. off-CPU time can include both blocking and waiting for a CPU. select `linux.images` alongside it to check sampled addresses against the bound main executable and shared libraries at mapping snapshots. execution replacement or lost records stop resolution. short tasks, startup and a final loss on older kernels can be missed. use `python3 scripts/test.py linux-perf` for a busy and sleeping worker control on permitted hosts. |
| `linux.io` | procfs snapshots of up to 256 threads and 256 leader descriptors. retains paths, offsets, flags, mount and inode numbers, syscall type, request size, wait channel, state, switch counts and per-task I/O totals where permitted. excludes file contents and argument buffers. a snapshot cannot establish operation duration, completion, a continuous wait, descriptor lifetime or a specific wakeup cause. |
| `linux.sockets` | retains numeric local and peer addresses and ports for tcp and udp sockets matched to the selected leader's descriptors. reads up to 256 descriptors and 4 MiB per [network namespace table](https://man7.org/linux/man-pages/man5/proc_pid_net.5.html). no payloads. `socket_queue` lists descriptor aliases together. [tcp queues](https://docs.kernel.org/networking/proc_net_tcp.html) use sequence bytes, listeners count pending connections and udp queues report memory bytes. `unrecovered_rto` is a current timeout count. inspect `socket_snapshot` or `sockets_incomplete` for coverage. for established TCP sockets in the observer network namespace, `tcp_info` includes the kernel’s smoothed RTT, retransmissions and transport byte counts as available. an exact netlink query checks the endpoints and inode. compare `socket_cookie` within a network namespace. a shared descriptor can include work by other processes. wire totals and application attribution remain unknown. |
| `linux.vm` | virtual and resident memory, shared and private pages, proportional set size, swap and peaks from procfs status and smaps_rollup. maps keeps addresses, lengths and permissions, up to 1024 ranges and 4 MiB input per tick. shared mapping flags alone do not establish shared residency. system memory from meminfo and pressure stall data remain host scoped. check `vm_incomplete` for restrictions and truncated reads. |
| `linux.host` | visible CPU ticks from `/proc/stat`, online logical processors and visible cpufreq policies are host-scoped. the selected process separately reports soft and hard limits, namespace identities, visible PID chain and leader affinity. driver-reported frequency can differ from current hardware frequency. |
| `linux.cgroup` | shared cgroup v2 cpu and throttling counters, cpu quota, effective cpu list and visible memory limits. requires the v2 root at `/sys/fs/cgroup` and membership visible within 64 KiB. the selected process identifies the group at the read endpoints. ancestor limits and intervening moves can be unknown. |
| `linux.images` | changed executable mappings and the bound main image's little-endian 64-bit elf symbols. limits are 4 MiB of mappings, 64 MiB of executable bytes and 16384 symbols. a mapping alone establishes no execution count. |
| `windows.vm` | process working set, private and shared commit, peak and fault counters, and up to 2048 virtual regions per tick. VirtualQueryEx uses process query access and retains addresses and protections. committed bytes do not establish swapped bytes. system memory load and commit limits stay separate. |
| `windows.sockets` | numeric ipv4 and ipv6 endpoints associated with the selected pid. [tcp](https://learn.microsoft.com/en-us/windows/win32/api/iphlpapi/nf-iphlpapi-getextendedtcptable) reports state and peer where applicable. [udp](https://learn.microsoft.com/en-us/windows/win32/api/iphlpapi/nf-iphlpapi-getextendedudptable) reports local bindings only. no payloads or kernel tracing. |
| `windows.images` | changes in the root process's loaded modules. the reader uses Toolhelp snapshots and reads PE headers from process memory. a snapshot covers at most 2048 modules and can miss intervening reloads. |
| `windows.etw` | system-wide process, thread, image, scheduling, sampled cpu and stack events. requires explicit `"etw_scope":"system"` and kernel tracing privileges. adding `"etw_io":true` enables file, disk and network events for **all processes**. |

the following sources require `prepared` mode. use `sdk` with the language in the setup instructions to obtain the helper and a matching example.

| id | setup and limits |
| --- | --- |
| `linux.calls` | use `linux-calls`. compile measured c or c++ units with `-finstrument-functions`, link `calls.c` with `-rdynamic -ldl`. reports entry stacks up to 128 frames and 8192 events. callbacks use locks, are unsafe in signal handlers and omit uninstrumented functions. loaded addresses are checked against the executable ranges and matched to embedded DWARF. inspect dropped events and outstanding frames. |
| `linux.wall` | use `linux-wall` with glibc on aarch64 or x86_64. link `wall.o` and enable frame pointers. reserve `SIGRTMIN+7` for the helper throughout the run. a monotonic timer interrupts the initial thread and reads its frame links via `process_vm_readv`. up to 8192 samples and 64 frames each. other threads, inlined code and omitted frame pointers limit coverage. the executable and its mapped libraries supply sized elf functions and embedded DWARF information where available, including file, line and inline locations. explicit `.debug` files in `inputs` (32 MiB total) are also accepted for this source, `linux.calls` and `linux.perf` with `linux.images` when SHA-256, GNU build ID and architecture checks succeed. other addresses keep unknown labels. |

### macOS thread stacks

request the `macos-unwind` sdk, compile `unwind.c` using the supplied `prepare` command and link `unwind.o` directly into a native, thin Mach-O executable. the sdk includes a Rust example. for C and C++, keep the object files until `dsymutil` has generated the dSYM. include the actual DWARF file and any libraries you want resolved, for example

```json
{"mode":"prepared","argv":["./probe"],"sources":["process","macos.unwind"],"inputs":["probe.dSYM/Contents/Resources/DWARF/probe","libwork.dylib","libwork.dylib.dSYM/Contents/Resources/DWARF/libwork.dylib"]}
```

preview checks the executable and helper marker without starting work. the linked helper uses a private, immediately unlinked shared memory channel set up for that launch. it closes the inherited descriptor and prevents inheritance of the mapping. its observer thread briefly suspends each other thread and copies registers and up to 64 KiB from the stack mapping before resuming it. the helper can affect scheduling and application latency. it requires no signals or external task port. `macos.sample` remains available separately for aggregate attachment to a running program.

the recording retains addresses, thread identities, observed Mach run states from before suspension and acquisition windows. stack memory and registers are discarded. these are wall observations, including waiting threads. they do not establish CPU time or invocation counts. the walker uses compact unwind or DWARF and can fall back to frame pointers. an unverified image stops the walk, including system libraries outside the selected inputs. inspect `unwind_gap` on truncated stacks and `unwind_incomplete` for missed threads and mapping or symbol failures.

each request covers up to 64 threads and 128 frames each. dyld callbacks track up to 1024 images. a mapping change during acquisition invalidates that batch. the walker binds up to 16 mapping generations. resolution matches the running executable, loaded UUIDs, reviewed SHA-256 digests and dSYM architectures. up to 64 reviewed binaries totaling 64 MiB and 32 MiB of dSYM files are read. `python3 scripts/test.py native-unwind` checks optimized C, C++ and Rust callers and an inlined library function against `dwarfdump` and `atos`.

### linux shared libraries

`linux.unwind` uses `PTRACE_SEIZE` and `PTRACE_INTERRUPT` on up to 64 selected process threads per scan. it can disrupt syscalls or conflict with debuggers. preview never attaches. select it at launch or initial attach. the reader checks lifetimes, copies up to 64 KiB of temporary stack data per thread and releases each thread before walking. the recording retains instruction pointers, including up to 128 frames per stack. raw stack bytes and registers are discarded.

the walker uses verified image unwind data with a frame pointer fallback. add shared libraries and separate `.debug` files to `inputs` where relevant. executable mapping changes trigger a fresh binding up to 16 generations. a change during the read invalidates that batch. changes between reads may be missed. long initial symbol reads can miss short work. check `unwind_incomplete` for sampling losses and `unwind_gap` for a truncated caller chain. a wall sample can include a sleeping thread. it establishes neither an invocation count nor cpu time.

`linux.calls`, `linux.wall` and `linux.perf` with `linux.images` match shared objects by mapped device, inode, file offset and executable elf segment. prepared captures bind at the loader-ready gate. other captures bind at the initial snapshot and can miss startup libraries. hunin checks the mapping and the open file again when draining samples. a library that disappears, changes or cannot be verified stays unresolved. changes between snapshots and libraries loaded later can escape these checks.

where access to `/proc/PID/map_files` is restricted, include the library in `inputs`. for example, use `"inputs":["libwork.so","libwork.debug"]` for a stripped library and its separate debug file. hunin checks the reviewed digests, the mapped library identity and the debug file's architecture and build id. paths printed by the target grant no file access. the limits are 64 mib for the main executable, up to 64 shared objects totaling 64 mib and up to 64 separate debug files totaling 32 mib per source. use `python3 scripts/test.py linux-libraries` on glibc with a c compiler and binutils.

## CPU counters

`discover` lists candidate events in `host.profile_sources`. passive discovery reads local definitions. actual counter access, scheduling and multiplexing depend on the bound target and other users of the hardware.

on macOS, `processor_definitions.native` preserves the matching system KPEP dictionary, including event numbers, descriptions, masks and aliases. `hardware` reads the fixed process accounting fields. where available, version 6 supplies separate performance-core readings (`ri_pcycles`, `ri_pinstructions`). the total already includes those cores. a zero of uncertain origin remains a raw reading. a positive cycles row exposes `paired_instructions` from the same call and core scope when available. privilege filtering and counter wrap handling remain unknown. use the [CPU Counters template](#recording-with-instruments) for sampled evidence. dictionary entries alone do not grant programmable counter access.

on Linux, `hardware` counts user-mode cycles, instructions, cache references, misses, branches and mispredictions independently by default. `linux_events` replaces that set. a shared group name requests simultaneous scheduling on the same PMU with one privilege filter (`user`, `kernel` or `user_kernel`). for example

```json
{"sources":["hardware"],"linux_events":[{"name":"cycles","group":"ipc"},{"name":"instructions","group":"ipc"},"dtlb_read_misses"]}
```

the first member carries `group_values` for paired changes. inspect raw kernel-extended counts, `enabled_ns`, `running_ns` and interval scheduling before interpreting the change. zero running time supports no count for that period. a short or inconsistent read interrupts the entire group. other groups remain independent. hunin never automatically scales, splits or replays the measurements.

`pmus.devices` retains the kernel's aliases, field layouts, CPU masks and capabilities. on a selectable CPU PMU, specify `pmu` and a native event `name`. optional `terms` maps the PMU's field names to unsigned values. choose a specific PMU when the machine has different core types. system-wide and uncore devices remain inventory only.

`linux.perf` samples a hardware event with `"linux_sample":{"event":"cycles","period":1000000,"precise_ip":0}`. this is a requested period in events. inspect the actual `period_events`, `exact_ip`, CPU, losses and final scheduling times. the sampling source requests user mode only. unsupported precision can prevent opening an event.

## recording with Instruments

select `macos.instruments` to attach xctrace to a verified process. a prepared helper such as `python.wall` or `metal.compute` waits for the tracing notification before user work. allow for startup with `preparation_ms` of 30000. ordinary launches and existing processes may run before xctrace starts. check the ready event. the observer stops after 60 seconds at most. finalization allows up to 90 seconds for external tools, plus publication.

- `time` is the default. read time profiler samples under `sample_weight/ns`. this is a nominal sampling weight. a sample has no known duration. original addresses, image paths and UUIDs, thread and process identifiers remain on the trace clock.
- `system` adds thread activity, virtual memory faults, system calls, filesystem activity and network connections. inspect `schema` and `native`. `virtual-memory` rows include `size_bytes` where available. rows can describe other processes, addresses and paths on the machine. check the PID and trace interval before attributing work.
- `counters` uses the CPU Counters template. in `MetricTableForThread`, `instruments.metric` rows give thread cycle totals and average fractions for delivery, discarded, processing and useful work where available. inspect `native` for the template's metric name and aggregation. the samples also carry raw `counter_values` vectors and core labels. the meaning of each hardware slot depends on the template and is left unresolved. `core_type` preserves the reported class where available. `MetricAggregationForProcess` can contain overlapping buckets with different `is_precise` values. inspect `reported_integer` and `reported_decimal` separately. a process decimal may exceed one. `instruments.provider` records the counting mode and nominal sampling period when the table declares them.
- `metal` adds GPU counters, resource events and Metal application events. device-wide counters include competing work. inspect the accelerator and counter definition, queue, resource and command buffer links where present.

in system traces, filter `thread-state` by `worker` and `state`. sum `running_ns`, `runnable_ns`, `blocked_ns` and `interrupted_ns` separately. these are reported intervals. `context-switch` has point transitions, priorities and cpu labels where available. a wait event address identifies the reported address only. `relations` shows `made_runnable`, `preempted` and `yielded_to` when the trace identifies the peer thread. thread dictionary ids apply within one export. a wakeup alone cannot establish lock ownership. on `syscall`, use `on_core_ns` and `waiting_ns`. on `FsSyscall`, `logical_read_bytes` and `logical_write_bytes` describe logical transfers. physical disk traffic can differ.

check `syscall_timing` before treating the reported times as parts of a call. `exceeds duration` flags a conflict even if only one component is present. `syscall_timing_warning` explains the conflict. `matches duration` and `below duration` compare both reported components with the interval. `incomplete` means a comparison needs more data. missing values remain unknown. totals of `on_core_ns` and `waiting_ns` include all selected reports, including conflicts.

query `kind: "instruments.provider"` for the table names and settings exposed by this recording. inspect a separate table of contents using `format: "instruments-toc"`. on a new plan, `"instruments_tables":["process-info"]` requests an additional export from the selected template. this may include activity outside the target. select up to eight names. each matching table has its own index, with a limit of eight additional exports. a missing table or a failed export makes the source incomplete. the plan does not add instruments to satisfy a table request.

the original bundle is a zip archive containing `run.trace`. its table of contents and exported XML are separate originals. when the target lifetime cannot be verified at readiness, only the original bundle is eligible for retention. each export checks the executable against the preview. open the original bundle with Instruments. import an exported table using `instruments-xml` or `metal-xml`. offline reads do not start a profiler.

use `get` to find an original's `tables`, then pass its id as `artifact` to `query`. an event's `stack_ref` names a backtrace in the same original, source generation and recording. stack queries can resolve it even if the definition is outside the selected interval. a time sample with missing frames contributes to unresolved weight.

if the archive cannot be published, check `cleanup.instruments` for its private directory, reason and measured size. `space` reports the last recorded byte count. when `cleanup.instruments.archive` contains a digest, use `import` with the full zip path, its `format` and `sha256`, and the recording id as `late_for`. this saves a separate copy of the archive. the earlier recording remains unchanged. keep the staging directory until you have verified the copy.

## windows capture and original files

`windows.sockets` reads system tables in memory and filters by the binding pid before retaining `socket_endpoint` rows. the selected process must belong to the recording user and remain alive through the read. the limit per protocol and address family is 16 MiB of table data and 256 matching endpoints per snapshot. inspect `sockets_incomplete` for unreadable tables and omitted matches. the tables cannot establish shared handle ownership, endpoint lifetime, queue sizes or bytes transferred.

the windows `process` rows include membership in any job and available processor masks. membership alone cannot identify a shared job or establish a cpu quota. system accounting includes idle time in the kernel value. inspect the processor group before comparing with totals. the `threads` source reports creation time, cpu time, affinity and cycles when accessible.

windows discovery lists ETW profile sources and their intervals without starting a recording. the list says nothing about whether a selected host can measure a particular event during work. `process` includes job membership, observed working-set bounds and power throttling settings. job limits apply only to a job shared with the observer after membership verification. further nested limits can be hidden.

use `windows.etw` only when authorized to retain machine-wide evidence. the raw ETL can include other programs' command lines and paths. `etw_io` can also expose network addresses, ports and file paths. private argument indices and rolling capture are incompatible with this source. the observer attempts to start its own kernel session before launch, without changing privileges or stopping competing sessions. the observer stops on detach or exit.

for logical processor counters, choose distinct numeric `source` identifiers from `host.profile_sources.sources` in an ordered `etw_pmcs` array. each session requests a single group on context switches. access, competing sessions or a hardware limit can prevent arming. `windows.etw.pmc` retains the raw vector with its CPU, QPC and `switch_record`. the request supplies the expected order. the vector carries no source IDs. inspect the ETL report for missing or malformed arrays. these totals include other work on the CPU. neither thread owns the totals. on an authorized Windows host, set `HUNIN_TEST_ETW_PMCS` to a JSON array of local source numbers to include the group in the opt-in ETW control.

the recorder limits the sequential ETL to 32 MiB. on windows, `windows-etl` reads a QPC trace with a matching pointer layout. check the report's loss, malformed and unprojected counts. the reader projects up to 175000 recognized events with a 30 second buffer deadline and bounded expansion. recorded observations can be queried on another host. reopening a bare ETL lacks the recording clock anchor, loaded PE identities and debug inputs.

select one process lifetime before interpreting `cpu/count`. one sampled profile record contributes one observation. a stack requires the original QPC, thread, process and matching leaf within consistent lifetimes. ambiguous samples retain their instruction pointer. explicitly list local `.pdb` files in `inputs` for symbol lookup up to 32 MiB in total. the reader checks the input digest and matches the PE CodeView GUID and age before applying names, source lines and inline chains. a path alone never authorizes a debug file read.

file requests, disk transfers and transport sizes have different boundaries. use `init_record` to inspect a matched request, `create_record` for a file object and `connection_record` for a TCP lifetime. transport sizes do not establish wire or application byte counts. event coverage depends on the provider version. DNS, TLS, cache hits and physical media service time are unresolved here.

the opt-in `python3 scripts/test.py windows-etw` control launches test workloads, traces the entire host including i/o and reopens the resulting ETL. use it only on an authorized windows host.

## runtime and application sources

combine `process` and `sdk` with one runtime profiler. `node.cpu` and `node.memory` can run together. keep startup profiler flags out of the original command when selecting the corresponding source.

| id | preparation and evidence |
| --- | --- |
| `sdk` | use a bundle from [sdk](../sdk) or emit one json object per line to `HUNIN_SDK`. include the launch pid, kind and name. numeric values need a unit. pair `start` and `end` with an operation id. sequence numbers, when present, start at one within a producer. use unique producer identities for independent writers. checks compare the latest accepted named value. |
| `go.cpu` | use `go`, call `ArmCPU` before measured work and call its returned finish function. requires exclusive `runtime/pprof` access. the cpu profile arrives at exit, independently of sdk events. |
| `python.cprofile` | pass a script immediately after the cpython or pypy executable. collect cProfile totals on exit. worker coverage depends on the interpreter. use `python.calls` separately for timed calls and worker identities. |
| `python.wall` | pass a script immediately after the cpython or pypy executable. the wrapper samples other python threads with `sys._current_frames`. the gil can delay the sampler. each stack is bounded to 512 python frames and the sample stream to 15 MiB. inspect `wall_end` for total snapshots and any sampler failure. a changed snapshot hook or a missing closing report leaves coverage incomplete. `worker` follows the same thread object across snapshots, even if the interpreter later reuses its `ident`. if the lifetime is unknown, the worker is scoped to one snapshot. `native_tid` is the OS thread id when available. |
| `python.memory` | cpython script with `tracemalloc` available and inactive. records gc callbacks, traced live and peak bytes and an exit snapshot with depth 16 and up to 4096 sites. includes helper allocations. |
| `python.calls` | set `function` to a code name. `sys.setprofile` covers the main thread. new workers require `threading.getprofile`. the summary includes worker totals, a builtin probe and the hook checks at exit. a replaced hook leaves a partial interval. up to 8192 ordered events preserve caller sites, returns and reported native transitions. a runtime can implement a builtin without a native call event. `domain` distinguishes a python frame from a reported native call. native locations describe the calling frame. module and qualified function names come from the native callable. recording-local `frame_code_instance` separates recompiled code. `jit_settings` reports interpreter settings when available. it cannot show whether a particular frame ran compiled code. |
| `pypy.jit` | launch a pypy script with exclusive [jit hooks](https://doc.pypy.org/jit-hooks.html). collect up to 8192 notifications or 15 MiB during `runpy`, including helper activity. use a separate launch for wall samples or calls. |
| `ruby.wall` | collect wall stack snapshots of other threads in the same ractor with `Thread.list` and `backtrace_locations`. a sleeping thread may appear. the global vm lock can delay sampling. each stack is bounded to 512 frames, the stream to 15 MiB. inspect the closing `wall_end` for missed stacks. |
| `ruby.calls` | set `function` to a method name. TracePoint records calls, returns and transitions within the method, with exceptions, thread starts and ends and fiber switches. inspect `events_complete` and `dropped` after the first 8192 events. the method total can remain exact when event order is incomplete. `worker` and `fiber` are ruby object ids. `native_tid` reports the OS thread when available. both ruby sources use `CLOCK_MONOTONIC` with a separate alignment on unix. |
| `php.calls` | pass the exact, case-sensitive Xdebug monitor name (for example `work` or `A->work`) and optionally the absolute `xdebug` extension path. probes bracket script execution. check `complete` before using zero as the call count. clearing the log, replacing or disabling the monitor, and shutdown without returning from the script leave partial evidence. elapsed ns exclude setup and monitor retrieval. allocator readings are bytes in use at those boundaries. the peak includes setup and other process activity. |
| `node.cpu` | an inspector preload starts a v8 cpu profiler in the main isolate and each inheriting worker. the profiler exports at isolate exit. hunin checks the pid, worker id and profile digest. a missing worker export leaves a partial recording. the limit is 128 isolates and 64 MiB across their profiles and bindings. |
| `bun.cpu` | javascriptcore cpu samples from the main vm with `--cpu-prof`. the profile arrives at exit. worker callbacks can emit `bun-sampling` traces on a separate clock. the export alone does not establish a script build. |
| `deno.cpu` | use `deno run --allow-write --allow-sys=inspector` followed by the script. add `--allow-env=HUNIN_SDK` for sdk reports. the inspector preload exports on `beforeunload`. explicit exits can skip export. |
| `node.tasks`, `deno.tasks` | use alone or with the matching cpu profiler. the preload records runtime `async_hooks` events, including available trigger ids. node also observes worker creation and inheritance. deno needs `--allow-write` and reports main-isolate callbacks only. expect up to 8192 reports per isolate, with synchronous writes that affect scheduling. |
| `node.memory` | preload the main isolate with an inspector heap sampler at a 32768-byte interval. reports heap statistics, observed gc entries and sampled allocations still live at `beforeExit`. |
| `hotspot.jfr` | start java with a profile recording dumped at exit. set `jfr_tool` to the jdk `jfr` executable for samples, gc, compilation, allocation, wait, file, socket and loss events. |
| `coreclr.eventpipe` | run via `dotnet`. retain the startup eventpipe trace. for runtime event and stack conversion set `eventpipe_tool` to the executable built from [TraceExport](runtimes/eventpipe/TraceExport.csproj) with the .net 10 sdk. |

node and deno preloads collect v8 script identities and execution contexts. only requested and profiled module metadata is retained. for source attribution add generated scripts and any separate `.map` files to `plan.inputs`. matching source bytes are retained. loaded script urls and hashes must agree. node type stripping must reproduce the exact engine hash before retaining an original location. deno can remove a final inline map, so hunin also checks the hash of the code before that comment. keep inline and external maps private. check `cpuprofile.script` rows for mismatches and `omitted_scripts` for metadata loss. the generated location remains available without a matching map.

for direct deno typescript, supply both the original module and the generated JavaScript with its source map as recording inputs. on a deno version with `transpile`, prepare an independent output with `deno transpile --no-config --no-check --no-lock --no-remote --no-npm --source-map inline -o generated.mjs app.ts`. continue to run `app.ts`. for `--source-map separate` include `generated.mjs.map` too. hunin checks the V8 script hash, output file name, source URL and embedded original bytes. ambiguous or mismatched output leaves the generated location intact.

to identify bun main-vm modules, explicitly choose `bun_scripts` in a prepared plan with required `bun.cpu`. list up to 32 exact paths from `inputs` ending in `.js`, `.mjs`, `.ts` or `.mts`. include separate maps in `inputs` too. the limit is 32 maps and 4 MiB combined. a preload supplies the selected snapshots through bun's loader. it adds one statement in memory before a final map comment. this can affect behavior and timing. the statement briefly replaces `Error.prepareStackTrace` to observe the calling module's script id. hunin matches the id and url against the native profile. the profile header's `module_status` lists loads, probe counts and unbound modules. a module that never reaches its probe keeps its reported location without a build match.

deno and bun workers need explicit instrumentation. import `profileWorker` from the corresponding sdk's `worker-profile.mjs`. in a `node:worker_threads` worker, call `await profileWorker(async () => { /* worker activity */ })` once and wait for it to return before closing the worker. deno needs `--allow-env=HUNIN_JS_PROFILE` in addition to the profiler flags above, even for the uninstrumented control. combine it with `HUNIN_SDK` in a comma-separated list for task signals. without the profiler environment variable the callback runs normally. recording writes register the worker, retain engine output and check pid, worker id and profile digest. a registered worker with no final output leaves a partial recording. unregistered work is outside coverage. bun sampling can continue until worker exit. worker-only metadata does not establish a source build. the limits are 128 isolates and 64 MiB per run.

in the node, deno or bun sdk, wrap a callback with `runTask(name, callback)` to preserve its task across asynchronous calls. to identify a specific handoff, call `handoff()` inside the task and pass the returned string with the application's message. the receiver uses `runTask(name, callback, transfer)`. query `relations` for the application-reported send and receive links. [the javascript controls](../tests/javascript.py) include an unrelated callback in the same worker.

### application signals

use `event` for a named event and `mark` for a point in time. distinguish an `increment`, running `total`, point `gauge` and individual `value`. give each number a unit. a `check` reports an application value. set `checks.sdk` to the expected values and check stdout or stderr separately.

the [python bundle](../sdk/python/hunin.py) can report a nested measurement and a handoff in one delivery.

```python
observe("custom", "response", {"payload": {"size": 1777}},
        fields={"value.payload.size": {"unit": "bytes", "meaning": "decoded payload"}},
        links=[{"type": "receive", "from": {"transfer": "r7"}, "to": {"task": "reader"}}],
        task="reader")
```

use `fields` to discover `value.payload.size` and its units and meanings. query `relations` with `{"node":{"transfer":"r7"}}` to follow the contributed link. the bundles accept `fields` and `links` in their options or encoded json members. in go use `ObserveWith` and supply a distinct `SignalContext.Worker` per independent writer. go has no automatic goroutine identity. in c and c++ keep paired calls in the same thread and translation unit.

query `operations` for boundaries scoped by recording, source generation, target, producer, context and task. use a unique operation id within each scope. a worker change that starts a new writer needs an explicit link. the source summary includes open operations, up to 32 rejected boundary examples, missing sequence numbers, the byte budget and truncation. a gap can include a rejected delivery. the recorder cannot count events a writer never flushed. [the signal controls](../tests/signals.py) exercise overlapping socket reads, an interrupted operation and a truncated stream.

### go http requests

build the optional `http.go` from `sdk` language `go` with `hunin.go` and use `&HTTPTrace{Base: transport, ReadSizes: true}` as the client's transport. use the standard go transport with context cancellation. when replacing `http.DefaultTransport`, pass the previous transport as `Base`. set `Task` to a function returning a caller-assigned task id to group related requests. inspect `Err()` for delivery failures. this adds synchronous writes. recording includes network addresses and ports. the adapter omits headers, urls, body contents and error text.

each `http.round_trip` operation ends when the transport returns headers or fails. inspect `http.*` callbacks by operation. DNS, connect and TLS events may overlap or outlive that interval. `value.callback_ns` is the observed callback offset from the go SDK origin. repeated writes or connection assignments stay separate. `http.assigned` links requests to the same observed TCP or TLS connection object within the transport, including overlapping HTTP/2 streams. the adapter holds up to 256 such objects for its lifetime. later unknown connections have no id. an assignment does not establish server execution.

`ReadSizes` wraps ordinary response bodies and can hide optional methods such as `WriteTo`. `http.read` reports bytes returned by the response body reader, possibly after decompression. this includes bytes the go client drains internally when following a redirect. a close without EOF leaves completion unknown. request payloads, wire bytes and retransmissions are unresolved. run `python3 scripts/test.py go` for the concurrent cancellation check against an independent loopback peer log.

### pypy compilation

filter `pypy.jit` by `name: "jit_compile"`. each compilation has a recording-local `generation` and the reporting thread's `worker`. a python location includes a `code_instance` that distinguishes code objects sharing a name and file. bridges may lack a location. inspect `jit_abort` and `jit_trace_too_long` separately for unsuccessful tracing.

the timestamp marks delivery of a notification. an assembly address can be reused. `prior_generation_at_address` points to an earlier notification for the same start address. execution and retirement remain unknown. the hooks cannot report their own missed callbacks or detect replacement. `jit_end` reports the observed interval and local drops. abrupt exit leaves the interval incomplete.

### python aggregates

use `inspect` or `import` with `format: "cprofile"` for a python 3 `cProfile.dump_stats` file. the reader handles the binary numeric and string types used by current cpython and pypy. it rejects unsupported encodings, code objects and cyclic references. it does not execute python. the original survives a rejected import projection.

select `kind: "cprofile.function"` for totals or `kind: "cprofile.caller"` for incoming edges. `value` counts calls including recursion. `primitive_calls` excludes recursion within the function or the specific caller edge. `self_seconds` excludes callees. `inclusive_seconds` can overlap across rows. inspect it separately for each row. the profile supplies no occurrence order, individual samples or worker identities. the same command can include worker calls on one interpreter and exclude them on another.

### managed runtime controls

check `defaults.jfr_events` and `defaults.eventpipe_providers` in `discover` for the built-in selections. omitting the converter retains only the native recording. conversion runs once after exit in a private working directory with a 15-second deadline. preview binds the executable, arguments, recording settings and selected inputs. the original and the conversion have separate delivery outcomes. reading stored data never runs the converter. recordings may contain paths, endpoints, commands and other sensitive runtime information.

with `jfr_tool`, set `jfr_events` to up to 64 qualified names such as `["jdk.ExecutionSample","jdk.Compilation","jdk.FileRead","jdk.FileWrite"]`. an entry can also be an object such as `{"name":"jdk.ExecutionSample","period_ns":10000000}` or `{"name":"jdk.FileRead","threshold_ns":0,"stackTrace":true}`. supply at most one of period and threshold. this enables those events and filters the export. inspect a local jfc file with `inspect` and `format: "jfr-configuration"` to read event defaults and controls. the template and the captured plan show requested settings. the vm decides which settings it accepts and which events it emits. the native profile template still records other events. the export always includes reported `jdk.DataLoss`. explicit selection defaults to zero thresholds for compilation, class loading and definition, monitor entry and wait, sleep, park and file and socket reads and writes. these can increase overhead. `application_bytes` measures runtime calls. `sample_weight_bytes` is a statistical allocation weight. `pause_ns` comes from a pause phase. keep it separate from concurrent phases and collection summaries.

select `jdk.VirtualThreadStart` and `jdk.VirtualThreadEnd` on supporting JDKs to identify virtual workers by their Java thread IDs. an absent OS thread id stays unknown. a `jdk.VirtualThreadPinned` event can identify the carrier during that operation. a submit failure separately names the intended thread.

on Linux with JDK 25, `{"name":"jdk.CPUTimeSample","period_ns":5000000}` requests an experimental CPU sampler using the JFR throttle setting. this also enables and exports `jdk.CPUTimeSamplesLost`. inspect the reported `sampling_period_ns`, `sample_failed` and `safepoint_biased` fields. each observation weighs one count. failed stacks contribute unresolved weight and reported losses are separate. use `jdk.CPUTimeSample/count` as the measure. keep these samples separate from `jdk.ExecutionSample` and `jdk.NativeMethodSample`. a native method sample can include a waiting thread.

with `eventpipe_tool`, set `eventpipe_providers` to replace both default providers. for example, this selection includes task scheduling, execution and wait requests.

```json
{"eventpipe_providers":[
  {"name":"Microsoft-DotNETCore-SampleProfiler","keywords":"0xF00000000000","level":4},
  {"name":"Microsoft-Windows-DotNETRuntime","keywords":"0x100003801D","level":5},
  {"name":"System.Threading.Tasks.TplEventSource","keywords":"0xFFFFFFFFFFFFFFFF","level":5}
]}
```

use up to 64 unique providers with hexadecimal keyword masks and levels 1 through 5. inspect `observed_providers` in the native recording header. absent events leave coverage unknown. allocation tick weight includes other objects allocated since the previous tick. `trigger_object_bytes` applies to the triggering object. a gc pause requires an observed suspension for gc through the start of restart. loss or disordered events disable lifetime matching. use `relations` for task and thread links.

with the task provider enabled, filter `task_phase` for `scheduled`, `execution start` or `execution stop`. a scheduling event can identify both the `creating_task` and the `originating_task` that submitted the work. a wait names the `awaited_task`. asynchronous waits can report a separate `continuation_task`. only synchronous waits on the same worker yield `task_wait_elapsed_ns`.

`schedule_to_start_ns` and `task_execution_elapsed_ns` measure elapsed time between unique events. each has a separate uncertainty field. `execution_task` on a sample identifies the innermost matched execution on that worker, including while it waits. this requires the converter's recording-local process and thread indices. missing or conflicting boundaries can leave samples without task attribution. query `relations` to distinguish observed task links from derived sample links.

explicit portable `.pdb` files in `inputs` supply optional managed source lines, up to 64 files and 64 MiB total. the converter checks the module's PDB signature and age and looks up the method token and IL offset in sequence points. no source files are opened. a stack frame's `generation` is the matching method load event index when the live module, signature, token and code range agree. JFR compile ids identify reported compilation events. sample counts in either runtime cannot establish scheduled cpu time. EventPipe truncation can be unknown.

run `python3 scripts/test.py managed` with the JDK and .NET 10 SDK on `PATH`, `JAVA_HOME` set, and `HUNIN_TRACE_EXPORT` pointing to the built converter. [the live controls](../tests/managed.py) reopen both native files and check overloaded methods, waits, task handoffs, allocations, gc phases and a mismatched symbol file.

## browsers and devices

the `chromium`, `firefox` and `safari` bundles contain a document and script. typescript variants are `browser-typescript`, `firefox-typescript` and `safari-typescript`. set `browser_page` and end `argv` with `{page}`. a private loopback listener serves the bound page as `index.html`. optional `browser_script`, `browser_frame` and `browser_worker` inputs are served as `probe.js`, `frame.html` and `worker.js` under the same random path. keep profiles and page urls private. prepared mode also serves `hunin.js`. sdk delivery is synchronous and can change timings. omitting `sdk` makes `observe` a no-op. in prepared mode use inline source maps with original sources for typescript attribution. by default, attachment by pid observes process resources without connecting to existing documents.

| id | setup and effects |
| --- | --- |
| `chromium.page` | attach to a [selected running document](#attach-to-a-running-chromium-document) with authorized local DevTools access. exercised on macos and linux. the windows connection path has been cross-compiled only. |
| `chromium.trace` | chromium startup tracing in a fresh user-data directory. records the devtools timeline, loading, user timing, Viz, CC and v8 with cpu sampling. traces may include unrelated browser activity. the example dumps the dom. |
| `firefox.profile` | firefox with a fresh profile and gecko profiler shutdown export. requests 4 ms sampling on main, dom worker, renderer and compositor threads. decoding depends on the format version. the example writes a screenshot in the working directory. |
| `safari.timeline` | use `["node","{page}"]` on macos with node 22 or later and existing safari automation permission. launch mode serves the unchanged files. the helper opens one new visible webdriver session with `/usr/bin/safaridriver`, checks the apple listener with `lsof` and `ps`, reads `body.innerText` and up to 4096 buffered performance entries after load, then requests deletion of that session. earlier evictions may be unknown. process rows distinguish the node coordinator from the shared safari app, excluding webcontent. the shared app can stay open. |
| `metal.compute` | build the `metal` bundle with swift on apple silicon. it enumerates visible devices and stage counter sets before release, then records overlapping queues, command-buffer and host waits, stage samples, declared resource ownership and paired clock readings. select one native `metal_set` or use an explicit pass plan. |
| `cuda.events` | build `cuda` with CUDA 12.9 and matching CUPTI headers and libraries on the include, link and loader paths. the default traces runtime and driver calls, graph and direct launches, transfers, allocations, synchronization and events. range metrics require counter permissions and exclusive profiler access. live support needs verification on the selected device. |

### rendering and memory

filter native rows by `browser_phase` for tasks, timers, script work, style, layout, painting, compositing and garbage collection. the exact values depend on the browser. use `{"op":"count","group_by":"browser_phase","where":{"browser_phase":{"present":true}}}` to inspect the available phases. main-thread callbacks and shared renderer samples alone do not prove frame delivery. the native rows can contain private names and urls.

in chromium a `submitted` frame stage identifies a compositor submission. an `aggregated` stage links surface frames to a display frame when Viz supplies both identifiers. use `relations` with a `surface_frame` node and its decimal string id. a `frame_outcome` of `presented` or `dropped` reflects the browser's frame report. the timestamp on this report marks the start of its interval. a separate presentation feedback event can have its own timestamp and no matching frame id. no physical display is established by a headless capture.

chromium heap snapshots and gecko nursery readings are non-additive. `js_heap_bytes` describes a sampled heap size, while `nursery_used_bytes` belongs to a gecko minor collection. neither measures all allocated bytes or attributes a heap to the most recent document.

### browser network events

query `chromium.trace` or `firefox.profile` with `{"where":{"kind":"browser.network"}}`. each row describes a native resource event at its original `index` in the trace or worker marker table. keep the recording, process, clock and `request_id` together. redirects can repeat dispatch under one id. a request can lack a finish event. `timing` includes available dns, connect, tls and request or response phase boundaries and durations in nanoseconds. some intervals overlap. an absent phase establishes neither zero cost nor socket reuse.

- chromium reports `connection_id` and `connection_reused` when available. `encoded_at_response_bytes`, `reported_chunk_bytes` and the successful finish's `encoded_total_bytes` overlap. `decoded_body_bytes` is a separate body count. a compressed response can report its decoded length in the chunk event despite the native field name `encodedDataLength`. a failed finish cannot distinguish cancellation from another failure.
- gecko format 36 can report `cancelled` in the parent and `aborted` in the content process for the same channel. `gecko_count_bytes` can cover different data in each process. inspect each process separately. neither source establishes wire traffic or server execution.

the network projection omits urls, headers and bodies. protect the original files, native rows and workload output, which can contain secrets. run `python3 scripts/test.py browser-network` with `HUNIN_CHROMIUM` set to the headless shell and `HUNIN_FIREFOX` set to firefox. [the loopback control](../tests/browser_network.py) checks a compressed body, a reused connection and a concurrent interrupted transfer against a separate http server.

### gpu controls

run the bundle build in a private directory. the returned plan binds the source files and compiled executable. `baseline`, `strided` and `arithmetic` are optional first arguments. they change memory locality and arithmetic work independently. the probes check every element. the expected first word on stdout is 1777 for baseline and strided. update the plan's stdout check to 2134454577 for arithmetic on Metal. on CUDA the arithmetic output is 1204694065 after five kernel calls with 64 generator steps each.

on Metal, `mixed` follows two overlapping draws with compute in the same command buffer. `small` halves the second draw's scissor width. both check all 4096 pixels and three compute outputs. each queue waits for its own command buffer. timestamp interpolation assumes a linear relation between paired clock readings, with unbounded drift. stage measurements stay with their encoder. to inspect extra instruments counters add `macos.instruments` and `"instruments":"metal"`. the `metal-xml` reader keeps accelerator observations at device scope even if only one process was selected. the public stage sets may expose only timestamps.

on CUDA, use `catalog_build` from the bundle to build a host-only tool. run `./catalog` to see the supported chip names, then `./catalog GA100` to list base metrics and suffixes. `./catalog GA100 sm__warps_active.avg.pct_of_peak_sustained_active,dram__bytes.sum` reports the number of hardware passes for this group. replace the chip name and metrics for your device. the prepared application checks each group against the actual counter availability image before releasing the computation. split incompatible requests explicitly. each group must fit a single hardware pass. the probe uses CUPTI user ranges and user replay. its two graph launches, four graph nodes and two direct dispatches per pass constitute one measured range. CUDA events include a peer wait. theoretical warp limits apply to the launch configuration. achieved occupancy is a separate range metric.

an example with two authorized passes is

```json
{"gpu":{"passes":[["sm__warps_active.avg.pct_of_peak_sustained_active"],["dram__bytes.sum"]],"max_passes":2,"allow_replay":true}}
```

each Metal group takes exactly one set, for example `[["timestamp"],["statistic"]]` on a device exposing both. additional groups repeat the work in the same process with fresh inputs and no cache reset. every additional pass requires explicit authorization. for experiments, declare the same additional count in `replays`. a single trial remains one trial. query `{"op":"gpu"}` with the source's pass summaries included to check membership, discrepancies, workload state, output checks and original timing. native Nsight Compute raw CSV, Nsight Systems nanosecond traces and Instruments Metal XML can be imported separately as `ncu-csv`, `nsys-csv` and `metal-xml`. combined vendor reports leave individual pass boundaries unknown.

the retained JSONL includes the original counter endpoints or CUPTI images. for a trusted CUDA recording, decode a `cupti_image` record's `counter_data_hex` as binary, for example with python's `bytes.fromhex`. use `./catalog --read CHIP metric1,metric2 image.bin` for the corresponding `counter_schedule` entry. this invokes the vendor reader without launching the measured application. reading stored observations requires no live driver.

## retention and interpretation

- launch input defaults to eof. pass `stdin` as a string. inherited `HUNIN_*` variables are removed. stdout and stderr are drained separately, retaining the first 1 MiB each. inspect omitted bytes and truncation. redirected pipes still open after the 100 ms close wait can leave an incomplete prefix.
- non-rolling profiler streams retain the bytes read from the original descriptor as `jsonl`. a truncated stream uses `jsonl-prefix`. SDK observations are published directly.
- each original has a 64 MiB import limit. each stream has a 16 MiB delivery limit. the recorder trims oversized open stream files while polling. this does not bound all temporary disk use, including output between polls, detached producers and vendor-created files. treat paths, arguments, output, native profiles and application events as sensitive.
- `time_ns` on process readings is relative to the recording's monotonic clock. keep source timestamps, receipt times and clock uncertainty distinct. a missing aligned timestamp cannot establish ordering against other sources. inspect sampling gaps, dropped events, rejection counts and source coverage even when output checks pass.
- new periodic OS snapshots include the read window `time_bounds` from `read_start_ns` through `time_ns`, inclusive. a query cutting through the read leaves membership indeterminate. rolling saves select by `start_ns <= time_ns < end_ns` and report uncertain reads on either side of the boundary in `uncertain_membership.retained` and `uncertain_membership.omitted`. a counter change can be known even when elapsed time is uncertain.
- `rolling: {}` requests a volatile buffer of up to 10000 rows and 8 MiB. the maximum settings are 500000 rows and 64 MiB. use periodic sources or `python.wall` and `python.memory`. save an interval before analysis. exit-only profiles require ordinary recording.
- there are no automatic privilege changes, general native unwind or automatic device replay. `chromium.page` requires a specific authorized document. collection overhead depends on the workload. use separate controls to assess it.


### attach to a running chromium document

use this only with an authorized browser already listening for DevTools on IPv4 loopback. get the browser pid and port from the existing owner. use the selected page’s `Target.getTargetInfo` target id and top frame’s `Page.getFrameTree` loader id. use the same target through preview and recording. these values are examples.

```json
{"mode":"attach","pid":30102,"duration_ms":5000,"sources":["chromium.page"],
 "browser_context":{"port":9231,"target":"0B33892CDC654CAFB5036DBA80F4C98E","loader":"EFD9AE090A641783F50DD809858D64F8"}}
```

preview checks the selected process and plan without contacting DevTools. recording checks the same-user listener and accepted connection against the process lifetime before sending a handshake to that page. on macos this uses `/usr/sbin/lsof`. use 100 to 30000 ms, allowing time for the checks. the recorder never enumerates tabs, navigates, evaluates code, changes browser flags or terminates the browser. enabling the debugger and profiler can slow or pause work and interact with existing debugging clients. keep the port and recording private. other contexts can appear transiently in protocol messages.

by default the profile covers the top document’s default execution context. keep `target` and `loader` bound to that document when adding one of these selections to `browser_context`. each additional id uses 32 uppercase hexadecimal characters.

| additional fields | observed scope |
| --- | --- |
| `frame` and `frame_loader` | one nested document visible in the page’s DevTools frame tree. use the child’s `id` and `loaderId`. every ancestor loader must still match at stop. a frame in a separate DevTools target can be unavailable. |
| `worker` | one dedicated worker by its existing target id. the page’s worker session must report that id. a worker from another tab is rejected. |
| `follow_workers: true` | the top document and up to eight existing or newly reported dedicated workers, each with its own profile. a lost worker can leave the others usable. |

either worker choice enables automatic attachment to dedicated workers through that page’s DevTools session. it does not hold new workers waiting for a debugger. sibling metadata can arrive, but only selected workers receive profiling commands. a worker may originate in a child frame. its creating frame stays unknown. shared workers, service workers and workers not reported by the page are outside this scope.

`browser.attached` records the execution lifetime and browser version. document profiles keep script leaves attributable to that frame and its exclusive resources. V8 can reuse one script id when multiple frames load the same URL. the recorder checks the resource tree before and after arming and again at stop. it excludes shared resources and scripts without a matching resource, including late additions. navigation or a detached frame can invalidate that check. script URLs and function names can be sensitive.

the `cpuprofile` header gives included and excluded sample counts and the recording-relative times when available. `started_ns` and `stopped_ns` mark responses to profiler commands. the samples retain their own V8 clock. deltas span retained samples, and ancestor paths can be incomplete. early worker execution can precede discovery. check `browser.context_gap`, `browser.worker_gap` and the source status for incomplete profiles. separately requested process measurements still cover the shared browser process.

to resolve generated positions, supply local paths in `inputs`, for example `["dist/main.js","dist/main.js.map"]`. the recorder matches the engine script hash to the declared bytes. it accepts inline maps or an explicitly supplied sibling map named in the final source map directive. a separate map must name the generated file in its `file` field. its association comes from those declarations. no script or map is fetched. use at most 64 script and map inputs. up to 4 MiB of matched bytes, including embedded sources, can be retained. missing, changed or ambiguous inputs leave generated positions and a reason on the script row.

navigation replacing the document, page closure, lost identity, a 16 MiB protocol limit or a finalization timeout can leave a partial observation with no usable profile. inspect the source status and reason. [the live control](../engine/capture/tests/browser_attach.rs) uses a separate disposable headless profile. run `python3 scripts/test.py browser-attach` with `HUNIN_CHROMIUM` pointing to the headless executable.
