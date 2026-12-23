mod delivery;
pub(crate) use delivery::Delivery;
mod plan;
use super::{Output::Stream, PREPARED, Provider};
pub(crate) use plan::plan;
use serde_json::{Value, json};
use std::{path::Path, process::Command};

pub(super) fn providers() -> [Provider; 2] {
    [
        Provider {
            id: "metal.compute",
            output: Stream("metal.jsonl"),
            scope: "Metal command buffer and compute, render or blit encoder",
            setup: "link HuninMetal.swift. each operation uses one synchronous command buffer, two paired CPU and GPU timestamp reads and two counter samples per stage. select metal_set or authorize bounded replay with gpu.passes.",
            modes: PREPARED,
            hold: true,
        },
        Provider {
            id: "cuda.events",
            output: Stream("cuda.jsonl"),
            scope: "CUDA context, stream, graph, API, kernel, memory, sync and CUPTI user range",
            setup: "build the CUDA 12.9 probe with CUPTI. requires its own subscriber slot. activity callbacks and latency configuration can persist in this dedicated process until exit. request native metrics as gpu.passes. each group needs a single-pass CUPTI schedule and counter access before work. range synchronization and tracing can change timing.",
            modes: PREPARED,
            hold: true,
        },
    ]
}
pub(crate) fn unavailable(id: &str) -> Option<&'static str> {
    match id {
        "metal.compute" if !cfg!(all(target_os = "macos", target_arch = "aarch64")) => {
            Some("requires Apple Silicon and Metal")
        }
        "cuda.events" if cfg!(target_os = "macos") => Some("CUDA runtime unavailable on macOS"),
        _ => None,
    }
}
pub(super) fn prepare(id: &str, cmd: &mut Command, dir: &Path, plan: &Value) {
    if let Some(Stream(name)) = super::provider(id).map(|p| p.output) {
        cmd.env("HUNIN_STREAM", dir.join(name));
    }
    if let Some(groups) = plan["gpu"]["passes"].as_array() {
        let passes = groups
            .iter()
            .map(|group| {
                group
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|name| name.as_str().unwrap())
                    .collect::<Vec<_>>()
                    .join(",")
            })
            .collect::<Vec<_>>();
        cmd.env(
            "HUNIN_GPU_PASSES",
            if id == "metal.compute" {
                json!(passes).to_string()
            } else {
                passes.join(";")
            },
        );
    }
    if let Some(set) = plan["metal_set"].as_str() {
        cmd.env("HUNIN_METAL_SET", set);
    }
}
pub(crate) fn example(language: &str) -> Option<Value> {
    let (source, files, build) = match language {
        "metal" => (
            "metal.compute",
            json!({"main.swift":include_str!("metal/main.swift"),"HuninMetal.swift":include_str!("metal/HuninMetal.swift")}),
            json!(["swiftc", "main.swift", "HuninMetal.swift", "-o", "probe"]),
        ),
        "cuda" => (
            "cuda.events",
            json!({"probe.cu":include_str!("cuda/probe.cu"),"catalog.cpp":include_str!("cuda/catalog.cpp"),
                "trace.hpp":include_str!("cuda/trace.hpp"),"metrics.hpp":include_str!("cuda/metrics.hpp")}),
            json!([
                "nvcc",
                "-std=c++17",
                "-arch=native",
                "probe.cu",
                "-lcuda",
                "-lcupti",
                "-o",
                "probe"
            ]),
        ),
        _ => return None,
    };
    let mut bundle = json!({"language":language,"version":3,"build":build,
        "plan":{"mode":"prepared","argv":["./probe"],"sources":["process",source],"inputs":files.as_object()?.keys().collect::<Vec<_>>(),"checks":{"stdout":if cfg!(windows){"1777\r\n"}else{"1777\n"},"exit_code":0}},
        "files":files,"instructions":"build in a clean directory using the vendor toolchain, then run the plan there. check the output and each gpu_pass_end. counter access and scheduling are checked during preparation."});
    if language == "cuda" {
        bundle["catalog_build"] = json!([
            "nvcc",
            "-std=c++17",
            "catalog.cpp",
            "-lcupti",
            "-o",
            "catalog"
        ]);
        bundle["catalog_usage"] = json!(
            "CUDA 12.9 with CUPTI include and library paths. catalog lists chips. catalog CHIP lists base names and suffixes. catalog --describe CHIP a,b lists definitions and units. catalog CHIP a,b c reports pass counts for two groups. chip-only calculations do not establish device access."
        );
        bundle["plan"]["preparation_ms"] = json!(30000);
        bundle["example_counters"] = json!({"passes":[["sm__warps_active.avg.pct_of_peak_sustained_active","dram__bytes.sum"]]});
    }
    Some(bundle)
}
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn metal_devices() -> Option<Vec<Value>> {
    unsafe extern "C" {
        fn hunin_metal_devices(out: *mut u8, capacity: usize) -> usize;
    }
    let mut buffer = vec![0; 256 * 1024];
    // The shim copies the serialized array only if it fits this buffer.
    let n = unsafe { hunin_metal_devices(buffer.as_mut_ptr(), buffer.len()) };
    let mut devices: Vec<Value> = serde_json::from_slice(buffer.get(..n)?).ok()?;
    devices.sort_by_key(|device| device["registry_id"].as_u64());
    Some(devices)
}

#[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
fn metal_devices() -> Option<Vec<Value>> {
    None
}

pub(super) fn inventory() -> Value {
    let nvidia = std::fs::read_dir("/proc/driver/nvidia/gpus")
        .ok()
        .map(|ids| {
            ids.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        });
    json!({"metal":{"host_candidate":unavailable("metal.compute").is_none(),"source":"metal.compute",
            "devices":metal_devices(),"provider":"MTLCopyAllDevices","apple_family_id_range_checked":[1,11],
            "device_access":"observer visibility only. target device selection and counter access are checked during explicit preparation.",
            "counters":"one native set per pass at stage boundaries. null devices means inventory unavailable."},
        "cuda":{"linux_pci_devices":nvidia,"source":"cuda.events","device_access":"unknown until preparation",
            "profiler":"CUPTI 12.9 activity and user range APIs","inventory":"sdk cuda includes a host-only chip metric catalog and pass planner",
            "activities":["visible device","context","driver","runtime","external correlation","concurrent kernel","copy","memory","CUDA event","synchronization","managed copy if available"],
            "counter_scope":"one explicit user range per pass, no implicit retries","verification":"live device and privilege checks required"},
        "replay":{"default":false,"plan":"gpu.passes, gpu.max_passes and gpu.allow_replay", "limit":32},
        "limitations":["no attach","no automatic replay","no per-draw tile attribution","no inferred dependency cost"]})
}
