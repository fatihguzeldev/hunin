use super::{images::Snapshot, stacks};
use crate::native::{Frame, Image, Language, Profile};
use crate::process::{Error, ErrorKind, Result};
use std::{collections::BTreeMap, path::Path};

pub(in crate::native) fn new(
    path: &Path,
    language: Language,
    images: Vec<Image>,
    frequency: u64,
) -> Profile {
    Profile {
        schema: "windows.etw.sampled-profile.stackwalk.v2".into(),
        producer: "etw".into(),
        language,
        images,
        samples: Vec::new(),
        aggregates: Vec::new(),
        clock: Some(format!("windows.etl.qpc:{}", path.display())),
        ticks_per_second: frequency,
        period: None,
        start: None,
        end: None,
        issues: Vec::new(),
        metadata: serde_json::json!({"timestamp_unit":"qpc_ticks","qpc_frequency":frequency}),
    }
}

pub(in crate::native) fn finish(
    mut profile: Profile,
    mut stacks: stacks::Index,
    snapshot: Snapshot,
    loss: bool,
) -> Result<Profile> {
    let before = profile.samples.len();
    profile
        .samples
        .retain(|s| s.timestamp < snapshot.process_end);
    if before != profile.samples.len() {
        profile
            .issues
            .push("samples at or after process exit or pid reuse excluded".into());
    }
    profile.metadata["image_binding"] = if loss {
        "unbound after session-wide loss or incomplete recording"
    } else {
        "initial mapping after snapshot until first overlapping image load or unload, excluding equal QPC ticks"
    }.into();
    let mut multiplicity = BTreeMap::new();
    for sample in &profile.samples {
        *multiplicity
            .entry((sample.timestamp, sample.thread_id as u32))
            .or_insert(0usize) += 1;
    }
    let mut missing = 0;
    let mut kernel_only = 0;
    for sample in &mut profile.samples {
        let key = (sample.timestamp, sample.thread_id as u32);
        let unique = multiplicity[&key] == 1;
        let allow_split = unique && !loss && sample.producer_fields["pointer_width"] == 8;
        let walk = stacks
            .take(key, sample.instruction_pointer, allow_split)
            .filter(|_| unique);
        let addresses = if let Some((addresses, boundary)) = walk {
            if boundary != 0 {
                sample.producer_fields["user_fragment_start"] = boundary.into();
            } else if stacks::kernel_only(&addresses) {
                kernel_only += 1;
                sample.producer_fields["kernel_fragment_only"] = true.into();
            }
            addresses
        } else {
            missing += 1;
            vec![sample.instruction_pointer]
        };
        for address in addresses {
            sample.frames.push(Frame {
                address,
                alternate_addresses: Vec::new(),
                addresses_truncated: false,
                image: if loss {
                    None
                } else {
                    snapshot.at(address, sample.timestamp)
                },
                function: None,
                reported_function: None,
                inline_sites: Vec::new(),
                source: None,
                resolution: "unresolved; source lookup requires a matching pe/pdb identity".into(),
            });
        }
    }
    profile.start = profile.samples.iter().map(|s| s.timestamp).min();
    profile.end = profile.samples.iter().map(|s| s.timestamp).max();
    let ambiguous_samples = multiplicity.values().filter(|&&count| count > 1).count();
    profile.metadata["ambiguous_sample_keys"] = ambiguous_samples.into();
    profile.metadata["ambiguous_stackwalk_count"] = stacks.ambiguous.into();
    profile.metadata["kernel_only_stackwalk_count"] = kernel_only.into();
    profile.metadata["joined_stackwalk_count"] = stacks.joined.into();
    profile.metadata["unmatched_stackwalk_count"] = stacks.unmatched().into();
    profile.metadata["missing_stackwalk_count"] = missing.into();
    if missing > 0 {
        profile.issues.push(format!("{missing} samples have missing or ambiguous stackwalks and retain only the sampled instruction"));
    }
    if profile.samples.is_empty() {
        return Err(Error::new(
            ErrorKind::CollectorFailure,
            "etl has no target sampled-profile events",
        ));
    }
    Ok(profile)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::{Sample, etw::StackEvent};

    fn recording(loss: bool) -> Profile {
        let image = Image {
            path: "app.exe".into(),
            architecture: "x86_64".into(),
            identity_kind: "test".into(),
            identity: "sampled".into(),
            load_address: 0x10000,
            end_address: Some(0x1ffff),
            file_offset: 0,
            mapped_virtual_address: None,
        };
        let mut profile = new(Path::new("app.etl"), Language::Cpp, vec![image], 10_000_000);
        let mut snapshot = Snapshot::new(&profile.images, 10);
        snapshot.process_end = 15;
        for timestamp in [11, 12, 12, 15] {
            profile.samples.push(Sample {
                instruction_pointer: 0x10020,
                producer_fields: serde_json::json!({"pointer_width":8}),
                process_id: 4,
                timestamp,
                thread_id: 7,
                cpu: None,
                weight: 1,
                weight_unit: "sample".into(),
                frames: vec![],
            });
        }
        let mut index = stacks::Index::default();
        for timestamp in [11, 12, 15] {
            index.insert(
                StackEvent {
                    timestamp,
                    process_id: 4,
                    thread_id: 7,
                    addresses: vec![0x10020, 0x10044],
                },
                8,
            );
        }
        finish(profile, index, snapshot, loss).unwrap()
    }

    #[test]
    fn exclude_reused_process_and_keep_only_the_ip_on_duplicate_sample_keys() {
        let profile = recording(false);
        assert_eq!(profile.samples.len(), 3);
        assert_eq!((profile.start, profile.end), (Some(11), Some(12)));
        assert_eq!(profile.samples[0].frames[1].image, Some(0));
        assert_eq!(profile.samples[0].frames[1].address, 0x10044);
        for sample in &profile.samples[1..] {
            assert_eq!(sample.frames.len(), 1);
            assert_eq!(sample.frames[0].address, 0x10020);
        }
        assert_eq!(profile.metadata["ambiguous_sample_keys"], 1);
        assert_eq!(profile.metadata["missing_stackwalk_count"], 2);
        assert_eq!(profile.metadata["unmatched_stackwalk_count"], 1);
    }

    #[test]
    fn trace_loss_keeps_raw_addresses_but_disables_image_binding() {
        let profile = recording(true);
        assert_eq!(profile.samples[0].frames[1].address, 0x10044);
        assert!(
            profile
                .samples
                .iter()
                .flat_map(|s| &s.frames)
                .all(|f| f.image.is_none())
        );
    }
}
