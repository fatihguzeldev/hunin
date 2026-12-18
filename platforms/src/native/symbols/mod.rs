pub(super) mod budget;
mod elf;
mod llvm;
mod pe;
#[cfg(test)]
mod tests;

pub use elf::elf_build_id;
pub(super) use elf::elf_virtual_address;
pub use llvm::{resolve_elf, resolve_elf_profile};
pub use pe::pe_pdb_identity;

use super::{Frame, Image, InlineSite, Profile};
use crate::process::{Error, Result};
use budget::{SymbolBudget, encoded_size};
use std::collections::BTreeMap;

// Both resolvers replace function, source and resolution. Only charge and
// publish the additional field that this resolver actually owns.
#[derive(serde::Serialize)]
#[serde(untagged)]
pub(super) enum ResolverField<'a> {
    Inline(&'a [InlineSite]),
    #[cfg(any(windows, test))]
    Reported(&'a Option<String>),
}

fn fields<'a>(
    frame: &'a Frame,
    extra: fn(&Frame) -> ResolverField<'_>,
) -> impl serde::Serialize + 'a {
    (
        &frame.function,
        &frame.source,
        &frame.resolution,
        extra(frame),
    )
}

pub(super) fn resolve_samples(
    profile: &mut Profile,
    mut budget: SymbolBudget,
    images: Vec<usize>,
    extra: fn(&Frame) -> ResolverField<'_>,
    mut resolve: impl FnMut(&Image, &mut [Frame]) -> Result<()>,
    describe: impl FnOnce(&mut serde_json::Value, usize) -> Result<()>,
) -> Result<()> {
    let mut updates = BTreeMap::new();
    for index in images {
        let mut unique = BTreeMap::new();
        for frame in profile
            .samples
            .iter()
            .flat_map(|s| &s.frames)
            .filter(|f| f.image == Some(index))
        {
            let bytes = encoded_size(&fields(frame, extra))?;
            let (_, count, original_bytes) = unique
                .entry(frame.address)
                .or_insert((frame, 0usize, 0usize));
            *count += 1;
            *original_bytes = original_bytes
                .checked_add(bytes)
                .ok_or_else(|| Error::invalid("symbol size overflow"))?;
        }
        let unique: Vec<_> = unique.into_iter().collect();
        for chunk in unique.chunks(1024) {
            let mut frames: Vec<_> = chunk
                .iter()
                .map(|(_, (frame, _, _))| (*frame).clone())
                .collect();
            resolve(&profile.images[index], &mut frames)?;
            for ((address, (_, repetitions, old_bytes)), frame) in chunk.iter().zip(frames) {
                budget.replace_repeated(*old_bytes, &fields(&frame, extra), *repetitions)?;
                updates.insert((index, *address), frame);
            }
        }
    }
    let mut metadata = profile.metadata.clone();
    describe(&mut metadata, updates.len())?;
    budget.replace(&profile.metadata, &metadata)?;

    for frame in profile.samples.iter_mut().flat_map(|s| &mut s.frames) {
        if let Some(symbol) = frame
            .image
            .and_then(|image| updates.get(&(image, frame.address)))
        {
            frame.function = symbol.function.clone();
            frame.source = symbol.source.clone();
            frame.resolution = symbol.resolution.clone();
            match extra(symbol) {
                ResolverField::Inline(sites) => frame.inline_sites = sites.to_vec(),
                #[cfg(any(windows, test))]
                ResolverField::Reported(name) => frame.reported_function = name.clone(),
            }
        }
    }
    profile.metadata = metadata;
    Ok(())
}
