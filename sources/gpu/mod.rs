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
            setup: "link HuninMetal.swift. each operation uses one synchronous command buffer, two paired CPU and GPU timestamp reads and two counter samples per stage. select metal_set by native name. no replay.",
            modes: PREPARED,
            hold: true,
        },
        Provider {
            id: "cuda.events",
            output: Stream("cuda.jsonl"),
            scope: "CUDA stream interval and kernel launch constraints",
            setup: "Instrument the target as in the CUDA probe. CUDA runtime events add synchronization. Theoretical block limit only. No replay.",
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
            json!({"probe.cu":include_str!("cuda/probe.cu")}),
            json!(["nvcc", "probe.cu", "-o", "probe"]),
        ),
        _ => return None,
    };
    Some(json!({"language":language,"version":1,"build":build,
        "plan":{"mode":"prepared","argv":["./probe"],"sources":["process",source],"inputs":files.as_object()?.keys().collect::<Vec<_>>(),"checks":{"stdout":if cfg!(windows){"1777\r\n"}else{"1777\n"},"exit_code":0}},
        "files":files,"instructions":"Build the files in a clean directory with the vendor toolchain. Run the plan there. Inspect the command or stream values and verify output 1777. Samples serialize work and do not measure achieved occupancy."}))
}
pub(super) fn inventory() -> Value {
    let nvidia = std::fs::read_dir("/proc/driver/nvidia/gpus")
        .ok()
        .map(|ids| {
            ids.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        });
    json!({"metal":{"host_candidate":unavailable("metal.compute").is_none(),"source":"metal.compute","device_access":"tested only at explicit preparation","counters":"stage sets are listed on each successful command"},
        "cuda":{"linux_pci_devices":nvidia,"source":"cuda.events","device_access":"unknown"},"replay":false,"unimplemented":["achieved occupancy","range replay","managed GPU traces","cross-queue wait attribution"]})
}
