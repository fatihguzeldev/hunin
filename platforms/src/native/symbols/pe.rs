use crate::process::{Error, ErrorKind, Result};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
};

pub fn pe_pdb_identity(path: &Path) -> Result<(String, u16)> {
    let mut file = File::open(path)?;
    let mut dos = [0u8; 64];
    file.read_exact(&mut dos)?;
    if &dos[..2] != b"MZ" {
        return Err(Error::new(ErrorKind::UnsupportedFormat, "not a pe image"));
    }
    let offset = u32::from_le_bytes(dos[60..64].try_into().unwrap()) as u64;
    file.seek(SeekFrom::Start(offset))?;
    let mut coff = [0u8; 24];
    file.read_exact(&mut coff)?;
    if &coff[..4] != b"PE\0\0" {
        return Err(Error::invalid("invalid pe header"));
    }
    let machine = u16::from_le_bytes(coff[4..6].try_into().unwrap());
    let sections = u16::from_le_bytes(coff[6..8].try_into().unwrap()) as usize;
    let optional_size = u16::from_le_bytes(coff[20..22].try_into().unwrap()) as usize;
    if sections > 4096 || optional_size > 4096 {
        return Err(Error::new(
            ErrorKind::LimitExceeded,
            "pe headers exceed bounds",
        ));
    }
    let mut optional = vec![0; optional_size];
    file.read_exact(&mut optional)?;
    let magic = optional
        .get(..2)
        .ok_or_else(|| Error::invalid("short pe optional header"))?;
    let directory = match u16::from_le_bytes(magic.try_into().unwrap()) {
        0x20b => 112,
        0x10b => 96,
        _ => {
            return Err(Error::new(
                ErrorKind::UnsupportedFormat,
                "unsupported pe optional format",
            ));
        }
    };
    let debug = optional
        .get(directory + 6 * 8..directory + 7 * 8)
        .ok_or_else(|| Error::invalid("pe has no debug directory"))?;
    let debug_rva = u32::from_le_bytes(debug[..4].try_into().unwrap());
    let debug_size = u32::from_le_bytes(debug[4..8].try_into().unwrap()) as usize;
    if debug_size == 0 || debug_size > 1024 * 1024 || !debug_size.is_multiple_of(28) {
        return Err(Error::new(
            ErrorKind::SymbolMismatch,
            "pe has no supported codeview directory",
        ));
    }
    let mut raw_offset = None;
    for _ in 0..sections {
        let mut section = [0u8; 40];
        file.read_exact(&mut section)?;
        let va = u32::from_le_bytes(section[12..16].try_into().unwrap());
        let size = u32::from_le_bytes(section[16..20].try_into().unwrap());
        let raw = u32::from_le_bytes(section[20..24].try_into().unwrap());
        if debug_rva >= va && debug_rva - va < size {
            raw_offset = Some(u64::from(raw) + u64::from(debug_rva - va));
        }
    }
    let raw =
        raw_offset.ok_or_else(|| Error::invalid("pe debug directory has no backing section"))?;
    file.seek(SeekFrom::Start(raw))?;
    let mut entries = vec![0; debug_size];
    file.read_exact(&mut entries)?;
    for entry in entries.chunks_exact(28) {
        if u32::from_le_bytes(entry[12..16].try_into().unwrap()) != 2 {
            continue;
        }
        let size = u32::from_le_bytes(entry[16..20].try_into().unwrap()) as usize;
        let offset = u32::from_le_bytes(entry[24..28].try_into().unwrap()) as u64;
        if !(24..=1024 * 1024).contains(&size) {
            return Err(Error::invalid("unsupported pe codeview size"));
        }
        file.seek(SeekFrom::Start(offset))?;
        let mut cv = [0; 24];
        file.read_exact(&mut cv)?;
        if &cv[..4] != b"RSDS" {
            return Err(Error::new(
                ErrorKind::UnsupportedFormat,
                "only RSDS pdb identities are implemented",
            ));
        }
        let a = u32::from_le_bytes(cv[4..8].try_into().unwrap());
        let b = u16::from_le_bytes(cv[8..10].try_into().unwrap());
        let c = u16::from_le_bytes(cv[10..12].try_into().unwrap());
        let age = u32::from_le_bytes(cv[20..24].try_into().unwrap());
        return Ok((
            format!(
                "{a:08X}-{b:04X}-{c:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}:{age}",
                cv[12], cv[13], cv[14], cv[15], cv[16], cv[17], cv[18], cv[19]
            ),
            machine,
        ));
    }
    Err(Error::new(
        ErrorKind::SymbolMismatch,
        "pe has no RSDS pdb identity",
    ))
}
