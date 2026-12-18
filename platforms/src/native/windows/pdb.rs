use super::{guid, wide};
use crate::native::{Frame, Image, Profile, SourceLocation, symbols};
use crate::process::{Error, ErrorKind, Result};
use std::{
    collections::BTreeMap,
    mem,
    path::{Path, PathBuf},
    ptr,
    sync::{Mutex, OnceLock},
};
use windows_sys::Win32::{Foundation::HANDLE, System::Diagnostics::Debug::*};

pub fn resolve_pdb(image: &Image, pdb: &Path, frames: &mut [Frame]) -> Result<()> {
    let selected_pdb = std::fs::canonicalize(pdb).map_err(|error| {
        Error::new(
            ErrorKind::SymbolMismatch,
            format!("selected pdb is unavailable: {error}"),
        )
    })?;
    if !selected_pdb.is_file() {
        return Err(Error::new(
            ErrorKind::SymbolMismatch,
            "selected pdb is not a file",
        ));
    }
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    let _guard = LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .map_err(|_| Error::new(ErrorKind::CollectorFailure, "dbghelp lock poisoned"))?;
    let (identity, _) = symbols::pe_pdb_identity(&image.path)?;
    if identity != image.identity {
        return Err(Error::new(
            ErrorKind::SymbolMismatch,
            "pe codeview identity differs from recording",
        ));
    }
    let marker = Box::new(0u64);
    let process = (&*marker as *const u64) as HANDLE;
    let parent = pdb
        .parent()
        .ok_or_else(|| Error::invalid("pdb has no parent directory"))?;
    let search = wide(parent.as_os_str());
    let prior = unsafe { SymGetOptions() };
    unsafe {
        SymSetOptions(
            (prior & !SYMOPT_DEFERRED_LOADS)
                | SYMOPT_EXACT_SYMBOLS
                | SYMOPT_LOAD_LINES
                | SYMOPT_FAIL_CRITICAL_ERRORS
                | SYMOPT_NO_PROMPTS,
        );
    }
    if unsafe { SymInitializeW(process, search.as_ptr(), 0) } == 0 {
        let error = std::io::Error::last_os_error();
        unsafe {
            SymSetOptions(prior);
        }
        return Err(error.into());
    }
    struct Session(HANDLE, u32);
    impl Drop for Session {
        fn drop(&mut self) {
            unsafe {
                SymCleanup(self.0);
                SymSetOptions(self.1);
            }
        }
    }
    let _session = Session(process, prior);
    let path = wide(image.path.as_os_str());
    let base = unsafe {
        SymLoadModuleExW(
            process,
            ptr::null_mut(),
            path.as_ptr(),
            ptr::null(),
            image.load_address,
            0,
            ptr::null(),
            0,
        )
    };
    if base == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let mut module: IMAGEHLP_MODULEW64 = unsafe { mem::zeroed() };
    module.SizeOfStruct = mem::size_of_val(&module) as u32;
    if unsafe { SymGetModuleInfoW64(process, base, &mut module) } == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let loaded = PathBuf::from(String::from_utf16_lossy(
        &module.LoadedPdbName[..module
            .LoadedPdbName
            .iter()
            .position(|&n| n == 0)
            .unwrap_or(module.LoadedPdbName.len())],
    ));
    let identity = format!("{}:{}", guid(module.PdbSig70), module.PdbAge);
    let loaded_pdb = std::fs::canonicalize(loaded).map_err(|error| {
        Error::new(
            ErrorKind::SymbolMismatch,
            format!("loaded pdb is unavailable: {error}"),
        )
    })?;
    if module.PdbUnmatched != 0
        || module.DbgUnmatched != 0
        || identity != image.identity
        || loaded_pdb != selected_pdb
    {
        return Err(Error::new(
            ErrorKind::SymbolMismatch,
            "loaded pdb path/guid/age does not match explicitly selected debug artifact",
        ));
    }
    for frame in frames {
        if frame.address < image.load_address
            || image.end_address.is_none_or(|end| frame.address > end)
        {
            continue;
        }
        let mut storage = vec![0u64; (mem::size_of::<SYMBOL_INFOW>() + 4096).div_ceil(8)];
        let symbol = storage.as_mut_ptr().cast::<SYMBOL_INFOW>();
        unsafe {
            (*symbol).SizeOfStruct = mem::size_of::<SYMBOL_INFOW>() as u32;
            (*symbol).MaxNameLen = 2000;
        }
        let mut displacement = 0;
        if unsafe { SymFromAddrW(process, frame.address, &mut displacement, symbol) } != 0 {
            let count = unsafe { (*symbol).NameLen } as usize;
            if count > 2000 {
                return Err(Error::invalid("dbghelp name exceeds capacity"));
            }
            let name = unsafe { std::slice::from_raw_parts((*symbol).Name.as_ptr(), count) };
            frame.reported_function = Some(String::from_utf16_lossy(name));
            frame.function = frame.reported_function.clone();
        }
        let mut line: IMAGEHLP_LINEW64 = unsafe { mem::zeroed() };
        line.SizeOfStruct = mem::size_of_val(&line) as u32;
        let mut displacement = 0;
        if unsafe { SymGetLineFromAddrW64(process, frame.address, &mut displacement, &mut line) }
            != 0
            && line.LineNumber > 0
            && !line.FileName.is_null()
        {
            let mut len = 0;
            while len < 32768 && unsafe { *line.FileName.add(len) } != 0 {
                len += 1;
            }
            if len == 32768 {
                return Err(Error::invalid("dbghelp source filename exceeds bound"));
            }
            frame.source = Some(SourceLocation {
                file: String::from_utf16_lossy(unsafe {
                    std::slice::from_raw_parts(line.FileName, len)
                }),
                line: line.LineNumber,
                column: None,
            });
        }
        frame.resolution = if frame.source.is_some() {
            "matched_pe_pdb_guid_age"
        } else {
            "matched_build_no_source"
        }
        .into();
    }
    Ok(())
}

pub fn resolve_pdb_profile(profile: &mut Profile, binary: &Path, pdb: &Path) -> Result<()> {
    use crate::native::symbols::budget::{SymbolBudget, encoded_size};
    let mut budget = SymbolBudget::new(profile)?;
    let (identity, _) = symbols::pe_pdb_identity(binary)?;
    let indices: Vec<_> = profile
        .images
        .iter()
        .enumerate()
        .filter(|(_, image)| image.identity == identity)
        .map(|(i, _)| i)
        .collect();
    if indices.is_empty() {
        return Err(Error::new(
            ErrorKind::SymbolMismatch,
            "expected PE/PDB identity is absent from recorded modules",
        ));
    }
    let mut updates = BTreeMap::new();
    for image in indices {
        let mut unique = BTreeMap::new();
        for sample in &profile.samples {
            for frame in &sample.frames {
                if frame.image == Some(image) {
                    let fields = (
                        &frame.function,
                        &frame.reported_function,
                        &frame.source,
                        &frame.resolution,
                    );
                    let bytes = encoded_size(&fields)?;
                    let entry = unique
                        .entry(frame.address)
                        .or_insert_with(|| (frame.clone(), 0usize, 0usize));
                    entry.1 += 1;
                    entry.2 = entry
                        .2
                        .checked_add(bytes)
                        .ok_or_else(|| Error::invalid("symbol size overflow"))?;
                }
            }
        }
        let unique: Vec<_> = unique.into_iter().collect();
        for chunk in unique.chunks(1024) {
            let mut frames: Vec<_> = chunk
                .iter()
                .map(|(_, (frame, _, _))| frame.clone())
                .collect();
            resolve_pdb(&profile.images[image], pdb, &mut frames)?;
            for ((address, (_, repetitions, old_bytes)), frame) in chunk.iter().zip(frames) {
                let fields = (
                    &frame.function,
                    &frame.reported_function,
                    &frame.source,
                    &frame.resolution,
                );
                budget.replace_repeated(*old_bytes, &fields, *repetitions)?;
                updates.insert((image, *address), frame);
            }
        }
    }
    if updates.is_empty() {
        return Err(Error::new(
            ErrorKind::CollectorFailure,
            "no samples have an unambiguous mapping for this executable",
        ));
    }
    let mut metadata = profile.metadata.clone();
    if !metadata.is_object() {
        return Err(Error::invalid("expected capture metadata object"));
    }
    metadata["symbolizer"] = serde_json::json!({
        "method": "DbgHelp",
        "inline_call_chains": false
    });
    budget.replace(&profile.metadata, &metadata)?;
    for sample in &mut profile.samples {
        for frame in &mut sample.frames {
            if let Some(symbol) = frame
                .image
                .and_then(|image| updates.get(&(image, frame.address)))
            {
                frame.function = symbol.function.clone();
                frame.reported_function = symbol.reported_function.clone();
                frame.source = symbol.source.clone();
                frame.resolution = symbol.resolution.clone();
            }
        }
    }
    profile.metadata = metadata;
    Ok(())
}
