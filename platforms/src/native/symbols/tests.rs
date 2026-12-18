use super::*;
use crate::native::{Language, Sample, perf::parse_maps};
use serde_json::json;

pub(super) fn profile(sample_count: usize) -> Profile {
    Profile {
        schema: "pressure".into(),
        producer: "synthetic budget control".into(),
        language: Language::C,
        images: vec![],
        samples: vec![
            Sample {
                instruction_pointer: 1,
                producer_fields: json!({}),
                process_id: 1,
                timestamp: 0,
                thread_id: 1,
                cpu: None,
                weight: 1,
                weight_unit: "samples".into(),
                frames: vec![Frame {
                    address: 1,
                    alternate_addresses: vec![],
                    addresses_truncated: false,
                    image: None,
                    function: None,
                    reported_function: None,
                    inline_sites: vec![],
                    source: None,
                    resolution: "unresolved".into(),
                }],
            };
            sample_count
        ],
        aggregates: vec![],
        clock: None,
        ticks_per_second: 1_000_000_000,
        period: None,
        start: None,
        end: None,
        issues: vec![],
        metadata: json!({}),
    }
}

fn mapped() -> Profile {
    let mut profile = profile(3);
    profile.images = parse_maps("0-1000 r-xp 00000000 08:01 1 /fixture\n").unwrap();
    for (i, sample) in profile.samples[..2].iter_mut().enumerate() {
        let frame = &mut sample.frames[0];
        frame.image = Some(0);
        frame.reported_function = Some(format!("report {i}"));
        frame.inline_sites.push(InlineSite {
            function: Some(format!("inline {i}")),
            source: None,
        });
    }
    profile
}

#[test]
fn resolve_once_per_image_address_and_keep_each_frames_other_evidence() {
    for inline in [true, false] {
        let mut profile = mapped();
        let budget = SymbolBudget::new(&profile).unwrap();
        resolve_samples(
            &mut profile,
            budget,
            vec![0],
            if inline {
                |f| ResolverField::Inline(&f.inline_sites)
            } else {
                |f| ResolverField::Reported(&f.reported_function)
            },
            |_, frames| {
                assert_eq!(frames.len(), 1);
                frames[0].function = Some("resolved".into());
                frames[0].reported_function = None;
                frames[0].inline_sites.clear();
                Ok(())
            },
            |metadata, count| {
                metadata["resolved"] = count.into();
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(profile.metadata["resolved"], 1);
        assert_eq!(profile.samples[2].frames[0].function, None);
        for (i, sample) in profile.samples[..2].iter().enumerate() {
            let frame = &sample.frames[0];
            assert_eq!(frame.function.as_deref(), Some("resolved"));
            if inline {
                assert!(frame.inline_sites.is_empty());
                assert_eq!(frame.reported_function, Some(format!("report {i}")));
            } else {
                assert_eq!(frame.inline_sites[0].function, Some(format!("inline {i}")));
                assert!(frame.reported_function.is_none());
            }
        }
    }
}

#[test]
fn final_metadata_failure_publishes_no_symbol_updates() {
    let mut profile = mapped();
    let budget = SymbolBudget::new(&profile).unwrap();
    let before = serde_json::to_value(&profile).unwrap();
    let result = resolve_samples(
        &mut profile,
        budget,
        vec![0],
        |f| ResolverField::Inline(&f.inline_sites),
        |_, frames| {
            frames[0].function = Some("staged".into());
            Ok(())
        },
        |metadata, _| {
            metadata["status"] = "staged".into();
            Err(Error::invalid("description unavailable"))
        },
    );
    assert!(result.is_err());
    assert_eq!(serde_json::to_value(profile).unwrap(), before);
}
