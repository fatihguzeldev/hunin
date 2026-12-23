// Resolve only explicitly bound binaries. A reported address, dylib name or
// debug reference is never authority to read another file from disk.
mod channel;

use crate::platforms::{Instance, sample, walk::Walker};
use anyhow::{Context, Result, ensure};
use hunin_native_formats::dwarf::{self, Symbols, macho};
use object::{
    Architecture, FileKind, Object, ObjectSection, ObjectSegment,
    macho::{MH_BUNDLE, MH_DSYM, MH_DYLIB, MH_EXECUTE},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{ops::Range, process::Command};

fn bytes(input: &Value, available: &mut u64) -> Result<Vec<u8>> {
    let path = input["path"].as_str().context("missing Mach-O input")?;
    let (bytes, truncated) = crate::stream::original(path.as_ref(), *available)?;
    *available -= bytes.len() as u64;
    ensure!(!truncated, "Mach-O input size limit");
    ensure!(
        input["sha256"] == format!("{:x}", Sha256::digest(&bytes)),
        "Mach-O input changed"
    );
    Ok(bytes)
}

fn architecture() -> Architecture {
    if cfg!(target_arch = "aarch64") {
        Architecture::Aarch64
    } else {
        Architecture::X86_64
    }
}

fn native(images: Vec<macho::Slice<'_>>) -> Result<macho::Slice<'_>> {
    images
        .into_iter()
        .find(|s| s.arch == architecture())
        .context("no matching Mach-O architecture")
}

fn executable(bytes: &[u8]) -> Result<macho::Slice<'_>> {
    let images = macho::slices(bytes)?;
    // The loader decides which slice runs. Every possible selection must
    // enter the preparation gate, even if we cannot unwind that selection.
    for image in &images {
        let file = object::File::parse(image.bytes)?;
        ensure!(
            image.filetype == MH_EXECUTE
                && matches!(image.arch, Architecture::Aarch64 | Architecture::X86_64)
                && file.is_little_endian()
                && file
                    .section_by_name("__hunin_unwind")
                    .and_then(|s| s.data().ok())
                    == Some(b"hunin-unwind-v1\0"),
            "every executable slice needs the macos-unwind helper"
        );
    }
    native(images)
}

// Only selected regular inputs are candidates. An extensionless framework
// binary or plugin can be a dylib or MH_BUNDLE. Ignore data and scripts.
fn candidate(path: &str) -> bool {
    if [".dylib", ".so", ".node", ".bundle"]
        .iter()
        .any(|ext| path.ends_with(ext))
    {
        return true;
    }
    let Ok((start, _)) = crate::stream::original(path.as_ref(), 16) else {
        return false;
    };
    if start.len() < 16 {
        return false;
    }
    match FileKind::parse(&*start) {
        Ok(FileKind::MachO64) => matches!(
            u32::from_le_bytes(start[12..16].try_into().unwrap()),
            MH_DYLIB | MH_BUNDLE
        ),
        // Java class files share CAFEBABE but not a valid slice count.
        Ok(FileKind::MachOFat32 | FileKind::MachOFat64) => {
            (1..=8).contains(&u32::from_be_bytes(start[4..8].try_into().unwrap()))
        }
        _ => false,
    }
}

pub(crate) fn linked(program: &Value) -> bool {
    let Ok(bytes) = bytes(program, &mut (64 << 20)) else {
        return false;
    };
    executable(&bytes).is_ok()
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
    fn load(input: &Value, limit: &mut u64, main: bool) -> Result<Option<Self>> {
        let bytes = bytes(input, limit)?;
        let slice = if main {
            executable(&bytes)?
        } else {
            let images = macho::image_slices(&bytes)?;
            if images.is_empty() {
                return Ok(None);
            }
            let slice = native(images)?;
            ensure!(
                matches!(slice.filetype, MH_DYLIB | MH_BUNDLE),
                "expected Mach-O library or bundle"
            );
            slice
        };
        let file = object::File::parse(slice.bytes)?;
        let id = slice.uuid;
        let text = file
            .segments()
            .find(|s| s.name().ok().flatten() == Some("__TEXT"))
            .context("missing __TEXT")?;
        let (text, size) = (text.address(), text.size());
        text.checked_add(size).context("invalid __TEXT range")?;
        let symbols = slice.symbols()?;
        let bytes = if symbols.slice.is_some() {
            slice.bytes.to_vec()
        } else {
            bytes
        };
        Ok(Some(Self {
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
        }))
    }

    fn resolve(&self, frame: &mut Value, pc: u64) {
        let address = self.text + (pc - self.mapped.start);
        frame["image"] = json!(self.path);
        frame["build"] = json!(self.symbols.build);
        frame["arch"] = json!(self.symbols.arch);
        frame["image_sha256"] = json!(self.symbols.sha256);
        if let Some(slice) = &self.symbols.slice {
            frame["image_slice"] = slice.clone();
        }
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
        set.files.push(
            Image::load(&binding["program"], &mut remaining, true)?
                .context("missing executable image")?,
        );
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
                    || !(debug || candidate(path))
                {
                    continue;
                }
                let result = (|| -> Result<()> {
                    if debug {
                        let bytes = bytes(input, &mut debug_budget)?;
                        let slice = native(macho::slices(&bytes)?)?;
                        ensure!(slice.filetype == MH_DSYM, "expected Mach-O dSYM");
                        let symbols = slice.symbols()?;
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
                        let Some(file) = Image::load(input, &mut remaining, false)? else {
                            return Ok(());
                        };
                        ensure!(set.files.len() < 64, "Mach-O image count limit");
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

    fn verify_image(&self, root: &Instance) -> Result<()> {
        let id: String = self.images.files[0]
            .id
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        ensure!(
            root.image_id.as_ref() == Some(&id),
            "running executable UUID mismatch"
        );
        Ok(())
    }

    pub fn ready(&self, root: &Instance, notice: &str) -> Result<()> {
        ensure!(notice == "macos.unwind", "invalid stack helper readiness");
        self.channel.verify_owner(root.pid)?;
        let current = sample(root.pid)?.instance;
        root.verify(&current)?;
        self.verify_image(&current)
    }

    pub fn read(&mut self, root: &Instance) -> Result<Vec<Value>> {
        self.verify_image(root)?;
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
