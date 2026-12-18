mod etl;
mod modules;
mod pdb;
mod session;
mod tdh;

pub use etl::import_etl;
pub use pdb::{resolve_pdb, resolve_pdb_profile};
pub use session::EtwRecording;

use crate::process::{Error, ErrorKind};
use windows_sys::{
    Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_PRIVILEGE_NOT_HELD},
    core::GUID,
};

// Microsoft-Windows-Kernel-Process, ImageLoad (5) and ImageUnload (6).
const KERNEL_PROCESS: GUID = GUID::from_u128(0x22fb2cd6_0e7b_422b_a0c7_2fad1fd0e716);
const PERF_INFO: GUID = GUID::from_u128(0xce1dbfb4_137e_4da6_87b0_3f59aa102cbc);

fn wide(value: &std::ffi::OsStr) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    value.encode_wide().chain(Some(0)).collect()
}
fn win_error(code: u32, action: &str) -> Error {
    Error::new(
        if code == ERROR_ACCESS_DENIED || code == ERROR_PRIVILEGE_NOT_HELD {
            ErrorKind::AccessDenied
        } else {
            ErrorKind::CollectorFailure
        },
        format!(
            "{action}: {}",
            std::io::Error::from_raw_os_error(code as i32)
        ),
    )
}
fn guid(guid: GUID) -> String {
    format!(
        "{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}",
        guid.data1,
        guid.data2,
        guid.data3,
        guid.data4[0],
        guid.data4[1],
        guid.data4[2],
        guid.data4[3],
        guid.data4[4],
        guid.data4[5],
        guid.data4[6],
        guid.data4[7]
    )
}

fn qpc_frequency() -> crate::process::Result<u64> {
    use windows_sys::Win32::System::Performance::QueryPerformanceFrequency;
    let mut frequency = 0i64;
    if unsafe { QueryPerformanceFrequency(&mut frequency) } == 0 || frequency <= 0 {
        return Err(Error::new(
            ErrorKind::CollectorFailure,
            "qpc frequency unavailable",
        ));
    }
    Ok(frequency as u64)
}
