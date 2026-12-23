// Snapshot the executable through procfs. A same-named file elsewhere on
// the observer's filesystem is never a symbol source.
use super::*;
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
impl Images {
    pub fn read(&mut self, instance: &Instance) -> Result<Vec<Value>> {
        let pid = instance.pid;
        let current = sample(pid)?.instance;
        instance.verify(&current)?;
        let mut maps = String::new();
        fs::File::open(format!("/proc/{pid}/maps"))?
            .take(4 * 1024 * 1024 + 1)
            .read_to_string(&mut maps)?;
        ensure!(maps.len() <= 4 * 1024 * 1024, "mapping read limit exceeded");
        let executable: Vec<_> = maps
            .lines()
            .filter(|row| {
                row.split_ascii_whitespace()
                    .nth(1)
                    .is_some_and(|flags| flags.contains('x'))
            })
            .collect();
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
            let file = fs::File::open(format!("/proc/{pid}/exe"))?;
            let meta = file.metadata()?;
            ensure!(
                format!("{}:{}", meta.dev(), meta.ino()) == key.0,
                "executable changed before symbol read"
            );
            let mut bytes = vec![];
            file.take(64 * 1024 * 1024 + 1).read_to_end(&mut bytes)?;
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

// A return address belongs to the calling instruction immediately before it.
// Resolve only sized functions in the bound main executable. Other images,
// JIT code and anonymous ranges keep their raw PCs and an unknown label.
#[derive(Default)]
pub(crate) struct MainSymbols {
    image: Option<String>,
    id: Option<String>,
    functions: Vec<(u64, u64, String)>,
}

impl MainSymbols {
    pub fn bind(&mut self, root: &Instance) -> Result<()> {
        let mut rows = Images::default().read(root)?;
        let image = rows.pop().context("no executable binding")?;
        self.image = image["image"].as_str().map(str::to_owned);
        self.id = image["image_id"].as_str().map(str::to_owned);
        let symbols = image["elf"]["symbols"]
            .as_array()
            .context("no ELF symbols")?;
        for symbol in symbols {
            let start = symbol["virtual_address"].as_u64().unwrap();
            let size = symbol["size"].as_u64().unwrap();
            if size != 0
                && let Some(end) = start.checked_add(size)
            {
                self.functions
                    .push((start, end, symbol["name"].as_str().unwrap().to_owned()));
            }
        }
        self.functions.sort_unstable();
        ensure!(!self.functions.is_empty(), "no sized ELF functions");
        ensure!(
            image["elf"]["truncated"] == false,
            "truncated ELF symbol table"
        );
        Ok(())
    }
    fn frame(&self, address: u64, base: u64, caller: bool) -> Value {
        let mut raw = json!({"address":format!("0x{address:x}"), "name":null});
        let Some(relative) = address
            .checked_sub(base)
            .and_then(|a| a.checked_sub(caller as u64))
        else {
            return raw;
        };
        let index = self
            .functions
            .partition_point(|(start, _, _)| *start <= relative);
        if let Some((start, end, name)) = self.functions[..index].last()
            && relative < *end
        {
            raw["name"] = json!(name);
            raw["image"] = json!(self.image);
            raw["image_id"] = json!(self.id);
            raw["virtual_address"] = json!(relative);
            raw["symbol_offset"] = json!(relative - start);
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
            "load_bias":args[2],"truncated":args[3]!=0,"stack":stack}),
        )
    }
}
