mod limits;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "linux")]
#[path = "../../../tests/support/native/output.rs"]
mod output;
#[cfg(unix)]
#[path = "../../../tests/support/native/mod.rs"]
mod support;
#[cfg(windows)]
mod windows;
