//! The index owns all bytes used by addr2line. A running build can replace
//! either artifact without invalidating pointers into a previous lookup.
use super::{Image, SourceLocation, uuid_regex};
use crate::{
    native::InlineSite,
    process::{Error, ErrorKind, Result},
};
use addr2line::Context;
use gimli::{Dwarf, EndianArcSlice, LittleEndian};
use object::{Architecture, Object, ObjectSection, ObjectSegment, ObjectSymbol};
use std::{io::Read, ops::Range, path::Path, sync::Arc};

const MAX_INPUT: u64 = 64 * 1024 * 1024;

pub(super) struct Index {
    base: u64,
    text: Range<u64>,
    symbols: Vec<(u64, String)>,
    dwarf: Option<Context<EndianArcSlice<LittleEndian>>>,
}

fn unsupported(e: impl std::fmt::Display) -> Error {
    Error::new(ErrorKind::UnsupportedFormat, e.to_string())
}

fn load(path: &Path) -> Result<Vec<u8>> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)?;
    let info = file.metadata()?;
    if !info.is_file() {
        return Err(Error::invalid("expected a regular Mach-O file"));
    }
    if info.len() > MAX_INPUT {
        return Err(unsupported("Mach-O exceeds in-process lookup limit"));
    }
    let mut bytes = Vec::with_capacity(info.len() as usize);
    file.take(MAX_INPUT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 != info.len() {
        return Err(Error::new(
            ErrorKind::SymbolMismatch,
            "Mach-O size changed during lookup",
        ));
    }
    Ok(bytes)
}

fn verified<'a>(bytes: &'a [u8], image: &Image) -> Result<object::File<'a>> {
    let file = object::File::parse(bytes).map_err(unsupported)?;
    let architecture = match (file.architecture(), file.sub_architecture()) {
        (Architecture::Aarch64, None) => "arm64",
        (Architecture::X86_64, None) => "x86_64",
        _ => return Err(unsupported("unsupported Mach-O architecture")),
    };
    let uuid = file
        .mach_uuid()
        .map_err(unsupported)?
        .ok_or_else(|| Error::new(ErrorKind::SymbolMismatch, "Mach-O has no uuid"))?;
    if !image.architecture.eq_ignore_ascii_case(architecture)
        || !uuid_regex().is_match(&image.identity)
        || u128::from_str_radix(&image.identity.replace('-', ""), 16).ok()
            != Some(u128::from_be_bytes(uuid))
    {
        return Err(Error::new(
            ErrorKind::SymbolMismatch,
            "Mach-O uuid or architecture mismatch",
        ));
    }
    Ok(file)
}

impl Index {
    pub(super) fn open(binary: &Path, debug: Option<&Path>, image: &Image) -> Result<Self> {
        let executable = load(binary)?;
        let file = verified(&executable, image)?;
        let base = file
            .segments()
            .find(|s| s.name().ok() == Some(Some("__TEXT")))
            .ok_or_else(|| unsupported("missing Mach-O text segment"))?
            .address();
        let code = file
            .section_by_name("__text")
            .ok_or_else(|| unsupported("missing Mach-O code section"))?;
        let text = code.address()
            ..code
                .address()
                .checked_add(code.size())
                .ok_or_else(|| Error::invalid("invalid Mach-O text range"))?;
        let extra = debug.map(load).transpose()?;
        let debug_file = extra
            .as_deref()
            .map(|bytes| verified(bytes, image))
            .transpose()?;
        let source = debug_file.as_ref().unwrap_or(&file);
        let dwarf = if source.has_debug_symbols() {
            let mut remaining = MAX_INPUT as usize;
            let sections = Dwarf::load(|id: gimli::SectionId| -> Result<_> {
                let data = source
                    .section_by_name(id.name())
                    .map(|s| s.data())
                    .transpose()
                    .map_err(unsupported)?
                    .unwrap_or_default();
                remaining = remaining
                    .checked_sub(data.len())
                    .ok_or_else(|| unsupported("DWARF sections exceed in-process lookup limit"))?;
                Ok(EndianArcSlice::new(Arc::from(data), LittleEndian))
            })?;
            Some(Context::from_dwarf(sections).map_err(unsupported)?)
        } else {
            None
        };
        let mut symbols = Vec::new();
        if dwarf.is_none() {
            // Mach-O nlist records carry no function size. Keep nearest-name
            // results distinct from DWARF and never cross a section boundary.
            let mut remaining = MAX_INPUT as usize;
            for symbol in file
                .symbols()
                .filter(|s| s.is_definition() && s.section_index() == Some(code.index()))
            {
                let Ok(name) = symbol.name() else { continue };
                remaining = remaining
                    .checked_sub(name.len() + size_of::<(u64, String)>())
                    .ok_or_else(|| {
                        unsupported("Mach-O symbol table exceeds in-process lookup limit")
                    })?;
                symbols.push((
                    symbol.address(),
                    name.strip_prefix('_').unwrap_or(name).to_owned(),
                ));
            }
            symbols.sort_unstable_by_key(|pair| pair.0);
        }
        Ok(Self {
            base,
            text,
            symbols,
            dwarf,
        })
    }

    pub(super) fn lookup(&self, offset: u64) -> Result<Vec<InlineSite>> {
        let address = self
            .base
            .checked_add(offset)
            .ok_or_else(|| Error::invalid("Mach-O address overflow"))?;
        let mut sites = Vec::new();
        if let Some(ctx) = &self.dwarf {
            let mut frames = ctx
                .find_frames(address)
                .skip_all_loads()
                .map_err(unsupported)?;
            while let Some(frame) = frames.next().map_err(unsupported)? {
                if sites.len() >= 128 {
                    return Err(Error::new(
                        ErrorKind::LimitExceeded,
                        "Mach-O inline depth exceeds 128",
                    ));
                }
                let function = frame
                    .function
                    .and_then(|f| f.demangle().ok().map(|name| name.into_owned()));
                let source = frame.location.and_then(|loc| {
                    Some(SourceLocation {
                        file: loc.file.filter(|name| !name.is_empty())?.into(),
                        line: loc.line.filter(|line| *line != 0)?,
                        column: loc.column.filter(|col| *col != 0),
                    })
                });
                sites.push(InlineSite { function, source });
            }
        } else if self.text.contains(&address) {
            let end = self.symbols.partition_point(|(start, _)| *start <= address);
            if let Some((_, name)) = self.symbols[..end].last() {
                sites.push(InlineSite {
                    function: Some(
                        addr2line::demangle_auto(name.as_str().into(), None).into_owned(),
                    ),
                    source: None,
                });
            }
        }
        Ok(sites)
    }
    pub(super) fn method(&self) -> &'static str {
        if self.dwarf.is_some() {
            "addr2line"
        } else {
            "mach-o nlist nearest"
        }
    }
}
