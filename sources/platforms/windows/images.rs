use super::{Handle, Instance, ensure_live, times};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{collections::BTreeMap, io, mem};
use windows_sys::Win32::{
    Foundation::{ERROR_NO_MORE_FILES, GetLastError, INVALID_HANDLE_VALUE},
    System::{
        Diagnostics::{Debug::ReadProcessMemory, ToolHelp::*},
        Threading::{
            OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_VM_READ,
        },
    },
};

#[derive(Default)]
pub(crate) struct Images {
    previous: BTreeMap<usize, Value>,
}

impl Images {
    pub fn read(&mut self, root: &Instance) -> Result<Vec<Value>> {
        let current = snapshot(root)?;
        let mut rows = Vec::new();
        for (&base, image) in &self.previous {
            if current.get(&base) != Some(image) {
                rows.push(
                    json!({"kind":"event","name":"module_absent","mapping":base,"image":image,
                    "scope":"process","boundary":"first snapshot without prior mapping"}),
                );
            }
        }
        for (&base, image) in &current {
            if self.previous.get(&base) != Some(image) {
                rows.push(json!({"kind":"event","name":"module_present","mapping":base,"image":image,
                    "scope":"process","boundary":"first observed, reloads between snapshots are unknown"}));
            }
        }
        self.previous = current;
        Ok(rows)
    }
}

pub(super) fn snapshot(root: &Instance) -> Result<BTreeMap<usize, Value>> {
    modules(root, true)
}

pub(crate) fn listing(root: &Instance) -> Result<Value> {
    let items = modules(root, false)?;
    Ok(
        json!({"provider":"Toolhelp module snapshot","entries":items.into_values().collect::<Vec<_>>(),
        "scope":"visible module paths and ranges only. PE memory was not inspected"}),
    )
}

fn modules(root: &Instance, inspect_pe: bool) -> Result<BTreeMap<usize, Value>> {
    let access = if inspect_pe { PROCESS_VM_READ } else { 0 };
    let handle = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE | access,
            0,
            root.pid,
        )
    };
    if handle.is_null() {
        return Err(io::Error::last_os_error().into());
    }
    let process = Handle(handle);
    let (born, _, _) = times(process.0)?;
    ensure!(
        root.lifetime == format!("filetime:{born}"),
        "module owner changed"
    );
    ensure_live(process.0)?;
    let raw =
        unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPMODULE | TH32CS_SNAPMODULE32, root.pid) };
    if raw == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error().into());
    }
    let modules = Handle(raw);
    let mut entry = MODULEENTRY32W::default();
    entry.dwSize = mem::size_of_val(&entry) as u32;
    let mut available = unsafe { Module32FirstW(modules.0, &mut entry) };
    let mut images = BTreeMap::new();
    while available != 0 {
        ensure!(images.len() < 2048, "module snapshot exceeds limit");
        ensure!(entry.th32ProcessID == root.pid, "inconsistent module owner");
        let base = entry.modBaseAddr as usize;
        let size = entry.modBaseSize;
        ensure!(
            base != 0 && size != 0 && base.checked_add(size as usize).is_some(),
            "invalid module range"
        );
        let len = entry
            .szExePath
            .iter()
            .position(|&w| w == 0)
            .unwrap_or(entry.szExePath.len());
        let path = String::from_utf16_lossy(&entry.szExePath[..len]);
        let mut item = json!({"base":base,"size":size,"path":path});
        if inspect_pe {
            item["pe"] = hunin_native_formats::windows::loaded_pe(size, |offset, bytes| {
                let address = base
                    .checked_add(offset as usize)
                    .context("module offset overflow")?;
                let mut n = 0;
                if unsafe {
                    ReadProcessMemory(
                        process.0,
                        address as *const _,
                        bytes.as_mut_ptr().cast(),
                        bytes.len(),
                        &mut n,
                    )
                } == 0
                {
                    return Err(io::Error::last_os_error().into());
                }
                ensure!(n == bytes.len(), "short PE memory read");
                Ok(())
            })
            .unwrap_or_else(|e| json!({"unavailable":e.to_string()}));
        }
        ensure!(images.insert(base, item).is_none(), "duplicate module base");
        available = unsafe { Module32NextW(modules.0, &mut entry) };
    }
    let error = unsafe { GetLastError() };
    if error != ERROR_NO_MORE_FILES {
        return Err(io::Error::from_raw_os_error(error as i32).into());
    }
    ensure_live(process.0)?;
    ensure!(!images.is_empty(), "empty module snapshot");
    Ok(images)
}
