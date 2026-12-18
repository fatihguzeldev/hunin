mod limits;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod mach_launch;
#[cfg(target_os = "macos")]
mod mach_symbols;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "linux")]
#[path = "../support/output.rs"]
mod output;
#[cfg(unix)]
#[path = "../support/mod.rs"]
mod support;
#[cfg(windows)]
mod windows;
