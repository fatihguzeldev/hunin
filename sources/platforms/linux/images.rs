// Snapshot the executable through procfs. A same-named file elsewhere on
// the observer's filesystem is never a symbol source.
use super::*;
use hunin_native_formats::dwarf;
use sha2::{Digest, Sha256};
use std::io::Read;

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
fn executable_maps(pid: u32) -> Result<Vec<String>> {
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

fn read_image(pid: u32, expected: &str) -> Result<(fs::Metadata, Vec<u8>)> {
    let file = fs::File::open(format!("/proc/{pid}/exe"))?;
    let meta = file.metadata()?;
    ensure!(
        format!("{}:{}", meta.dev(), meta.ino()) == expected,
        "executable changed before symbol read"
    );
    let mut bytes = vec![];
    file.take(64 * 1024 * 1024 + 1).read_to_end(&mut bytes)?;
    Ok((meta, bytes))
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
}

fn main_mappings(pid: u32, dev: u64, inode: u64) -> Result<Vec<Mapping>> {
    let mut result = Vec::new();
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
        if fields.next().and_then(|f| f.parse().ok()) == Some(inode)
            && u32::from_str_radix(major, 16)? == libc::major(dev)
            && u32::from_str_radix(minor, 16)? == libc::minor(dev)
        {
            result.push(Mapping {
                start: u64::from_str_radix(start, 16)?,
                end: u64::from_str_radix(end, 16)?,
                offset: u64::from_str_radix(offset, 16)?,
            });
        }
    }
    ensure!(!result.is_empty(), "no executable mapping for bound image");
    Ok(result)
}

// A .debug link inside an ELF file cannot authorize opening another path.
// Match both the user's reviewed bytes and the binary's own GNU build ID.
fn separate_debug(image: &dwarf::Symbols, inputs: &[Value]) -> Result<Option<dwarf::Symbols>> {
    let mut available = 32u64 << 20;
    let mut selected: Option<dwarf::Symbols> = None;
    let mut requested = false;
    for input in inputs {
        let Some(path) = input["path"].as_str().filter(|p| p.ends_with(".debug")) else {
            continue;
        };
        requested = true;
        ensure!(
            input["bytes"].as_u64().is_some_and(|n| n <= available),
            "ELF debug byte limit"
        );
        let (bytes, truncated) = crate::stream::original(path.as_ref(), available)?;
        ensure!(
            !truncated && input["sha256"] == format!("{:x}", Sha256::digest(&bytes)),
            "ELF debug file changed"
        );
        available -= bytes.len() as u64;
        let debug = dwarf::Symbols::elf(&bytes)?;
        if debug.arch != image.arch || image.build.is_none() || image.build != debug.build {
            continue;
        }
        ensure!(
            selected.as_ref().is_none_or(|s| s.sha256 == debug.sha256),
            "conflicting ELF debug files"
        );
        selected = Some(debug);
    }
    ensure!(
        !requested || selected.is_some(),
        "no ELF debug file matches build ID and architecture"
    );
    Ok(selected)
}

#[derive(Default)]
pub(crate) struct MainSymbols {
    image: Option<String>,
    id: Option<String>,
    mapped: Vec<Mapping>,
    object: Option<dwarf::Symbols>,
    debug: Option<dwarf::Symbols>,
    debug_issue: Option<String>,
    functions: Vec<(u64, u64, String)>,
}

impl MainSymbols {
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
        let (meta, bytes) = read_image(pid, id)?;
        ensure!(bytes.len() <= 64 << 20, "main executable exceeds 64 MiB");
        let mapped = main_mappings(pid, meta.dev(), meta.ino())?;
        let object = dwarf::Symbols::elf(&bytes)?;
        let mut functions = Vec::new();
        if let Ok(info) = symbols(&bytes)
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
        let (debug, debug_issue) = match separate_debug(&object, inputs) {
            Ok(files) => (files, None),
            Err(e) => (None, Some(e.to_string())),
        };
        let after = sample(pid)?.instance;
        root.verify(&after)?;
        ensure!(
            root.image_id == after.image_id,
            "executable changed during symbol read"
        );
        *self = Self {
            image: Some(after.image),
            id: after.image_id,
            mapped,
            object: Some(object),
            debug,
            debug_issue,
            functions,
        };
        Ok(())
    }

    // A return PC points just past the calling instruction. Instrumented
    // function entries and the sampled leaf use the address as reported.
    fn resolve(&self, frame: &mut Value, pc: u64, base: Option<u64>) -> Option<()> {
        let object = self.object.as_ref()?;
        let map = self
            .mapped
            .iter()
            .find(|m| (m.start..m.end).contains(&pc))?;
        let offset = map.offset.checked_add(pc.checked_sub(map.start)?)?;
        let relative = object.executable_pc(offset)?;
        if base.is_some_and(|b| pc.checked_sub(b) != Some(relative)) {
            return None;
        }
        frame["image"] = json!(self.image);
        frame["image_id"] = json!(self.id);
        frame["image_sha256"] = json!(object.sha256);
        frame["arch"] = json!(object.arch);
        frame["build"] = json!(object.build);
        frame["mapping"] = json!(map.start);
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
        match self.debug.as_ref().unwrap_or(object).lookup(relative) {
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

    // Recheck after copying a perf batch. An exited or changed image
    // cannot vouch for frames that the collector had not yet drained.
    pub fn current(&self, root: &Instance) -> bool {
        if self.object.is_none() {
            return false;
        }
        let Ok(after) = sample(root.pid) else {
            return false;
        };
        let Ok(meta) = fs::metadata(format!("/proc/{}/exe", root.pid)) else {
            return false;
        };
        self.id == after.instance.image_id
            && root.verify(&after.instance).is_ok()
            && self.id.as_deref() == Some(&format!("{}:{}", meta.dev(), meta.ino()))
            && main_mappings(root.pid, meta.dev(), meta.ino()).is_ok_and(|m| m == self.mapped)
    }

    pub fn sampled(&self, row: &mut Value) {
        let Some(stack) = row.get_mut("stack").and_then(Value::as_array_mut) else {
            return;
        };
        let mut resolved = 0;
        for (index, frame) in stack.iter_mut().rev().enumerate() {
            if let Some(pc) = frame["address"]
                .as_str()
                .and_then(|s| s.strip_prefix("0x"))
                .and_then(|s| u64::from_str_radix(s, 16).ok())
                .and_then(|pc| pc.checked_sub((index != 0) as u64))
                && self.resolve(frame, pc, None).is_some()
            {
                resolved += 1;
            }
        }
        if resolved > 0 {
            row["resolution"] = json!("main image matched at mapping snapshots");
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
        let mut raw = json!({"address":format!("0x{address:x}"),"name":null});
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
