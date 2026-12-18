//! the index owns all bytes used by addr2line. a running build can replace
//! either artifact without invalidating pointers into a previous lookup.
use super::uuid_regex;
use crate::native::{Image, SourceLocation};
use crate::{
    native::InlineSite,
    process::{Error, ErrorKind, Result},
};
use addr2line::Context;
use gimli::{Dwarf, EndianArcSlice, LittleEndian};
use object::{Architecture, Object, ObjectSection, ObjectSegment, ObjectSymbol};
use std::{
    collections::VecDeque,
    fs::{File, Metadata, OpenOptions},
    io::Read,
    ops::Range,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    sync::{Arc, Mutex},
};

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

#[derive(PartialEq, Eq)]
struct Generation {
    device: u64,
    inode: u64,
    len: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}
impl Generation {
    fn of(info: Metadata) -> Self {
        Self {
            device: info.dev(),
            inode: info.ino(),
            len: info.len(),
            modified: (info.mtime(), info.mtime_nsec()),
            changed: (info.ctime(), info.ctime_nsec()),
        }
    }
}

struct Artifact {
    file: File,
    generation: Generation,
}

impl Artifact {
    fn open(path: &Path) -> Result<Self> {
        let file = OpenOptions::new()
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
        Ok(Self {
            file,
            generation: Generation::of(info),
        })
    }

    fn load(&self) -> Result<Vec<u8>> {
        let mut bytes = Vec::with_capacity(self.generation.len as usize);
        (&self.file)
            .take(self.generation.len + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 != self.generation.len
            || Generation::of(self.file.metadata()?) != self.generation
        {
            return Err(Error::new(
                ErrorKind::SymbolMismatch,
                "Mach-O changed during lookup",
            ));
        }
        Ok(bytes)
    }
}

struct Entry {
    identity: String,
    architecture: String,
    binary: Generation,
    debug: Option<Generation>,
    index: Arc<Mutex<Index>>,
}

impl Entry {
    fn input_size(&self) -> u64 {
        self.binary.len + self.debug.as_ref().map_or(0, |d| d.len)
    }
}

// bound the number and total input size of retained indexes. addr2line
// materializes additional tables lazily, so this is not a heap-size bound.
const MAX_INDEXES: usize = 4;
static CACHE: Mutex<VecDeque<Entry>> = Mutex::new(VecDeque::new());

pub(super) fn index_for(
    binary: &Path,
    debug: Option<&Path>,
    image: &Image,
) -> Result<Arc<Mutex<Index>>> {
    let binary = Artifact::open(binary)?;
    let debug = debug.map(Artifact::open).transpose()?;
    {
        let mut cache = CACHE.lock().unwrap();
        if let Some(position) = cache.iter().position(|entry| {
            entry.identity.eq_ignore_ascii_case(&image.identity)
                && entry.architecture.eq_ignore_ascii_case(&image.architecture)
                && entry.binary == binary.generation
                && entry.debug.as_ref() == debug.as_ref().map(|d| &d.generation)
        }) {
            let entry = cache.remove(position).unwrap();
            let index = Arc::clone(&entry.index);
            cache.push_front(entry);
            return Ok(index);
        }
    }
    // never wait for filesystem reads or dwarf parsing under the cache lock.
    let index = Arc::new(Mutex::new(Index::open(&binary, debug.as_ref(), image)?));
    let entry = Entry {
        identity: image.identity.clone(),
        architecture: image.architecture.clone(),
        binary: binary.generation,
        debug: debug.map(|d| d.generation),
        index: Arc::clone(&index),
    };
    if entry.input_size() <= MAX_INPUT {
        let mut cache = CACHE.lock().unwrap();
        cache.retain(|e| e.binary != entry.binary);
        while cache.len() >= MAX_INDEXES
            || cache.iter().map(Entry::input_size).sum::<u64>() + entry.input_size() > MAX_INPUT
        {
            cache.pop_back();
        }
        cache.push_front(entry);
    }
    Ok(index)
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
    fn open(binary: &Artifact, debug: Option<&Artifact>, image: &Image) -> Result<Self> {
        let executable = binary.load()?;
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
        let extra = debug.map(Artifact::load).transpose()?;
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
            // mach-o nlist records carry no function size. keep nearest-name
            // results distinct from dwarf and never cross a section boundary.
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, process::Command};

    #[test]
    fn relocation_reuses_the_index_but_replacement_and_eviction_do_not() {
        let dir = tempfile::tempdir().unwrap();
        let binary = dir.path().join("test");
        fs::write(dir.path().join("main.c"), "int main(void){return 0;}").unwrap();
        assert!(
            Command::new("clang")
                .current_dir(dir.path())
                .args(["main.c", "-o", "test"])
                .status()
                .unwrap()
                .success()
        );
        let dump = Command::new("xcrun")
            .args(["dwarfdump", "--uuid"])
            .arg(&binary)
            .output()
            .unwrap();
        let (identity, architecture) =
            super::super::parse_uuids(&String::from_utf8(dump.stdout).unwrap())
                .unwrap()
                .remove(0);
        let mut image = Image {
            identity_kind: "mach_uuid".into(),
            identity,
            architecture,
            path: binary.clone(),
            load_address: 0x100000000,
            end_address: None,
            file_offset: 0,
            mapped_virtual_address: None,
        };
        let first = index_for(&binary, None, &image).unwrap();
        image.load_address += 0x4000;
        assert!(Arc::ptr_eq(
            &first,
            &index_for(&binary, None, &image).unwrap()
        ));
        let replacement = dir.path().join("replacement");
        fs::copy(&binary, &replacement).unwrap();
        fs::rename(&replacement, &binary).unwrap();
        let second = index_for(&binary, None, &image).unwrap();
        assert!(!Arc::ptr_eq(&first, &second));
        for i in 0..MAX_INDEXES {
            let copy = dir.path().join(i.to_string());
            fs::copy(&binary, &copy).unwrap();
            index_for(&copy, None, &image).unwrap();
        }
        assert!(!Arc::ptr_eq(
            &second,
            &index_for(&binary, None, &image).unwrap()
        ));
    }
}
