//! a cache belongs to one resolver invocation with one fixed set of symbol
//! inputs. the image index identifies its verified build, architecture and
//! load mapping within that recording. never reuse it across recordings.
use crate::native::{
    Frame, Profile,
    symbols::budget::{SymbolBudget, encoded_size},
};
use std::collections::BTreeMap;

#[derive(Default)]
pub(super) struct Symbols {
    values: BTreeMap<(usize, u64), Frame>,
    bytes: usize,
}

fn fields(frame: &Frame) -> impl serde::Serialize + '_ {
    (
        &frame.function,
        &frame.reported_function,
        &frame.source,
        &frame.inline_sites,
        &frame.resolution,
    )
}

impl Symbols {
    pub(super) fn remember(&mut self, profile: &Profile) {
        for frame in profile.samples.iter().flat_map(|s| &s.frames) {
            let Some(id) = frame.image else { continue };
            if (frame.function.is_none() && frame.source.is_none())
                || profile.images.get(id).is_none_or(|i| i.identity.is_empty())
                || self.values.contains_key(&(id, frame.address))
            {
                continue;
            }
            let Ok(size) = encoded_size(frame) else {
                continue;
            };
            // bound the extra hot set, including map entries and owned fields.
            // each resolved window is already persisted in the sample file.
            let charge = 256 + size * 3;
            if self.bytes + charge > 4 << 20 {
                return;
            }
            self.bytes += charge;
            self.values.insert((id, frame.address), frame.clone());
        }
    }

    pub(super) fn reuse(&self, profile: &mut Profile) -> bool {
        let lookup = |f: &Frame| self.values.get(&(f.image?, f.address));
        let mapped = || {
            profile
                .samples
                .iter()
                .flat_map(|s| &s.frames)
                .filter(|f| f.image.is_some())
        };
        if self.values.is_empty()
            || mapped().next().is_none()
            || mapped().any(|f| lookup(f).is_none())
        {
            return false;
        }
        // take the normal resolver path on any miss or budget error, before
        // mutating a single frame. preserve raw alternatives and sample fields.
        let Ok(mut budget) = SymbolBudget::new(profile) else {
            return false;
        };
        for frame in mapped() {
            if budget
                .replace(&fields(frame), &fields(lookup(frame).unwrap()))
                .is_err()
            {
                return false;
            }
        }
        for frame in profile.samples.iter_mut().flat_map(|s| &mut s.frames) {
            if let Some(hit) = lookup(frame) {
                frame.function.clone_from(&hit.function);
                frame.reported_function.clone_from(&hit.reported_function);
                frame.source.clone_from(&hit.source);
                frame.inline_sites.clone_from(&hit.inline_sites);
                frame.resolution.clone_from(&hit.resolution);
            }
        }
        true
    }
}
