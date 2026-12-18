use crate::native::{Image, Sample};
use crate::process::{Error, Result};
use std::collections::BTreeSet;

pub(super) fn bind_sample_images(
    sample: &mut Sample,
    target_pid: u32,
    images_valid_after: u64,
    images: &[Image],
    invalid_images: &BTreeSet<usize>,
) -> bool {
    if sample.process_id != target_pid || sample.timestamp < images_valid_after {
        for frame in &mut sample.frames {
            frame.image = None;
            if frame.resolution != "perf_context_marker" {
                frame.resolution = if sample.process_id != target_pid {
                    "sample process differs from target; no target image attribution"
                } else {
                    "sample precedes armed image snapshot; no image attribution"
                }
                .into();
            }
        }
        return sample.process_id == target_pid;
    }
    for frame in &mut sample.frames {
        if frame.resolution.starts_with("sample process differs")
            || frame
                .resolution
                .starts_with("sample precedes armed image snapshot")
        {
            frame.resolution = "unresolved".into();
        }
        frame.image = images.iter().enumerate().position(|(i, image)| {
            !invalid_images.contains(&i)
                && image.load_address <= frame.address
                && image.end_address.is_some_and(|end| frame.address <= end)
        });
    }
    true
}

pub(super) fn invalidate_mappings(
    images: &[Image],
    samples: &mut [Sample],
    invalid_images: &mut BTreeSet<usize>,
    address: u64,
    length: u64,
) -> Result<()> {
    let end = address
        .checked_add(length)
        .ok_or_else(|| Error::invalid("perf mapping range overflow"))?;
    for (i, image) in images.iter().enumerate() {
        if image.load_address < end && image.end_address.is_some_and(|old_end| address <= old_end) {
            invalid_images.insert(i);
        }
    }
    for old_sample in samples {
        for frame in &mut old_sample.frames {
            if frame.image.is_some_and(|i| invalid_images.contains(&i)) {
                frame.image = None;
                frame.resolution =
                    "mapping lifetime ambiguous; retained address without stale image attribution"
                        .into();
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::perf::{decode_sample, parse_maps};
    fn sample() -> Sample {
        let mut payload = vec![0; 56];
        payload[..8].copy_from_slice(&0x1234u64.to_ne_bytes());
        payload[8..12].copy_from_slice(&7u32.to_ne_bytes());
        payload[12..16].copy_from_slice(&9u32.to_ne_bytes());
        payload[40..48].copy_from_slice(&1u64.to_ne_bytes());
        payload[48..56].copy_from_slice(&0x1234u64.to_ne_bytes());
        decode_sample(&payload, 8).unwrap()
    }

    #[test]
    fn remapping_revokes_prior_and_future_samples_only_in_the_overlapping_image() {
        let images =
            parse_maps("1000-2000 r-xp 00000000 08:01 1 /a\n2000-3000 r-xp 00000000 08:01 2 /b\n")
                .unwrap();
        let mut invalid = BTreeSet::new();
        let mut before = sample();
        let mut neighbor = sample();
        neighbor.frames[0].address = 0x2000;
        for sample in [&mut before, &mut neighbor] {
            assert!(bind_sample_images(sample, 7, 0, &images, &invalid));
        }
        assert_eq!(before.frames[0].image, Some(0));
        let mut retained = [before, neighbor];
        invalidate_mappings(&images, &mut retained, &mut invalid, 0x1fff, 1).unwrap();
        assert_eq!(retained[0].frames[0].image, None);
        assert_eq!(retained[1].frames[0].image, Some(1));
        let mut later = sample();
        assert!(bind_sample_images(&mut later, 7, 0, &images, &invalid));
        assert_eq!(later.frames[0].image, None);
        assert!(invalidate_mappings(&images, &mut retained, &mut invalid, u64::MAX, 1).is_err());
        assert_eq!(retained[1].frames[0].image, Some(1));
    }

    #[test]
    fn foreign_process_samples_never_borrow_target_image_addresses() {
        let mut sample = sample();
        let images = parse_maps("1000-2000 r-xp 00000000 08:01 1 /fixture\n").unwrap();
        assert!(!bind_sample_images(
            &mut sample,
            8,
            0,
            &images,
            &BTreeSet::new()
        ));
        assert_eq!(sample.process_id, 7);
        assert_eq!(sample.instruction_pointer, 0x1234);
        assert_eq!(sample.frames[0].address, 0x1234);
        assert_eq!(sample.frames[0].image, None);
        assert!(sample.frames[0].resolution.contains("process"));
        assert!(bind_sample_images(
            &mut sample,
            7,
            0,
            &images,
            &BTreeSet::new()
        ));
        assert_eq!(sample.frames[0].image, Some(0));
        assert!(bind_sample_images(
            &mut sample,
            7,
            1,
            &images,
            &BTreeSet::new()
        ));
        assert_eq!(sample.frames[0].image, None);
        assert!(
            sample.frames[0]
                .resolution
                .contains("precedes armed image snapshot")
        );
        assert!(bind_sample_images(
            &mut sample,
            7,
            0,
            &images,
            &BTreeSet::from([0])
        ));
        assert_eq!(sample.frames[0].image, None);
    }
}
