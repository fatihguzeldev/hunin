mod limits;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod mach_launch;
#[cfg(target_os = "macos")]
mod mach_symbols;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(unix)]
#[cfg_attr(
    target_os = "macos",
    expect(
        dead_code,
        reason = "the coverage limit test cancels before output verification"
    )
)]
#[path = "../support/mod.rs"]
mod support;
#[cfg(windows)]
mod windows;
