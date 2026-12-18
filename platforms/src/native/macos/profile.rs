use super::{index::index_for, resolve_atos};
use crate::native::{Image, Profile};
use crate::{
    native::{
        InlineSite,
        symbols::budget::{SymbolBudget, encoded_size},
    },
    process::{Error, ErrorKind, Result},
};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

fn debug_file(binary: &Path) -> Result<Option<PathBuf>> {
    let name = binary
        .file_name()
        .ok_or_else(|| Error::invalid("missing Mach-O filename"))?;
    let mut bundle = binary.as_os_str().to_owned();
    bundle.push(".dSYM");
    let path = PathBuf::from(bundle)
        .join("Contents/Resources/DWARF")
        .join(name);
    Ok(path.try_exists()?.then_some(path))
}

#[derive(Default)]
struct Lookup {
    count: usize,
    bytes: usize,
    primary: Option<InlineSite>,
    inline: Vec<InlineSite>,
    resolution: &'static str,
}

impl Lookup {
    fn resolve(
        &mut self,
        sites: Vec<InlineSite>,
        method: &str,
        budget: &mut SymbolBudget,
    ) -> Result<()> {
        let mut sites = sites.into_iter();
        let primary = sites.next().unwrap_or(InlineSite {
            function: None,
            source: None,
        });
        self.resolution = if primary.source.is_some() {
            "matched_build"
        } else if primary.function.is_none() {
            "unresolved"
        } else if method == "mach-o nlist nearest" {
            "matched_build_nearest_symbol"
        } else {
            "matched_build_no_source"
        };
        self.inline = sites.collect();
        budget.replace_repeated(
            self.bytes,
            &(
                &primary.function,
                &primary.source,
                &self.inline,
                self.resolution,
            ),
            self.count,
        )?;
        self.primary = Some(primary);
        Ok(())
    }
}

fn executable<'a>(
    images: &'a [Image],
    binary: &Path,
    canonical: &Path,
) -> Result<(usize, &'a Image)> {
    images
        .iter()
        .enumerate()
        .find(|(_, image)| {
            image.identity_kind == "mach_uuid" && (image.path == binary || image.path == canonical)
        })
        .ok_or_else(|| {
            Error::new(
                ErrorKind::SymbolMismatch,
                "executable Mach-O mapping absent from profile",
            )
        })
}

/// Resolve sampled PCs in the main executable only. Validate the entire
/// expansion before replacing any frame in the recorded profile.
pub fn resolve_mach_profile(profile: &mut Profile, binary: &Path, temporary: &Path) -> Result<()> {
    let canonical = binary.canonicalize()?;
    let (id, image) = executable(&profile.images, binary, &canonical)?;
    let mut budget = SymbolBudget::new(profile)?;
    let mut rows = BTreeMap::<u64, Lookup>::new();
    for frame in profile
        .samples
        .iter()
        .flat_map(|s| &s.frames)
        .filter(|f| f.image == Some(id))
    {
        if frame.address < image.load_address
            || image.end_address.is_none_or(|end| frame.address > end)
        {
            return Err(Error::invalid("frame outside recorded Mach-O mapping"));
        }
        let row = rows.entry(frame.address).or_default();
        row.count += 1;
        row.bytes += encoded_size(&(
            &frame.function,
            &frame.source,
            &frame.inline_sites,
            &frame.resolution,
        ))?;
    }
    if rows.is_empty() {
        return Err(Error::new(
            ErrorKind::CollectorFailure,
            "no samples in the expected Mach-O image",
        ));
    }
    let debug = match debug_file(binary)? {
        None if binary != canonical => debug_file(&canonical)?,
        adjacent => adjacent,
    };
    let method = match index_for(binary, debug.as_deref(), image) {
        Ok(index) => {
            let index = index
                .lock()
                .map_err(|_| Error::new(ErrorKind::CollectorFailure, "Mach-O resolver failed"))?;
            for (pc, row) in &mut rows {
                row.resolve(
                    index.lookup(*pc - image.load_address)?,
                    index.method(),
                    &mut budget,
                )?;
            }
            index.method()
        }
        Err(error) if error.kind == ErrorKind::UnsupportedFormat => {
            let pcs: Vec<_> = rows.keys().copied().collect();
            for batch in pcs.chunks(4096) {
                let sites = resolve_atos(
                    image,
                    binary,
                    debug.as_deref().unwrap_or(binary),
                    batch,
                    temporary,
                )?;
                for (pc, site) in batch.iter().zip(sites) {
                    rows.get_mut(pc)
                        .unwrap()
                        .resolve(vec![site], "atos", &mut budget)?;
                }
            }
            "atos"
        }
        Err(error) => return Err(error),
    };
    let mut metadata = profile.metadata.clone();
    if metadata.is_null() {
        metadata = serde_json::json!({});
    }
    let symbolizer = serde_json::json!({
        "method": method,
        "uuid": image.identity,
        "architecture": image.architecture,
        "unique_addresses": rows.len(),
        "address_translation": "runtime __TEXT offset to Mach-O virtual address"
    });
    metadata
        .as_object_mut()
        .ok_or_else(|| Error::invalid("native profile metadata must be an object"))?
        .insert("symbolizer".into(), symbolizer);
    budget.replace(&profile.metadata, &metadata)?;
    for frame in profile
        .samples
        .iter_mut()
        .flat_map(|s| &mut s.frames)
        .filter(|f| f.image == Some(id))
    {
        let row = &rows[&frame.address];
        let primary = row.primary.as_ref().unwrap();
        frame.function.clone_from(&primary.function);
        frame.source.clone_from(&primary.source);
        frame.inline_sites.clone_from(&row.inline);
        frame.resolution = row.resolution.into();
    }
    profile.metadata = metadata;
    Ok(())
}
