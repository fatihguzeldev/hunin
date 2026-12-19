use super::{images::Snapshot, stacks};
use crate::native::{Frame, Image, Language, Profile, Recording, Writer};
use crate::process::{Error, ErrorKind, Result};
use std::path::Path;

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
    join: super::spill::Join,
    snapshot: Snapshot,
    loss: bool,
    mut writer: Writer,
    stop: Option<&std::sync::atomic::AtomicBool>,
) -> Result<Recording> {
    profile.metadata["image_binding"] = if loss {
        "unbound after session-wide loss or incomplete recording"
    } else {
        "initial mapping after snapshot until first overlapping image load or unload, excluding equal QPC ticks"
    }.into();
    let mut missing = 0;
    let mut kernel_only = 0;
    let mut joined = 0;
    let counts = join.visit(snapshot.process_end, |mut sample, unique, mut stacks| {
        crate::native::check_cancelled(stop)?;
        let key = (sample.timestamp, sample.thread_id as u32);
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
        joined += stacks.joined;
        profile.start = Some(profile.start.unwrap_or(u64::MAX).min(sample.timestamp));
        profile.end = Some(profile.end.unwrap_or_default().max(sample.timestamp));
        writer.push(&mut profile, sample, false)
    })?;
    if counts.excluded {
        profile
            .issues
            .push("samples at or after process exit or pid reuse excluded".into());
    }
    profile.metadata["ambiguous_sample_keys"] = counts.duplicate.into();
    profile.metadata["ambiguous_stackwalk_count"] = (counts.ambiguous - joined).into();
    profile.metadata["kernel_only_stackwalk_count"] = kernel_only.into();
    profile.metadata["joined_stackwalk_count"] = joined.into();
    profile.metadata["unmatched_stackwalk_count"] = counts.unmatched.into();
    profile.metadata["missing_stackwalk_count"] = missing.into();
    if missing > 0 {
        profile.issues.push(format!("{missing} samples have missing or ambiguous stackwalks and retain only the sampled instruction"));
    }
    if profile.start.is_none() {
        return Err(Error::new(
            ErrorKind::CollectorFailure,
            "etl has no target sampled-profile events",
        ));
    }
    writer.finish(profile)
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
        let profile = new(Path::new("app.etl"), Language::Cpp, vec![image], 10_000_000);
        let mut snapshot = Snapshot::new(&profile.images, 10);
        snapshot.process_end = 15;
        let area = tempfile::tempdir().unwrap();
        let join = super::super::spill::Join::new(area.path()).unwrap();
        for timestamp in [11, 12, 12, 15] {
            join.sample(&Sample {
                instruction_pointer: 0x10020,
                producer_fields: serde_json::json!({"pointer_width":8}),
                process_id: 4,
                timestamp,
                thread_id: 7,
                cpu: None,
                weight: 1,
                weight_unit: "sample".into(),
                frames: vec![],
            })
            .unwrap();
        }
        for timestamp in [11, 12, 15] {
            join.insert(
                &StackEvent {
                    timestamp,
                    process_id: 4,
                    thread_id: 7,
                    addresses: vec![0x10020, 0x10044],
                },
                8,
            )
            .unwrap();
        }
        finish(
            profile,
            join,
            snapshot,
            loss,
            Writer::new(area.path()),
            None,
        )
        .unwrap()
        .into_profile()
        .unwrap()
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
