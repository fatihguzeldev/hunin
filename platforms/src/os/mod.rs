#[cfg(unix)]
pub use unix::spawn_worker;
#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub(crate) use unix::*;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub(crate) use linux::*;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub(crate) use macos::*;
#[cfg(target_os = "windows")]
mod windows;
#[cfg(target_os = "windows")]
pub(crate) use windows::*;
#[cfg(target_os = "windows")]
pub use windows::{isolate_stdio, spawn_worker};

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
compile_error!("hunin-platforms currently implements linux, macos, and windows");

#[cfg(not(windows))]
pub(crate) fn inspect_identity(
    pid: u32,
) -> crate::process::Result<crate::process::ProcessInstance> {
    inspect(pid)
}
