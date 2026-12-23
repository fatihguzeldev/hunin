use serde_json::{Value, json};
pub(super) fn inventory() -> Value {
    let nvidia = std::fs::read_dir("/proc/driver/nvidia/gpus")
        .ok()
        .map(|ids| {
            ids.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        });
    json!({"metal":{"host_candidate":cfg!(all(target_os="macos",target_arch="aarch64")),"profiling":"unimplemented","device_access":"unknown"},
        "cuda":{"linux_pci_devices":nvidia,"profiling":"unimplemented","device_access":"unknown"},"replay":false})
}
