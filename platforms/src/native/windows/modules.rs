use super::win_error;
use crate::native::{Image, symbols};
use crate::process::{Error, ErrorKind, ProcessInstance, Result};
use std::{mem, path::PathBuf};
use windows_sys::Win32::{Foundation::*, System::Diagnostics::ToolHelp::*};

#[derive(Default)]
pub(super) struct Modules {
    pub(super) images: Vec<Image>,
    pub(super) after: u64,
    pub(super) pending: Option<(String, Image)>,
    pub(super) suspended: bool,
}

fn pe_image(path: PathBuf, load_address: u64, end_address: Option<u64>) -> Image {
    let identity = symbols::pe_pdb_identity(&path)
        .map(|v| v.0)
        .unwrap_or_default();
    Image {
        path,
        architecture: "x86_64".into(),
        identity_kind: "pe_codeview_guid_age".into(),
        identity,
        load_address,
        file_offset: 0,
        mapped_virtual_address: None,
        end_address,
    }
}

// A suspended process does not yet have an initialized loader list. Capture
// the executable identity from the verified process, never from a trace path.
pub(super) fn pending_main(target: &ProcessInstance, suspended: bool) -> Result<Modules> {
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_NATIVE, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    };
    let path = target
        .executable
        .clone()
        .ok_or_else(|| Error::invalid("missing main image path"))?;
    let mut buffer = vec![0u16; 32768];
    let mut length = buffer.len() as u32;
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, target.pid) };
    if handle.is_null() {
        return Err(std::io::Error::last_os_error().into());
    }
    let ok = unsafe {
        QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_NATIVE,
            buffer.as_mut_ptr(),
            &mut length,
        )
    };
    let error = std::io::Error::last_os_error();
    unsafe {
        CloseHandle(handle);
    }
    if ok == 0 {
        return Err(error.into());
    }
    let name = String::from_utf16(&buffer[..length as usize])
        .map_err(|_| Error::invalid("invalid native image name"))?;
    Ok(Modules {
        pending: Some((name, pe_image(path, 0, None))),
        suspended,
        ..Modules::default()
    })
}

pub(super) fn snapshot(target: &ProcessInstance) -> Result<Modules> {
    let pid = target.pid;
    let snapshot =
        unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPMODULE | TH32CS_SNAPMODULE32, pid) };
    if snapshot == INVALID_HANDLE_VALUE {
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() == Some(ERROR_PARTIAL_COPY as i32) {
            return pending_main(target, false);
        }
        return Err(error.into());
    }
    let result = (|| {
        let mut entry: MODULEENTRY32W = unsafe { mem::zeroed() };
        entry.dwSize = mem::size_of_val(&entry) as u32;
        let mut yes = unsafe { Module32FirstW(snapshot, &mut entry) };
        let mut images = Vec::new();
        while yes != 0 {
            let path = PathBuf::from(String::from_utf16_lossy(
                &entry.szExePath[..entry
                    .szExePath
                    .iter()
                    .position(|&n| n == 0)
                    .unwrap_or(entry.szExePath.len())],
            ));
            let base = entry.modBaseAddr as u64;
            images.push(pe_image(
                path,
                base,
                base.checked_add(entry.modBaseSize as u64)
                    .and_then(|v| v.checked_sub(1)),
            ));
            if images.len() > 100000 {
                return Err(Error::new(
                    ErrorKind::LimitExceeded,
                    "too many loaded modules",
                ));
            }
            yes = unsafe { Module32NextW(snapshot, &mut entry) };
        }
        let code = unsafe { GetLastError() };
        if code != ERROR_NO_MORE_FILES {
            return Err(win_error(code, "module discovery"));
        }
        if images.is_empty() {
            return pending_main(target, false);
        }
        Ok(Modules {
            images,
            ..Modules::default()
        })
    })();
    unsafe {
        CloseHandle(snapshot);
    }
    result
}
