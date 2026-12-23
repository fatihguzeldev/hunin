// Snapshot the executable through procfs. A same-named file elsewhere on
// the observer's filesystem is never a symbol source.
use super::*;
use hunin_native_formats::dwarf;
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, io::Read, os::unix::fs::OpenOptionsExt};

#[derive(Default)]
pub(crate) struct Images {
    last: Option<(String, String)>,
}

fn field<const N: usize>(bytes: &[u8], at: usize) -> Result<[u8; N]> {
    Ok(bytes
        .get(at..at.checked_add(N).context("offset overflow")?)
        .context("truncated ELF field")?
        .try_into()?)
}
fn u64_at(bytes: &[u8], at: usize) -> Result<u64> {
    Ok(u64::from_le_bytes(field(bytes, at)?))
}
fn u32_at(bytes: &[u8], at: usize) -> Result<u32> {
    Ok(u32::from_le_bytes(field(bytes, at)?))
}
fn u16_at(bytes: &[u8], at: usize) -> Result<u16> {
    Ok(u16::from_le_bytes(field(bytes, at)?))
}
fn symbols(bytes: &[u8]) -> Result<Value> {
    ensure!(
        bytes.starts_with(b"\x7fELF\x02\x01\x01"),
        "requires little endian ELF64"
    );
    let machine = u16_at(bytes, 18)?;
    let table = usize::try_from(u64_at(bytes, 40)?)?;
    let size = u16_at(bytes, 58)? as usize;
    let count = u16_at(bytes, 60)? as usize;
    ensure!(
        size >= 64 && count > 0 && count * size <= bytes.len().saturating_sub(table),
        "absent or invalid section table"
    );
    let section = |i: usize| -> Result<&[u8]> {
        ensure!(i < count, "bad section index");
        Ok(&bytes[table + i * size..table + (i + 1) * size])
    };
    let data = |s: &[u8]| -> Result<&[u8]> {
        let start = usize::try_from(u64_at(s, 24)?)?;
        let len = usize::try_from(u64_at(s, 32)?)?;
        bytes
            .get(start..start.checked_add(len).context("bad section size")?)
            .context("truncated section")
    };
    let mut entries = vec![];
    let mut visited = 0;
    let mut name_bytes = 0;
    let mut truncated = false;
    'tables: for i in 0..count {
        let s = section(i)?;
        let kind = u32_at(s, 4)?;
        if kind != 2 && kind != 11 {
            continue;
        }
        let names = section(u32_at(s, 40)? as usize)?;
        ensure!(
            u32_at(names, 4)? == 3 && u64_at(s, 56)? == 24,
            "invalid symbol table"
        );
        let names = data(names)?;
        let symbols = data(s)?;
        ensure!(symbols.len().is_multiple_of(24), "partial ELF symbol");
        for sym in symbols.chunks_exact(24) {
            visited += 1;
            if visited > 250_000 || entries.len() >= 16384 || name_bytes > 1_000_000 {
                truncated = true;
                break 'tables;
            }
            if sym[4] & 15 != 2 || u16_at(sym, 6)? == 0 {
                continue;
            }
            let Some(name) = names.get(u32_at(sym, 0)? as usize..) else {
                bail!("invalid symbol name offset")
            };
            let len = name
                .iter()
                .take(65536)
                .position(|&x| x == 0)
                .context("missing name terminator")?;
            if len == 0 {
                continue;
            }
            name_bytes += len;
            entries.push(json!({"name":String::from_utf8_lossy(&name[..len]),"virtual_address":u64_at(sym,8)?,"size":u64_at(sym,16)?,"section":u16_at(sym,6)?,"table":i}));
        }
    }
    Ok(
        json!({"machine":machine,"elf_type":u16_at(bytes,16)?,"symbols":entries,"truncated":truncated}),
    )
}
pub(crate) fn executable_maps(pid: u32) -> Result<Vec<String>> {
    let mut maps = String::new();
    fs::File::open(format!("/proc/{pid}/maps"))?
        .take(4 * 1024 * 1024 + 1)
        .read_to_string(&mut maps)?;
    ensure!(maps.len() <= 4 * 1024 * 1024, "mapping read limit exceeded");
    let executable = maps
        .lines()
        .filter(|row| {
            row.split_ascii_whitespace()
                .nth(1)
                .is_some_and(|flags| flags.contains('x'))
        })
        .map(str::to_owned)
        .collect();
    Ok(executable)
}

fn read_image(pid: u32, expected: &str) -> Result<(fs::File, Vec<u8>)> {
    let file = fs::File::open(format!("/proc/{pid}/exe"))?;
    let meta = file.metadata()?;
    ensure!(
        format!("{}:{}", meta.dev(), meta.ino()) == expected,
        "executable changed before symbol read"
    );
    let mut bytes = vec![];
    (&file).take(64 * 1024 * 1024 + 1).read_to_end(&mut bytes)?;
    ensure!(
        version(&meta) == version(&file.metadata()?),
        "executable changed during symbol read"
    );
    Ok((file, bytes))
}

impl Images {
    pub fn read(&mut self, instance: &Instance) -> Result<Vec<Value>> {
        let pid = instance.pid;
        let current = sample(pid)?.instance;
        instance.verify(&current)?;
        let executable = executable_maps(pid)?;
        let key = (
            current
                .image_id
                .clone()
                .context("missing executable identity")?,
            executable.join("\n"),
        );
        if self.last.as_ref() == Some(&key) {
            return Ok(vec![]);
        }
        let mut row = json!({"kind":"mapping","name":"executable_mappings","image":current.image,"image_id":key.0,
            "maps":executable,"scope":"process","meaning":"executable ranges, offsets, devices, inodes and paths. Main image symbols use ELF virtual addresses. No samples or execution counts."});
        if self.last.as_ref().is_none_or(|(id, _)| id != &key.0) {
            let (_, bytes) = read_image(pid, &key.0)?;
            if bytes.len() <= 64 * 1024 * 1024 {
                row["image_sha256"] = json!(format!("{:x}", Sha256::digest(&bytes)));
                match symbols(&bytes) {
                    Ok(info) => row["elf"] = info,
                    Err(e) => row["symbols_unavailable"] = json!(e.to_string()),
                }
            } else {
                row["symbols_unavailable"] = json!("image exceeds 64 MiB")
            }
        }
        let after = sample(pid)?.instance;
        current.verify(&after)?;
        ensure!(
            current.image_id == after.image_id,
            "executable changed during mapping read"
        );
        self.last = Some(key);
        Ok(vec![row])
    }
}

#[test]
fn inaccessible_and_stale_identity_never_publish_mappings() {
    let mut id = sample(std::process::id()).unwrap().instance;
    let mut images = Images::default();
    id.lifetime.push_str(":stale");
    assert!(images.read(&id).is_err());
    id.pid = u32::MAX;
    assert!(images.read(&id).is_err());
    assert!(images.last.is_none());
    assert!(symbols(b"\x7fELF\x02\x01\x01").is_err());
}

#[derive(Clone, PartialEq)]
struct Mapping {
    start: u64,
    end: u64,
    offset: u64,
    path: String,
}

type Identity = (u64, u64);
type Catalog = BTreeMap<Identity, Vec<Mapping>>;

// Docker's fakeowner mounts can report the backing device through fstat,
// while /proc/PID/maps reports the mount's own device. Resolve that device
// only through the pinned descriptor. Neither a filename nor a matching
// inode on another filesystem is evidence of executable identity.
fn mapped_device(info: &str, mounts: &str) -> Option<u64> {
    let id = info
        .lines()
        .find_map(|line| line.strip_prefix("mnt_id:"))?
        .trim();
    let mut records = mounts
        .lines()
        .filter(|line| line.split_ascii_whitespace().next() == Some(id));
    let record = records.next()?;
    if records.next().is_some()
        || record
            .split_once(" - ")?
            .1
            .split_ascii_whitespace()
            .next()?
            != "fakeowner"
    {
        return None;
    }
    let (major, minor) = record.split_ascii_whitespace().nth(2)?.split_once(':')?;
    Some(libc::makedev(major.parse().ok()?, minor.parse().ok()?))
}

fn mount_identity(file: &fs::File, meta: &fs::Metadata) -> Option<Identity> {
    use std::os::fd::AsRawFd;
    fn proc_text(path: &str) -> Option<String> {
        let mut text = String::new();
        fs::File::open(path)
            .ok()?
            .take(4 * 1024 * 1024 + 1)
            .read_to_string(&mut text)
            .ok()?;
        (text.len() <= 4 * 1024 * 1024).then_some(text)
    }
    let info = proc_text(&format!("/proc/self/fdinfo/{}", file.as_raw_fd()))?;
    let mounts = proc_text("/proc/self/mountinfo")?;
    Some((mapped_device(&info, &mounts)?, meta.ino()))
}

fn image_key(file: &fs::File, meta: &fs::Metadata) -> Identity {
    // A backing file can also be mapped in its own right. A verified
    // projection is authoritative even when both devices occur in maps.
    mount_identity(file, meta).unwrap_or_else(|| (meta.dev(), meta.ino()))
}

#[test]
fn mapped_device_requires_the_open_descriptors_own_fakeowner_mount() {
    let info = "pos:\t0\nmnt_id:\t150\nino:\t43605\n";
    let mounts = "15 1 0:41 / / rw - overlay overlay rw\n150 141 0:46 /x /witness ro - fakeowner /run/host ro\n";
    assert_eq!(mapped_device(info, mounts), Some(libc::makedev(0, 46)));
    assert_eq!(mapped_device("mnt_id: 15", mounts), None);
    assert_eq!(mapped_device("mnt_id: 151", mounts), None);
    assert_eq!(
        mapped_device(info, &mounts.replace("fakeowner", "ext4")),
        None
    );
    assert_eq!(mapped_device(info, &mounts.repeat(2)), None);
}

fn mappings(pid: u32) -> Result<Catalog> {
    let mut result = Catalog::new();
    for line in executable_maps(pid)? {
        let mut fields = line.split_ascii_whitespace();
        let (start, end) = fields
            .next()
            .and_then(|f| f.split_once('-'))
            .context("missing mapped range")?;
        let offset = fields.nth(1).context("missing file offset")?;
        let (major, minor) = fields
            .next()
            .and_then(|f| f.split_once(':'))
            .context("missing mapped device")?;
        let inode = fields
            .next()
            .context("missing mapped inode")?
            .parse::<u64>()?;
        if inode == 0 {
            continue;
        }
        let dev = libc::makedev(
            u32::from_str_radix(major, 16)?,
            u32::from_str_radix(minor, 16)?,
        );
        // Leading padding is a procfs delimiter. Interior spaces belong
        // to the mapped name and must survive the projection.
        let path = line
            .splitn(6, ' ')
            .nth(5)
            .unwrap_or_default()
            .trim_start()
            .to_owned();
        result.entry((dev, inode)).or_default().push(Mapping {
            start: u64::from_str_radix(start, 16)?,
            end: u64::from_str_radix(end, 16)?,
            offset: u64::from_str_radix(offset, 16)?,
            path,
        });
    }
    Ok(result)
}

// A .debug link inside an ELF file cannot authorize opening another path.
// Match both the user's reviewed bytes and the binary's own GNU build ID.
fn separate_debug(inputs: &[Value]) -> Result<Vec<dwarf::Symbols>> {
    let mut available = 32u64 << 20;
    let mut selected = Vec::new();
    for input in inputs {
        let Some(path) = input["path"].as_str().filter(|p| p.ends_with(".debug")) else {
            continue;
        };
        ensure!(
            selected.len() < 64 && input["bytes"].as_u64().is_some_and(|n| n <= available),
            "ELF debug file or byte limit"
        );
        let (bytes, truncated) = crate::stream::original(path.as_ref(), available)?;
        ensure!(
            !truncated && input["sha256"] == format!("{:x}", Sha256::digest(&bytes)),
            "ELF debug file changed"
        );
        available -= bytes.len() as u64;
        let debug = dwarf::Symbols::elf(&bytes)?;
        selected.push(debug);
    }
    Ok(selected)
}

struct Image {
    image: String,
    identity: Identity,
    file_device: u64,
    mapped: Vec<Mapping>,
    object: dwarf::Symbols,
    debug: Option<usize>,
    debug_issue: Option<String>,
    functions: Vec<(u64, u64, String)>,
}
impl Image {
    fn parse(
        image: String,
        identity: Identity,
        file_device: u64,
        mapped: Vec<Mapping>,
        bytes: &[u8],
        files: &[dwarf::Symbols],
    ) -> Result<Self> {
        let object = dwarf::Symbols::elf(bytes)?;
        let mut functions = Vec::new();
        if let Ok(info) = symbols(bytes)
            && info["truncated"] == false
            && let Some(entries) = info["symbols"].as_array()
        {
            for entry in entries {
                let start = entry["virtual_address"].as_u64().unwrap();
                let size = entry["size"].as_u64().unwrap();
                if size != 0
                    && let Some(end) = start.checked_add(size)
                {
                    functions.push((start, end, entry["name"].as_str().unwrap().to_owned()));
                }
            }
            functions.sort_unstable();
            functions.dedup();
        }
        let mut matches = files.iter().enumerate().filter(|(_, f)| {
            f.arch == object.arch && object.build.is_some() && object.build == f.build
        });
        let (debug, debug_issue) = match matches.next() {
            Some((_, file)) if matches.any(|(_, other)| other.sha256 != file.sha256) => {
                (None, Some("conflicting ELF debug files".into()))
            }
            Some((index, _)) => (Some(index), None),
            None if !files.is_empty() => (
                None,
                Some("no ELF debug file matches build ID and architecture".into()),
            ),
            _ => (None, None),
        };
        Ok(Self {
            image,
            identity,
            file_device,
            mapped,
            object,
            debug,
            debug_issue,
            functions,
        })
    }

    fn resolve(
        &self,
        frame: &mut Value,
        pc: u64,
        base: Option<u64>,
        files: &[dwarf::Symbols],
    ) -> Option<()> {
        let object = &self.object;
        let map = self
            .mapped
            .iter()
            .find(|m| (m.start..m.end).contains(&pc))?;
        let offset = map.offset.checked_add(pc.checked_sub(map.start)?)?;
        let (load_offset, load_address) = object.executable_load(offset)?;
        let relative = load_address.checked_add(offset - load_offset)?;
        if base.is_some_and(|b| pc.checked_sub(b) != Some(relative)) {
            return None;
        }
        frame["image"] = json!(self.image);
        frame["image_id"] = json!(format!("{}:{}", self.file_device, self.identity.1));
        if self.file_device != self.identity.0 {
            frame["mapping_device"] = json!(self.identity.0);
        }
        frame["image_sha256"] = json!(object.sha256);
        frame["arch"] = json!(object.arch);
        frame["build"] = json!(object.build);
        frame["mapping"] = json!(map.start);
        frame["load_segment"] = json!({"address":load_address,"offset":load_offset});
        frame["mapping_end"] = json!(map.end);
        frame["mapping_offset"] = json!(map.offset);
        frame["file_offset"] = json!(offset);
        frame["virtual_address"] = json!(relative);
        let index = self
            .functions
            .partition_point(|(start, _, _)| *start <= relative);
        if let Some((start, end, name)) = self.functions[..index].last()
            && relative < *end
        {
            let candidates = self.functions[..index]
                .iter()
                .rev()
                .take_while(|(addr, _, _)| addr == start)
                .filter(|(_, stop, _)| relative < *stop)
                .map(|(_, _, name)| name)
                .take(16)
                .collect::<Vec<_>>();
            frame["symbol_offset"] = json!(relative - start);
            if candidates.len() > 1 {
                frame["symbol_candidates"] = json!(candidates);
            } else {
                frame["symbol"] = json!(name);
                frame["name"] = json!(dwarf::demangle(name));
                frame["resolution"] = json!("ELF symbol");
            }
        }
        if let Some(issue) = &self.debug_issue {
            frame["debug_input_issue"] = json!(issue);
        }
        match self
            .debug
            .map(|index| &files[index])
            .unwrap_or(object)
            .lookup(relative)
        {
            Ok(Some(fields)) => dwarf::apply(frame, fields),
            Err(e) => frame["debug_error"] = json!(e.to_string()),
            _ => {}
        }
        if frame["name"].is_string() {
            frame["id"] = json!([
                object.sha256,
                frame["symbol"],
                frame["reported_name"],
                frame["name"]
            ]);
        }
        Some(())
    }
}
fn version(meta: &fs::Metadata) -> (u64, i64, i64, i64, i64) {
    (
        meta.len(),
        meta.mtime(),
        meta.mtime_nsec(),
        meta.ctime(),
        meta.ctime_nsec(),
    )
}

struct Library {
    image: Image,
    file: fs::File,
    opened: fs::Metadata,
    reviewed: bool,
}

// Never follow a path printed in /proc/PID/maps or supplied by dladdr.
// map_files names the kernel's actual mapping. Where access is restricted,
// a separately reviewed input may supply bytes for that device and inode.
fn library(
    pid: u32,
    identity: Identity,
    mapped: &[Mapping],
    input: Option<&Value>,
    remaining: &mut u64,
    debug: &[dwarf::Symbols],
) -> Result<Library> {
    let first = &mapped[0];
    let file = match input {
        Some(input) => fs::File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(input["path"].as_str().context("missing library input")?)?,
        None => fs::File::options()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(format!(
                "/proc/{pid}/map_files/{:x}-{:x}",
                first.start, first.end
            ))?,
    };
    let opened = file.metadata()?;
    ensure!(
        opened.is_file() && image_key(&file, &opened) == identity,
        "mapped library changed"
    );
    ensure!(opened.len() <= *remaining, "library byte limit");
    let mut bytes = Vec::new();
    (&file).take(*remaining + 1).read_to_end(&mut bytes)?;
    *remaining = remaining.saturating_sub(bytes.len() as u64);
    ensure!(
        opened.len() == bytes.len() as u64 && version(&file.metadata()?) == version(&opened),
        "mapped library changed"
    );
    ensure!(
        bytes.starts_with(b"\x7fELF\x02\x01\x01") && u16_at(&bytes, 16)? == 3,
        "expected ELF64 shared object"
    );
    let image = Image::parse(
        first.path.clone(),
        identity,
        opened.dev(),
        mapped.to_vec(),
        &bytes,
        debug,
    )?;
    if let Some(input) = input {
        ensure!(
            input["sha256"] == image.object.sha256,
            "reviewed library bytes changed"
        );
    }
    Ok(Library {
        image,
        file,
        opened,
        reviewed: input.is_some(),
    })
}

#[derive(Default)]
pub(crate) struct ImageSymbols {
    root: Option<Instance>,
    main: Option<Image>,
    libraries: Vec<Library>,
    unresolved: Vec<(Vec<Mapping>, String)>,
    debug: Vec<dwarf::Symbols>,
    debug_issue: Option<String>,
    omitted: usize,
}

impl ImageSymbols {
    pub fn unavailable(&mut self, error: anyhow::Error) {
        self.debug_issue = Some(error.to_string());
    }
    pub fn bind(&mut self, root: &Instance, inputs: &[Value]) -> Result<()> {
        let pid = root.pid;
        let id = root
            .image_id
            .as_deref()
            .context("missing executable identity")?;
        root.verify(&sample(pid)?.instance)?;
        let (file, bytes) = read_image(pid, id)?;
        let meta = file.metadata()?;
        ensure!(bytes.len() <= 64 << 20, "main executable exceeds 64 MiB");
        let mut maps = mappings(pid)?;
        let identity = image_key(&file, &meta);
        let mapped = maps
            .remove(&identity)
            .context("no executable mapping for bound image")?;
        let (debug, debug_issue) = match separate_debug(inputs) {
            Ok(files) => (files, None),
            Err(error) => (vec![], Some(error.to_string())),
        };
        let main = Image::parse(
            root.image.clone(),
            identity,
            meta.dev(),
            mapped,
            &bytes,
            &debug,
        )?;
        let mut reviewed = BTreeMap::new();
        for input in inputs {
            if let Some(path) = input["path"].as_str()
                && let Ok(file) = fs::File::options()
                    .read(true)
                    .custom_flags(libc::O_PATH | libc::O_NOFOLLOW)
                    .open(path)
                && let Ok(meta) = file.metadata()
                && meta.is_file()
                && maps.keys().any(|&(_, ino)| ino == meta.ino())
            {
                reviewed.insert(image_key(&file, &meta), input);
            }
        }
        let count = maps.len();
        let mut maps = maps.into_iter().collect::<Vec<_>>();
        maps.sort_by_key(|(key, _)| !reviewed.contains_key(key));
        let mut remaining = 64u64 << 20;
        let mut libraries = vec![];
        let mut unresolved = vec![];
        for (key, segments) in maps.into_iter().take(64) {
            match library(
                pid,
                key,
                &segments,
                reviewed.get(&key).copied(),
                &mut remaining,
                &debug,
            ) {
                Ok(image) => libraries.push(image),
                Err(error) => unresolved.push((segments, error.to_string())),
            }
        }
        let after = sample(pid)?.instance;
        root.verify(&after)?;
        ensure!(
            root.image_id == after.image_id,
            "executable changed during symbol read"
        );
        *self = Self {
            root: Some(after),
            main: Some(main),
            omitted: count - libraries.len(),
            unresolved,
            libraries,
            debug,
            debug_issue,
        };
        Ok(())
    }
    // A detached or changed library stays retired. Neither an address reused
    // later nor an exited process can establish identity for a pending batch.
    pub fn current(&mut self) -> bool {
        let Some(root) = &self.root else { return false };
        let Some(main) = &self.main else { return false };
        let maps = mappings(root.pid).ok();
        let valid = maps
            .as_ref()
            .is_some_and(|m| m.get(&main.identity) == Some(&main.mapped))
            && sample(root.pid).is_ok_and(|s| {
                root.verify(&s.instance).is_ok() && root.image_id == s.instance.image_id
            });
        let before = self.libraries.len();
        self.libraries.retain(|lib| {
            let matches = valid
                && maps
                    .as_ref()
                    .is_some_and(|m| m.get(&lib.image.identity) == Some(&lib.image.mapped))
                && lib
                    .file
                    .metadata()
                    .is_ok_and(|meta| version(&meta) == version(&lib.opened));
            if !matches {
                self.unresolved.push((
                    lib.image.mapped.clone(),
                    "library changed or no longer verifiable at drain".into(),
                ));
            }
            matches
        });
        self.omitted += before - self.libraries.len();
        valid
    }
    pub fn check_libraries(&mut self) {
        if !self.libraries.is_empty() {
            self.current();
        }
    }

    fn resolve(&self, frame: &mut Value, pc: u64, main_bias: Option<u64>) -> Option<()> {
        if self
            .main
            .as_ref()?
            .resolve(frame, pc, main_bias, &self.debug)
            .is_some()
        {
            return Some(());
        }
        let bias = match frame.get("image_base") {
            None => None,
            Some(v) => Some(u64::from_str_radix(v.as_str()?.strip_prefix("0x")?, 16).ok()?),
        };
        for lib in &self.libraries {
            if lib.image.resolve(frame, pc, bias, &self.debug).is_some() {
                frame["image_role"] = json!("shared_object");
                frame["image_binding"] = json!(if lib.reviewed {
                    "reviewed input"
                } else {
                    "procfs map_files"
                });
                frame["mapping_evidence"] = json!("matched at binding and drain snapshots");
                return Some(());
            }
        }
        if self.omitted > 0 {
            frame["unavailable_shared_objects"] = json!(self.omitted);
            if let Some((_, reason)) = self
                .unresolved
                .iter()
                .find(|(maps, _)| maps.iter().any(|m| (m.start..m.end).contains(&pc)))
            {
                frame["mapping_issue"] = json!(reason);
            }
        }
        None
    }
    pub fn sampled(&self, row: &mut Value) {
        let Some(stack) = row.get_mut("stack").and_then(Value::as_array_mut) else {
            return;
        };
        let mut resolved = 0;
        for (index, frame) in stack.iter_mut().rev().enumerate() {
            let caller = frame["return_address"].as_bool().unwrap_or(index != 0);
            if let Some(pc) = frame["address"]
                .as_str()
                .and_then(|s| s.strip_prefix("0x"))
                .and_then(|s| u64::from_str_radix(s, 16).ok())
                .and_then(|pc| pc.checked_sub(caller as u64))
                && self.resolve(frame, pc, None).is_some()
            {
                frame["return_address"] = json!(caller);
                resolved += 1;
            }
        }
        if resolved > 0 {
            row["resolution"] = json!("image matched at mapping snapshots");
            row["mapped_frames"] = json!(resolved);
        }
    }

    pub fn instrumented(&self, row: &mut Value) {
        if let Some(reason) = &self.debug_issue {
            row["debug_input_issue"] = json!(reason);
        }
        if let Some(stack) = row.get_mut("stack").and_then(Value::as_array_mut) {
            for frame in stack {
                if let Some(pc) = frame["address"]
                    .as_str()
                    .and_then(|s| s.strip_prefix("0x"))
                    .and_then(|s| u64::from_str_radix(s, 16).ok())
                {
                    let name = frame["name"].clone();
                    let image = frame["image"].clone();
                    if self.resolve(frame, pc, None).is_some() {
                        frame["producer_name"] = name;
                        frame["producer_image"] = image;
                    }
                }
            }
        }
    }
    fn frame(&self, address: u64, base: u64, caller: bool) -> Value {
        let mut raw =
            json!({"address":format!("0x{address:x}"),"name":null,"return_address":caller});
        if let Some(pc) = address.checked_sub(caller as u64) {
            self.resolve(&mut raw, pc, Some(base));
        }
        raw
    }
    pub fn wall_sample(&self, fields: &[Value]) -> Result<Value> {
        ensure!(
            (5..=68).contains(&fields.len()),
            "invalid native stack depth"
        );
        let args = fields
            .iter()
            .map(|v| v.as_u64().context("invalid numeric sample field"))
            .collect::<Result<Vec<_>>>()?;
        let stack = args[4..]
            .iter()
            .enumerate()
            .map(|(i, &addr)| self.frame(addr, args[2], i + 5 != args.len()))
            .collect::<Vec<_>>();
        Ok(
            json!({"kind":"sample","name":"wall","unit":"count","value":1,
            "pid":args[0],"worker":args[0],"scope":"initial_thread","source_ns":args[1],
            "load_bias":args[2],"truncated":args[3]!=0,"stack":stack,"debug_input_issue":self.debug_issue}),
        )
    }
}

#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
impl ImageSymbols {
    // Retain only sections needed to walk real executable PT_LOAD ranges.
    // Re-read the original, already checked handles and verify their digests.
    pub(super) fn walker(&self) -> Result<super::walk::Walker> {
        use object::{Object, ObjectSegment, SegmentFlags};
        use std::os::unix::fs::FileExt;
        let mut walker = super::walk::Walker::default();
        let mut budget = 128_u64 << 20;
        let mut register = |image: &Image, bytes: &[u8]| -> Result<()> {
            ensure!(
                format!("{:x}", Sha256::digest(bytes)) == image.object.sha256,
                "ELF changed during unwind binding"
            );
            let file = object::File::parse(bytes)?;
            for segment in file.segments() {
                if !matches!(segment.flags(),SegmentFlags::Elf{p_flags} if p_flags & object::elf::PF_X != 0)
                {
                    continue;
                }
                let (offset, size) = segment.file_range();
                let end = offset
                    .checked_add(size)
                    .context("ELF file range overflow")?;
                for map in &image.mapped {
                    let begin = map.offset.max(offset);
                    let stop = end.min(
                        map.offset
                            .checked_add(map.end - map.start)
                            .context("mapping overflow")?,
                    );
                    if stop <= begin {
                        continue;
                    }
                    let actual = map.start + (begin - map.offset);
                    let relative = segment
                        .address()
                        .checked_add(begin - offset)
                        .context("ELF address overflow")?;
                    let base = actual.checked_sub(relative).context("invalid load bias")?;
                    budget = budget
                        .checked_sub(bytes.len() as u64)
                        .context("unwind image byte budget exceeded")?;
                    walker.add(
                        &image.image,
                        &file,
                        actual..actual + (stop - begin),
                        base,
                        0,
                    )?;
                }
            }
            Ok(())
        };
        let root = self.root.as_ref().context("missing unwind target")?;
        let (_, bytes) = read_image(
            root.pid,
            root.image_id
                .as_deref()
                .context("missing executable identity")?,
        )?;
        register(self.main.as_ref().context("missing executable")?, &bytes)?;
        for lib in &self.libraries {
            let mut bytes = vec![0; lib.opened.len() as usize];
            lib.file.read_exact_at(&mut bytes, 0)?;
            register(&lib.image, &bytes)?;
        }
        Ok(walker)
    }

    pub(super) fn unwind_current(&mut self) -> bool {
        let count = self.libraries.len();
        self.current() && self.libraries.len() == count
    }
}
