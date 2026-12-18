use super::{elf_build_id, elf_virtual_address};
use crate::native::{Frame, Image, InlineSite, Profile, SourceLocation};
use crate::{
    process::{Error, ErrorKind, Result},
    tools,
};
use std::{path::Path, process::Command, time::Duration};

pub fn resolve_elf(
    image: &Image,
    debug: &Path,
    frames: &mut [Frame],
    temporary: &Path,
) -> Result<()> {
    if image.identity_kind != "elf_build_id" || image.identity.is_empty() {
        return Err(Error::new(
            ErrorKind::SymbolMismatch,
            "recorded image has no usable ELF build id",
        ));
    }
    let (actual, kind) = elf_build_id(debug)?;
    if actual != image.identity {
        return Err(Error::new(
            ErrorKind::SymbolMismatch,
            "ELF debug/build-id mismatch",
        ));
    }
    let indices: Vec<_> = frames
        .iter()
        .enumerate()
        .filter(|(_, frame)| {
            frame.address >= image.load_address
                && image.end_address.is_some_and(|end| frame.address <= end)
        })
        .map(|(i, _)| i)
        .collect();
    for chunk in indices.chunks(1024) {
        let mut command = Command::new("llvm-symbolizer");
        command
            .args(["--output-style=JSON", "--inlining", "--demangle", "--obj"])
            .arg(debug);
        for &index in chunk {
            let frame = &frames[index];
            let address = if kind == 2 {
                frame.address
            } else {
                let offset = frame
                    .address
                    .checked_sub(image.load_address)
                    .and_then(|n| n.checked_add(image.file_offset))
                    .ok_or_else(|| Error::invalid("ELF address conversion overflow"))?;
                if let Some(virtual_address) = image.mapped_virtual_address {
                    virtual_address
                        .checked_add(frame.address - image.load_address)
                        .ok_or_else(|| Error::invalid("elf mapped virtual address overflow"))?
                } else {
                    elf_virtual_address(debug, offset, None)?
                }
            };
            command.arg(format!("0x{address:x}"));
        }
        let output = tools::require_success(tools::run(
            &mut command,
            temporary,
            Duration::from_secs(10),
            4 * 1024 * 1024,
        )?)?;
        let result: serde_json::Value = serde_json::from_str(&output.stdout)
            .map_err(|e| Error::new(ErrorKind::UnsupportedFormat, e.to_string()))?;
        let values = match &result {
            serde_json::Value::Array(array) if array.len() == chunk.len() => {
                array.iter().collect::<Vec<_>>()
            }
            serde_json::Value::Object(_) if chunk.len() == 1 => vec![&result],
            _ => {
                return Err(Error::new(
                    ErrorKind::UnsupportedFormat,
                    "llvm-symbolizer result count differs from input",
                ));
            }
        };
        for (&index, value) in chunk.iter().zip(values) {
            let symbols = value
                .get("Symbol")
                .and_then(|v| v.as_array())
                .ok_or_else(|| {
                    Error::new(
                        ErrorKind::UnsupportedFormat,
                        "llvm-symbolizer JSON has no Symbol array",
                    )
                })?;
            let frame = &mut frames[index];
            let Some(symbol) = symbols.first() else {
                frame.resolution = "unresolved".into();
                continue;
            };
            frame.function = symbol
                .get("FunctionName")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty() && *s != "??")
                .map(str::to_string);
            frame.source = source_location(symbol);
            frame.inline_sites = symbols
                .iter()
                .skip(1)
                .map(|symbol| InlineSite {
                    function: symbol
                        .get("FunctionName")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty() && *s != "??")
                        .map(str::to_string),
                    source: source_location(symbol),
                })
                .collect();
            frame.resolution = if frame.source.is_some() {
                "matched_build"
            } else {
                "matched_build_no_source"
            }
            .into();
        }
    }
    Ok(())
}

pub fn resolve_elf_profile(profile: &mut Profile, debug: &Path, temporary: &Path) -> Result<()> {
    use super::{ResolverField, budget::SymbolBudget, resolve_samples};
    let budget = SymbolBudget::new(profile)?;
    let (identity, _) = elf_build_id(debug)?;
    let images: Vec<_> = profile
        .images
        .iter()
        .enumerate()
        .filter(|(_, image)| image.identity_kind == "elf_build_id" && image.identity == identity)
        .map(|(i, _)| i)
        .collect();
    if images.is_empty() {
        return Err(Error::new(
            ErrorKind::SymbolMismatch,
            "debug build id is absent from recorded images",
        ));
    }
    resolve_samples(
        profile,
        budget,
        images,
        |f| ResolverField::Inline(&f.inline_sites),
        |image, frames| resolve_elf(image, debug, frames, temporary),
        |metadata, _| {
            let version = tools::require_success(tools::run(
                Command::new("llvm-symbolizer").arg("--version"),
                temporary,
                Duration::from_secs(10),
                65536,
            )?)?;
            if metadata.is_null() {
                *metadata = serde_json::json!({});
            }
            let fields = metadata
                .as_object_mut()
                .ok_or_else(|| Error::invalid("native profile metadata must be an object"))?;
            fields.insert("symbolizer".into(), serde_json::json!({
                "version": version.stdout,
                "build_id": identity,
                "address_translation": "executable ELF PT_LOAD virtual address; captured mapping bases include host page alignment"
            }));
            Ok(())
        },
    )
}

fn source_location(symbol: &serde_json::Value) -> Option<SourceLocation> {
    let file = symbol.get("FileName")?.as_str()?;
    let line = u32::try_from(symbol.get("Line")?.as_u64()?).ok()?;
    if file.is_empty() || file == "??" || line == 0 {
        return None;
    }
    Some(SourceLocation {
        file: file.into(),
        line,
        column: symbol
            .get("Column")
            .and_then(|v| v.as_u64())
            .and_then(|v| u32::try_from(v).ok()),
    })
}
