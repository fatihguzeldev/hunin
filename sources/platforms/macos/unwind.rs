// Resolve only explicitly bound binaries. A reported address, dylib name or
// debug reference is never authority to read another file from disk.
mod channel;

use crate::platforms::{Instance, sample, walk::Walker};
use anyhow::{Context, Result, ensure};
use hunin_native_formats::dwarf::{self, Symbols};
use object::{Object, ObjectSection, ObjectSegment};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{ops::Range, process::Command};

fn bytes(input: &Value, available: &mut u64) -> Result<Vec<u8>> {
    let path = input["path"].as_str().context("missing Mach-O input")?;
    let (bytes, truncated) = crate::stream::original(path.as_ref(), *available)?;
    ensure!(!truncated, "Mach-O input size limit");
    ensure!(
        input["sha256"] == format!("{:x}", Sha256::digest(&bytes)),
        "Mach-O input changed"
    );
    *available -= bytes.len() as u64;
    Ok(bytes)
}

pub(crate) fn linked(program: &Value) -> bool {
    let Ok(bytes) = bytes(program, &mut (64 << 20)) else {
        return false;
    };
    let Ok(file) = object::File::parse(&*bytes) else {
        return false;
    };
    let arch = if cfg!(target_arch = "aarch64") {
        object::Architecture::Aarch64
    } else {
        object::Architecture::X86_64
    };
    file.architecture() == arch
        && file.format() == object::BinaryFormat::MachO
        && file.mach_uuid().ok().flatten().is_some()
        && file
            .section_by_name("__hunin_unwind")
            .and_then(|s| s.data().ok())
            == Some(b"hunin-unwind-v1\0")
}

struct Image {
    bytes: Vec<u8>,
    path: String,
    id: [u8; 16],
    text: u64,
    size: u64,
    symbols: Symbols,
    debug: Option<Symbols>,
    conflict: bool,
    ambiguous: bool,
    mapped: Range<u64>,
}

impl Image {
    fn load(input: &Value, limit: &mut u64) -> Result<Self> {
        let bytes = bytes(input, limit)?;
        let file = object::File::parse(&*bytes)?;
        let id = file.mach_uuid()?.context("missing image UUID")?;
        let text = file
            .segments()
            .find(|s| s.name().ok().flatten() == Some("__TEXT"))
            .context("missing __TEXT")?;
        let (text, size) = (text.address(), text.size());
        text.checked_add(size).context("invalid __TEXT range")?;
        let symbols = Symbols::macho(&bytes)?;
        Ok(Self {
            path: input["path"].as_str().unwrap().to_owned(),
            id,
            text,
            size,
            symbols,
            debug: None,
            conflict: false,
            ambiguous: false,
            mapped: 0..0,
            bytes,
        })
    }

    fn resolve(&self, frame: &mut Value, pc: u64) {
        let address = self.text + (pc - self.mapped.start);
        frame["image"] = json!(self.path);
        frame["build"] = json!(self.symbols.build);
        frame["arch"] = json!(self.symbols.arch);
        frame["image_sha256"] = json!(self.symbols.sha256);
        frame["virtual_address"] = json!(address);
        frame["mapping"] = json!({"base":self.mapped.start,"end":self.mapped.end,"text":self.text});
        match self.debug.as_ref().unwrap_or(&self.symbols).lookup(address) {
            Ok(Some(fields)) => dwarf::apply(frame, fields),
            Ok(None) => frame["resolution"] = json!("no matching DWARF location"),
            Err(e) => frame["resolution"] = json!(format!("DWARF lookup failed: {e}")),
        }
    }
}

#[derive(Default)]
struct Images {
    files: Vec<Image>,
    issues: Vec<Value>,
}

impl Images {
    fn load(binding: &Value, n: usize) -> Result<Self> {
        let mut set = Self::default();
        let mut remaining = 64 << 20;
        let mut debug_budget = 32 << 20;
        set.files
            .push(Image::load(&binding["program"], &mut remaining)?);
        let inputs = binding["inputs"]
            .as_array()
            .and_then(|v| v.get(..n))
            .context("missing reviewed inputs")?;
        for debug in [false, true] {
            for input in inputs {
                let Some(path) = input["path"].as_str() else {
                    continue;
                };
                // The DWARF file is usually named libfoo.dylib as well.
                if debug != path.contains(".dSYM/Contents/Resources/DWARF/")
                    || !(debug || path.ends_with(".dylib") || path.ends_with(".so"))
                {
                    continue;
                }
                let result = (|| -> Result<()> {
                    if debug {
                        let symbols = Symbols::macho(&bytes(input, &mut debug_budget)?)?;
                        let file = set
                            .files
                            .iter_mut()
                            .find(|file| {
                                file.symbols.build == symbols.build
                                    && file.symbols.arch == symbols.arch
                            })
                            .context("dSYM build or architecture mismatch")?;
                        if file
                            .debug
                            .as_ref()
                            .is_some_and(|old| old.sha256 != symbols.sha256)
                        {
                            file.conflict = true;
                            file.debug = None;
                        }
                        ensure!(!file.conflict, "ambiguous dSYM files");
                        file.debug = Some(symbols);
                    } else {
                        ensure!(set.files.len() < 64, "Mach-O image count limit");
                        let file = Image::load(input, &mut remaining)?;
                        if let Some(old) = set.files.iter_mut().find(|old| old.id == file.id) {
                            old.ambiguous |= file.symbols.sha256 != old.symbols.sha256;
                            ensure!(
                                file.symbols.sha256 == old.symbols.sha256,
                                "duplicate image UUID"
                            );
                        } else {
                            set.files.push(file);
                        }
                    }
                    Ok(())
                })();
                if let Err(error) = result {
                    set.issues.push(json!({"kind":"event","scope":"process","name":"unwind_incomplete","input":path,"reason":error.to_string()}));
                }
            }
        }
        Ok(set)
    }

    fn bind(&mut self, loaded: &[([u8; 16], u64)]) -> Result<Walker> {
        let mut walker = Walker::default();
        let mut mapped = Vec::<Range<u64>>::new();
        for (index, file) in self.files.iter_mut().enumerate() {
            if file.ambiguous && index != 0 {
                continue;
            }
            let mut bases = loaded.iter().filter(|(id, _)| *id == file.id);
            let Some(&(_, base)) = bases.next() else {
                ensure!(index != 0, "reviewed executable missing from dyld snapshot");
                file.mapped = 0..0;
                continue;
            };
            ensure!(
                base > 0 && bases.next().is_none(),
                "ambiguous loaded Mach-O image"
            );
            file.mapped = base..base.checked_add(file.size).context("invalid image slide")?;
            ensure!(
                mapped
                    .iter()
                    .all(|r| r.end <= file.mapped.start || r.start >= file.mapped.end),
                "overlapping Mach-O mappings"
            );
            mapped.push(file.mapped.clone());
            walker.add(
                &file.path,
                &object::File::parse(&*file.bytes)?,
                file.mapped.clone(),
                base,
                file.text,
            )?;
        }
        Ok(walker)
    }

    fn resolve(&self, row: &mut Value) {
        for frame in row["stack"].as_array_mut().unwrap() {
            let Some(pc) = frame["address"]
                .as_str()
                .and_then(|s| s.strip_prefix("0x"))
                .and_then(|s| u64::from_str_radix(s, 16).ok())
                .and_then(|v| v.checked_sub(u64::from(frame["return_address"] == true)))
            else {
                continue;
            };
            let Some((index, file)) = self
                .files
                .iter()
                .enumerate()
                .find(|(_, f)| f.mapped.contains(&pc))
            else {
                frame["resolution"] = json!("no matching reviewed Mach-O image");
                continue;
            };
            frame["image_role"] = json!(if index == 0 {
                "executable"
            } else {
                "shared_object"
            });
            file.resolve(frame, pc);
        }
    }
}

pub(crate) struct Unwind {
    channel: channel::Channel,
    images: Images,
    walker: Walker,
    generation: u64,
    changes: u32,
    loaded: Vec<([u8; 16], u64)>,
}

impl Unwind {
    pub fn prepare(command: &mut Command, binding: &Value, n: usize) -> Result<Self> {
        Ok(Self {
            images: Images::load(binding, n)?,
            channel: channel::Channel::prepare(command)?,
            walker: Walker::default(),
            generation: 0,
            changes: 0,
            loaded: vec![],
        })
    }

    pub fn read(&mut self, root: &Instance) -> Result<Vec<Value>> {
        let id: String = self.images.files[0]
            .id
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        ensure!(
            root.image_id.as_ref() == Some(&id),
            "running executable UUID mismatch"
        );
        let batch = self.channel.read(root.pid)?;
        let after = sample(root.pid)?.instance;
        root.verify(&after)?;
        ensure!(
            after.image_id == root.image_id,
            "image changed during stack copy"
        );
        let mut rows = std::mem::take(&mut self.images.issues);
        if batch.generation == 0
            || batch.threads.is_empty()
            || batch.unavailable > 0
            || batch.overflow > 0
        {
            rows.push(json!({"kind":"event","scope":"process","name":"unwind_incomplete",
                "reason":if batch.generation==0 {"dyld mappings changed during stack copy"}else{"threads or images unavailable"},
                "lost":batch.generation==0 || batch.threads.is_empty() || batch.unavailable>0,
                "missed_threads":batch.unavailable,"untracked_images":batch.overflow}));
            if batch.generation == 0 {
                return Ok(rows);
            }
        }
        if self.generation != batch.generation {
            ensure!(self.changes < 16, "unwind mapping change limit");
            self.walker = self.images.bind(&batch.images)?;
            self.generation = batch.generation;
            self.changes += 1;
            self.loaded = batch.images;
        } else {
            ensure!(
                batch.images == self.loaded,
                "dyld image list changed without a notification"
            );
        }
        for (tid, state, snapshot) in batch.threads {
            let mut row = self.walker.walk(snapshot);
            row["tid"] = json!(tid);
            row["worker"] = json!(tid.to_string());
            row["state_before"] = json!(state);
            row["mapping_generation"] = json!(self.generation);
            if let Some(frames) = row.get_mut("stack").and_then(Value::as_array_mut) {
                for frame in frames {
                    frame["mapping_generation"] = json!(self.generation);
                }
            }
            self.images.resolve(&mut row);
            rows.push(row);
        }
        Ok(rows)
    }
}
