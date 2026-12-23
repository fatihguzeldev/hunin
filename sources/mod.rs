pub(crate) use browsers::page::Page;
mod admission;
pub(crate) mod capabilities;
pub(crate) use admission::Admission;
pub(crate) mod browsers;
pub(crate) mod gpu;
mod runtimes;
use anyhow::Result;
pub(crate) use runtimes::export::{conversion, convert};
pub(crate) use runtimes::javascript;
pub(crate) use runtimes::node_heap;
use serde_json::{Value, json};
use std::{path::Path, process::Command};

pub(crate) enum Output {
    Process,
    #[cfg(target_os = "linux")]
    Perf,
    Observer(&'static str),
    Stream(&'static str),
    File(&'static str, &'static str),
}
pub(crate) struct Provider {
    pub id: &'static str,
    pub output: Output,
    pub scope: &'static str,
    pub setup: &'static str,
    pub modes: &'static [&'static str],
    pub hold: bool,
}
impl Provider {
    pub fn describe(&self) -> Value {
        let (delivery, format) = match self.output {
            Output::File(_, fmt) if self.id == "macos.sample" => ("observer_close", fmt),
            Output::File(_, fmt) => ("exit", fmt),
            Output::Stream(_) => ("during_work", "jsonl"),
            Output::Observer(fmt) => ("observer_close", fmt),
            #[cfg(target_os = "linux")]
            Output::Perf => ("during_work", "perf_event_open"),
            Output::Process => ("periodic", "platform"),
        };
        let permissions = match self.id {
            "chromium.page" => {
                "explicit same-user loopback DevTools access to the selected page and loader, including permission to enable the debugger and V8 CPU profiler"
            }
            "macos.unwind" => {
                "link the selected executable with the helper. It temporarily pauses its own threads and copies limited stack memory into an inherited private channel"
            }
            "linux.unwind" => {
                "permitted same-user ptrace and process_vm_readv access. Pauses selected threads. Access checked only during recording"
            }
            "linux.perf" => "per-thread perf_event_open access checked on the target",
            "windows.etw" => "privileged kernel session; access and contention checked when arming",
            _ => "same-user target access and private output directory",
        };
        json!({"id":self.id,"version":1,"delivery":delivery,"format":format,"scope":self.scope,"setup":self.setup,"modes":self.modes,"hold_before_work":self.hold,"overhead":"unmeasured","permissions":permissions,"access":"rechecked at use"})
    }
    pub fn prepare(
        &self,
        cmd: &mut Command,
        dir: &Path,
        args: &mut Vec<String>,
        plan: &Value,
        binding: &Value,
    ) -> Result<()> {
        match self.id {
            "process" | "threads" | "hardware" | "macos.sample" | "macos.instruments"
            | "macos.unwind" | "macos.sockets" | "macos.nettop" | "macos.host" | "macos.vm"
            | "linux.disk" | "macos.disk" | "linux.host" | "linux.vm" | "linux.io"
            | "linux.perf" | "linux.unwind" | "linux.sockets" | "linux.images" | "linux.cgroup"
            | "windows.images" | "windows.sockets" | "windows.vm" | "windows.etw" => Ok(()),
            "linux.wall" => {
                cmd.env("HUNIN_LINUX_WALL", dir.join("linux-wall.jsonl"))
                    .env(
                        "HUNIN_INTERVAL_MS",
                        plan["interval_ms"].as_u64().unwrap_or(50).to_string(),
                    );
                Ok(())
            }
            "linux.calls" => {
                cmd.env("HUNIN_LINUX_CALLS", dir.join("calls.jsonl"));
                Ok(())
            }
            "sdk" => {
                cmd.env("HUNIN_SDK", dir.join("sdk.jsonl"));
                Ok(())
            }
            "metal.compute" | "cuda.events" => {
                gpu::prepare(self.id, cmd, dir, plan);
                Ok(())
            }
            "chromium.trace" | "firefox.profile" | "safari.timeline" => {
                browsers::prepare(self.id, cmd, dir, args)
            }
            _ => runtimes::prepare(self.id, cmd, dir, args, plan, binding),
        }
    }
}
pub(crate) const PREPARED: &[&str] = &["prepared"];
pub(crate) fn registered() -> impl Iterator<Item = Provider> {
    use Output::*;
    const MODES: &[&str] = &["launch", "prepared", "attach"];
    [
        Provider{
            id:"process",output:Process,modes:MODES,
            scope:"process CPU time (cumulative ns) and resident memory (bytes)",
            setup:"OS accounting from first accessible sample. Startup and short work can be missed.",hold:false
        },
        Provider{
            id:"threads",output:Process,modes:MODES,
            scope:"individual thread CPU counters (ns) in root process",
            setup:"OS snapshots. Short threads may escape detection. Mac thread handles have snapshot scope.",hold:false
        },
        #[cfg(target_os="linux")]
        Provider{
            id:"linux.calls",output:Stream("calls.jsonl"),modes:PREPARED,
            scope:"function entries and root-to-leaf stacks in instrumented translation units",
            setup:"Link calls.c, -finstrument-functions, -rdynamic and -ldl. 8192 events and 128 frames. Excludes code without hooks. Not async signal safe. Reads the loaded ELF and mapped libraries via procfs or reviewed inputs (64 MiB each budget), and build-matched .debug inputs (32 MiB).",hold:true
        },
        #[cfg(all(target_os="linux",target_env="gnu",any(target_arch="aarch64",target_arch="x86_64")))]
        Provider{
            id:"linux.wall",output:Stream("linux-wall.jsonl"),modes:PREPARED,
            scope:"initial-thread wall samples by frame pointer, mapped ELF symbols, DWARF locations and raw addresses",
            setup:"Link wall.c into the target. Reserves SIGRTMIN+7. Uses a monotonic timer, process_vm_readv and frame pointers. Can interrupt syscalls. Up to 8192 samples, 64 frames each. Missing frame pointers, blocked signals and optimized frames limit visibility. Reads the loaded ELF and mapped libraries via procfs or reviewed inputs (64 MiB each budget), and build-matched .debug inputs (32 MiB).",hold:true
        },
        #[cfg(all(target_os="linux",any(target_arch="x86_64",target_arch="aarch64")))]
        Provider{
            id:"linux.unwind",output:Process,modes:MODES,hold:false,
            scope:"wall stack snapshots of running and waiting native threads in the selected process",
            setup:"Opt in to temporary ptrace stops, register and stack reads (64 KiB per thread, 64 threads, 128 frames). Can interrupt syscalls or conflict with a debugger. Walks verified ELF unwind tables with frame pointer fallback. Raw stack memory is discarded. Reads mapped images and explicit ELF and .debug inputs. No CPU or call count attribution."
        },
        #[cfg(target_os="linux")]
        Provider{
            id:"linux.perf",output:Perf,modes:MODES,hold:false,
            scope:"user-mode software or hardware event samples, raw PCs, switches and loss by root process thread",
            setup:"Checks perf_event_open access after binding. Up to 64 tasks, 128 user frames, no kernel frames. interval_ms controls thread discovery and the default clock period. linux_sample chooses a software or hardware event. Clock periods are in ns. Hardware events can compete with hardware counts for PMU slots. Short tasks and startup can be missed. Off-CPU time alone cannot establish why a thread stopped running. Combine with linux.images to read the loaded ELF, mapped libraries via procfs or reviewed inputs, and explicit build-matched .debug files."
        },
        #[cfg(target_os="linux")]
        Provider{
            id:"linux.sockets",output:Process,modes:MODES,hold:false,
            scope:"TCP and UDP endpoints and queue gauges matched to the selected leader's descriptors",
            setup:"Reads up to 256 descriptors and 4 MiB per procfs network namespace table. Queries TCP_INFO over local netlink for matched established connections. Retains numeric local and peer addresses and ports. No payloads. Can miss short connections, descriptor reuse and sockets from other namespaces."
        },
        #[cfg(target_os="linux")]
        Provider{
            id:"linux.io",output:Process,modes:MODES,hold:false,
            scope:"task I/O totals and sampled wait state, syscall, descriptor and file paths",
            setup:"Reads procfs for up to 256 root tasks and 256 leader descriptors. Exposes paths, including files outside the working directory. No file contents or buffers. Kernel restrictions may hide syscall and wait information."
        },
        #[cfg(target_os="linux")]
        Provider{
            id:"linux.vm",output:Process,modes:MODES,hold:false,
            scope:"root process mapping sizes, RSS, PSS, private and shared residency, swap, faults and high water marks. separate system memory and stall pressure",
            setup:"Reads procfs status, smaps_rollup, maps, meminfo and pressure/memory. Up to 1024 virtual ranges and 4 MiB of maps input per tick. Retains addresses and permission flags. A page table walk can perturb work."
        },
        #[cfg(target_os="linux")]
        Provider{
            id:"linux.disk",output:Process,modes:MODES,hold:false,
            scope:"system-wide block storage, including other processes. No per-request application attribution",
            setup:"Reads /sys/block device names, numbers, generation when available, queue gauge and cumulative byte and request times. Up to 128 whole devices per snapshot. Stacked devices can overlap."
        },
        #[cfg(target_os="linux")]
        Provider{
            id:"linux.host",output:Process,modes:MODES,hold:false,
            scope:"visible host CPU counters, frequency policies, root process resource and namespace limits",
            setup:"Reads /proc/stat including up to 1024 logical processors, procfs process status and limits, and visible cpufreq policies and thermal throttle counters for up to 64 visible CPUs. Host CPU totals include unrelated work. Quotas require linux.cgroup."
        },
        #[cfg(target_os="linux")]
        Provider{
            id:"linux.cgroup",output:Process,modes:MODES,
            scope:"shared cgroup v2 cpu counters and visible group limits, including other work",
            setup:"Reads the observer's cgroup v2 mount and verifies membership of the selected process. Ancestor limits can be hidden.",hold:false
        },
        #[cfg(target_os="linux")]
        Provider{
            id:"linux.images",output:Process,modes:MODES,
            scope:"executable file mappings and main ELF64 little endian function symbols",
            setup:"Reads /proc/PID/maps and /proc/PID/exe on change. 64 MiB image and 16384 symbol limits. No execution attribution.",hold:false
        },
        #[cfg(target_os="macos")]
        Provider{
            id:"macos.unwind",output:Process,modes:PREPARED,hold:true,
            scope:"wall stack samples of selected program threads except the linked observer",
            setup:"Link the macos-unwind SDK object into every Mach-O executable slice. Requires native execution. Temporary thread suspensions, 64 threads, 64 KiB per stack, 128 frames. Private ephemeral memory. Explicitly include libraries and matching dSYM DWARF files in inputs. Samples do not count CPU or calls."
        },
        #[cfg(target_os="macos")]
        Provider{
            id:"macos.nettop",output:Process,modes:MODES,hold:false,
            scope:"root process and connection TCP and UDP traffic snapshots, including numeric addresses, ports and TCP round-trip times",
            setup:"Starts /usr/bin/nettop once per read, including a probe on late join. Can delay all sampling. 500 ms, 1 MiB and 256 connection limits per read. No DNS or payloads. Overlapping totals can predate recording. Misses short connections and endpoint reuse."
        },
        #[cfg(target_os="macos")]
        Provider{
            id:"macos.sockets",output:Process,modes:MODES,hold:false,
            scope:"root process TCP and UDP descriptors, endpoints, socket states and queue gauges",
            setup:"libproc reads numeric addresses and ports. Up to 2048 descriptors and 256 sockets per tick. Aliases may share queues. Misses activity between reads. No payload."
        },
        #[cfg(target_os="macos")]
        Provider{
            id:"macos.disk",output:Process,modes:MODES,hold:false,
            scope:"system-wide block storage, including other processes. No per-request application attribution",
            setup:"Reads IOKit Statistics on up to 128 block storage drivers, including registry IDs, byte counts, errors, retries and timing. Virtual drivers can overlap."
        },
        #[cfg(target_os="macos")]
        Provider{
            id:"macos.host",output:Process,modes:MODES,hold:false,
            scope:"system-wide CPU ticks for the whole host and each logical processor, including unrelated activity",
            setup:"Reads Mach host statistics each tick. Includes CPU counts, available frequency specifications, system thermal state and low power mode. 32-bit tick counters can wrap. No process affinity or measured clock frequency."
        },
        #[cfg(target_os="macos")]
        Provider{
            id:"macos.vm",output:Process,modes:MODES,hold:false,
            scope:"root process VM regions, virtual and resident bytes, physical footprint, lifetime peak and faults. Separate host pressure, memory and swap gauges",
            setup:"Reads libproc, Mach host statistics and sysctl. Up to 1024 mappings per tick including addresses and sharing metadata. No paths or memory contents. Large mappings can slow sampling. Fault counts may wrap. Peaks can predate the recording."
        },
        #[cfg(target_os="macos")]
        Provider{
            id:"macos.instruments",output:Observer("instruments-xml"),modes:MODES,hold:false,
            scope:"Xcode time samples, CPU counters, thread, virtual memory and I/O events, or Metal accelerator activity",
            setup:"Attaches xctrace after binding. May miss startup. 60 s cap. Keeps the trace bundle and XML. Includes system and device metadata, process arguments, paths and other users of shared resources. Requires Xcode profiling access. Can perturb CPU, scheduling and GPU execution."
        },
        #[cfg(windows)]
        Provider{
            id:"windows.vm",output:Process,modes:MODES,hold:false,
            scope:"root process working set, private and shared commit, virtual address ranges, peaks and page faults. separate system memory and commit limits",
            setup:"VirtualQueryEx requires process query access. Up to 2048 virtual ranges per tick, including addresses and protection flags. Does not read memory contents. Peak counters can predate recording."
        },
        #[cfg(windows)]
        Provider{
            id:"windows.sockets",output:Process,modes:MODES,hold:false,
            scope:"IPv4 and IPv6 TCP endpoint states and local UDP bindings reported for the selected PID",
            setup:"IP Helper reads system endpoint tables, up to 16 MiB each. Retains up to 256 matching numeric addresses and ports per protocol and family per tick. No payload, queue lengths or traffic totals. Short connections can be missed."
        },
        #[cfg(windows)]
        Provider{
            id:"windows.images",output:Process,modes:MODES,hold:false,
            scope:"loaded PE mappings, architecture and CodeView build identities",
            setup:"Toolhelp snapshots and read-only PE debug records in the root process. Mappings alone cannot establish execution."
        },
        #[cfg(windows)]
        Provider{
            id:"windows.etw",output:Observer("windows-etl"),modes:MODES,hold:false,
            scope:"system-wide ETW process, thread, image, scheduler, sampled CPU and stack events",
            setup:"Requires explicit etw_scope=system for all processes, paths and command lines. etw_io=true also collects disk, file and network activity including paths and endpoints for all processes. etw_pmcs configures selected logical processor counters at context switches. Privileged kernel session, 32 MiB ETL. Reads root PE debug records and explicitly bound .pdb inputs up to 32 MiB total for build-matched symbols. May contend with other profilers. Stops on detach."
        },
        Provider{
            id:"hardware",output:Process,modes:MODES,
            scope:"process hardware counters on macOS and Windows, leader thread on Linux",
            setup:"macOS rusage cycles and instructions plus performance-core fields where exposed. Windows QueryProcessCycleTime, system power-state MHz, AC and power-saver flags. Linux perf_event_open user-mode cycles, instructions, cache and branch counts by default. Use linux_events to select hardware or software events, CPU PMUs, groups and privilege filters from host.profile_sources. Software clocks include kernel time. Scheduler counters require explicit kernel access. Each group needs simultaneous slots. Access and scheduling checked after target binding. No automatic replay or scaling.",hold:false
        },
        Provider{
            id:"sdk",output:Stream("sdk.jsonl"),modes:PREPARED,
            scope:"application events, values, checks, boundaries, counters and custom records",
            setup:"Instrument program with SDK. HUNIN_SDK points to a private JSONL file.",hold:false
        }
    ].into_iter().chain(runtimes::providers()).chain(browsers::providers()).chain(gpu::providers()).chain(crate::platforms::observer::native())
}
pub(crate) fn provider(id: &str) -> Option<Provider> {
    registered().find(|p| p.id == id)
}
pub(crate) fn inventory() -> Value {
    json!({"sources":registered().map(|p|p.candidate()).collect::<Vec<_>>(),"gpu":gpu::inventory(),
        "unimplemented":["full provider enumeration","wakeup attribution outside selected native traces","unwinding unverified images or arbitrary JIT code","full device counters","task attribution across all managed runtimes","general browser context attachment","symbolization of every dynamically loaded image"],
        "platform_checks":"actual per-target access is checked at binding"})
}
