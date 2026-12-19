use super::{Frame, Image, Sample};
use crate::process::{Error, ErrorKind, Result};

pub const SAMPLE_TYPE: u64 = 1 | 2 | 4 | 32 | 128 | 256;
const PERF_CONTEXT_MAX: u64 = u64::MAX - 4095;

pub fn decode_sample(payload: &[u8], maximum_frames: usize) -> Result<Sample> {
    if payload.len() < 48 {
        return Err(Error::invalid("short perf sample"));
    }
    let u64_at =
        |offset| -> u64 { u64::from_ne_bytes(payload[offset..offset + 8].try_into().unwrap()) };
    let u32_at =
        |offset| -> u32 { u32::from_ne_bytes(payload[offset..offset + 4].try_into().unwrap()) };
    let count =
        usize::try_from(u64_at(40)).map_err(|_| Error::invalid("perf callchain count overflow"))?;
    if count > maximum_frames
        || count.checked_mul(8).and_then(|n| n.checked_add(48)) != Some(payload.len())
    {
        return Err(Error::new(
            ErrorKind::LimitExceeded,
            "perf callchain size exceeds configured layout or frame budget",
        ));
    }
    let frames = (0..count)
        .map(|i| {
            let address = u64_at(48 + i * 8);
            Frame {
                address,
                alternate_addresses: Vec::new(),
                addresses_truncated: false,
                image: None,
                function: None,
                reported_function: None,
                inline_sites: Vec::new(),
                source: None,
                resolution: if address >= PERF_CONTEXT_MAX {
                    "perf_context_marker".into()
                } else {
                    "unresolved".into()
                },
            }
        })
        .collect();
    Ok(Sample {
        instruction_pointer: u64_at(0),
        producer_fields: serde_json::json!({"sample_type":SAMPLE_TYPE,"reserved_cpu_field":u32_at(28)}),
        process_id: u32_at(8),
        thread_id: u32_at(12) as u64,
        timestamp: u64_at(16),
        cpu: Some(u32_at(24)),
        weight: u64_at(32),
        weight_unit: "cpu_clock_ns".into(),
        frames,
    })
}

pub fn parse_maps(text: &str) -> Result<Vec<Image>> {
    if text.len() > 16 * 1024 * 1024 {
        return Err(Error::new(
            ErrorKind::LimitExceeded,
            "process maps exceed 16 mib",
        ));
    }
    let mut result = Vec::new();
    for line in text.lines() {
        // proc maps aligns columns with spaces; split once after the first five fields.
        let words: Vec<_> = line.split_whitespace().take(5).collect();
        if words.len() != 5 {
            return Err(Error::invalid("short process map"));
        }
        let mut offset = 0;
        for _ in 0..5 {
            offset += line[offset..]
                .find(|c: char| !c.is_whitespace())
                .ok_or_else(|| Error::invalid("bad maps fields"))?;
            offset += line[offset..]
                .find(char::is_whitespace)
                .unwrap_or(line.len() - offset);
        }
        let path = line[offset..].trim_start();
        if !words[1].contains('x') || !path.starts_with('/') {
            continue;
        }
        let (start, end) = words[0]
            .split_once('-')
            .ok_or_else(|| Error::invalid("invalid map range"))?;
        let parse =
            |s: &str| u64::from_str_radix(s, 16).map_err(|_| Error::invalid("invalid map address"));
        let start = parse(start)?;
        let end = parse(end)?;
        if start >= end {
            return Err(Error::invalid("reversed process map"));
        }
        result.push(Image {
            path: path.into(),
            architecture: std::env::consts::ARCH.into(),
            identity_kind: "elf_build_id".into(),
            identity: String::new(),
            load_address: start,
            file_offset: parse(words[2])?,
            mapped_virtual_address: None,
            end_address: Some(end - 1),
        });
        if result.len() > 100_000 {
            return Err(Error::new(
                ErrorKind::LimitExceeded,
                "too many executable maps",
            ));
        }
    }
    Ok(result)
}

#[cfg(any(target_os = "linux", test))]
mod bindings;

// perf requires one metadata page followed by a power of two data pages.
// a cpu can have at most one running task, so all its producers share one ring.
#[cfg(any(target_os = "linux", test))]
fn data_pages(cpu_count: usize, page: usize) -> Result<usize> {
    const MAX_MAPPED_BYTES: usize = 128 * 1024 * 1024;
    let pages = MAX_MAPPED_BYTES / page / cpu_count;
    (0..=6)
        .rev()
        .map(|shift| 1 << shift)
        .find(|&data| data < pages)
        .ok_or_else(|| Error::new(ErrorKind::LimitExceeded, "perf rings exceed 128 mib"))
}

#[cfg(any(target_os = "linux", test))]
fn callchain_coverage(samples: &[Sample], stack_limit: usize) -> serde_json::Value {
    let mut empty = 0usize;
    let mut single = 0usize;
    let mut at_limit = 0usize;
    for sample in samples {
        let addresses = sample
            .frames
            .iter()
            .filter(|frame| frame.address < PERF_CONTEXT_MAX)
            .count();
        empty += usize::from(addresses == 0);
        single += usize::from(addresses == 1);
        at_limit += usize::from(addresses >= stack_limit);
    }
    serde_json::json!({
        "samples_without_addresses":empty,
        "samples_with_one_address":single,
        "samples_at_stack_limit":at_limit,
        "direct_callers_verified":false,
        "scope":"frame-pointer chains can omit callers even below the stack limit. adjacent addresses need not be direct calls."
    })
}

// a full ring can only report dropped records when a later write succeeds.
// PERF_FORMAT_LOST also counts that unreported tail. publish only the
// difference, so summing lifetime events never counts it twice.
#[cfg(any(target_os = "linux", test))]
fn reconcile_loss(
    metadata: &mut serde_json::Value,
    total: u64,
    already_staged: u64,
) -> Result<u64> {
    let events = metadata["lifetime_events"]
        .as_array_mut()
        .ok_or_else(|| Error::invalid("missing perf event list"))?;
    let inline = events
        .iter()
        .filter(|e| e["provider"] == "linux.perf.record.2")
        .try_fold(already_staged, |sum, e| {
            sum.checked_add(e["properties"]["lost"].as_u64()?)
        })
        .ok_or_else(|| Error::invalid("invalid perf loss count"))?;
    let missing = total.saturating_sub(inline);
    if missing > 0 {
        events.push(serde_json::json!({
            "provider":"linux.perf.read.lost",
            "timestamp":null,
            "properties":{"lost":missing}
        }));
    }
    metadata["lost_records"] = inline.max(total).into();
    Ok(missing)
}

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::PerfCollector;

pub fn decode_lifetime(kind: u32, payload: &[u8]) -> Result<serde_json::Value> {
    let u32_at = |offset: usize| -> Result<u32> {
        Ok(u32::from_ne_bytes(
            payload
                .get(offset..offset + 4)
                .ok_or_else(|| Error::invalid("short perf lifetime record"))?
                .try_into()
                .unwrap(),
        ))
    };
    let u64_at = |offset: usize| -> Result<u64> {
        Ok(u64::from_ne_bytes(
            payload
                .get(offset..offset + 8)
                .ok_or_else(|| Error::invalid("short perf lifetime record"))?
                .try_into()
                .unwrap(),
        ))
    };
    let name = |offset: usize| -> Result<String> {
        let bytes = payload
            .get(offset..)
            .ok_or_else(|| Error::invalid("short perf string"))?;
        let length = bytes
            .iter()
            .position(|&b| b == 0)
            .ok_or_else(|| Error::invalid("unterminated perf string"))?;
        std::str::from_utf8(&bytes[..length])
            .map(str::to_string)
            .map_err(|_| Error::new(ErrorKind::UnsupportedFormat, "non-utf8 perf pathname/name"))
    };
    let (timestamp, properties) = match kind {
        1 | 10 => {
            let mut fields = serde_json::json!({"pid":u32_at(0)?,"tid":u32_at(4)?,"address":u64_at(8)?,"length":u64_at(16)?,"file_offset":u64_at(24)?,"filename":name(if kind==1{32}else{64})?});
            if kind == 10 {
                fields["device_major"] = u32_at(32)?.into();
                fields["device_minor"] = u32_at(36)?.into();
                fields["inode"] = u64_at(40)?.into();
                fields["inode_generation"] = u64_at(48)?.into();
                fields["protection"] = u32_at(56)?.into();
                fields["mapping_flags"] = u32_at(60)?.into();
            }
            (serde_json::Value::Null, fields)
        }
        2 => (
            serde_json::Value::Null,
            serde_json::json!({"event_id":u64_at(0)?,"lost":u64_at(8)?}),
        ),
        13 => (
            serde_json::Value::Null,
            serde_json::json!({"lost":u64_at(0)?}),
        ),
        3 => (
            serde_json::Value::Null,
            serde_json::json!({"pid":u32_at(0)?,"tid":u32_at(4)?,"comm":name(8)?}),
        ),
        4 | 7 => (
            u64_at(16)?.into(),
            serde_json::json!({"pid":u32_at(0)?,"parent_pid":u32_at(4)?,"tid":u32_at(8)?,"parent_tid":u32_at(12)?}),
        ),
        _ => {
            return Err(Error::new(
                ErrorKind::UnsupportedFormat,
                "unknown perf lifetime record type",
            ));
        }
    };
    Ok(
        serde_json::json!({"provider":format!("linux.perf.record.{kind}"),"timestamp":timestamp,"properties":properties}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn callchain_coverage_excludes_context_markers_and_keeps_caller_uncertainty() {
        let samples = [0, 1, 2].map(|count| {
            let mut payload = vec![0; 40];
            payload.extend_from_slice(&(count + 1u64).to_ne_bytes());
            payload.extend_from_slice(&(u64::MAX - 511).to_ne_bytes());
            for address in 1..=count {
                payload.extend_from_slice(&address.to_ne_bytes());
            }
            decode_sample(&payload, 3).unwrap()
        });
        let report = callchain_coverage(&samples, 2);
        assert_eq!(report["samples_without_addresses"], 1);
        assert_eq!(report["samples_with_one_address"], 1);
        assert_eq!(report["samples_at_stack_limit"], 1);
        assert_eq!(report["direct_callers_verified"], false);
    }

    #[test]
    fn terminal_loss_counts_only_records_missing_from_inline_notifications() {
        let inline =
            decode_lifetime(2, &[42u64.to_ne_bytes(), 5u64.to_ne_bytes()].concat()).unwrap();
        let samples = decode_lifetime(13, &3u64.to_ne_bytes()).unwrap();
        assert_eq!(samples["properties"]["lost"], 3);
        assert!(decode_lifetime(13, &[0; 7]).is_err());
        for (counter, missing) in [(0, 0), (5, 0), (11, 6)] {
            let mut metadata = serde_json::json!({"lifetime_events":[inline,samples]});
            assert_eq!(reconcile_loss(&mut metadata, counter, 0).unwrap(), missing);
            assert_eq!(metadata["lost_records"], 5 + missing);
            // a streamed collector has already drained both lifetime events.
            // its tail must agree with the in-memory collector and never add
            // the separate lost-samples event to the lost-record counter.
            let mut staged = serde_json::json!({"lifetime_events":[]});
            assert_eq!(reconcile_loss(&mut staged, counter, 5).unwrap(), missing);
            assert_eq!(staged["lost_records"], metadata["lost_records"]);
            let events = metadata["lifetime_events"].as_array().unwrap();
            assert_eq!(events.len(), 2 + usize::from(missing > 0));
            assert_eq!(staged["lifetime_events"].as_array().unwrap(), &events[2..]);
            assert_eq!(
                events
                    .iter()
                    .map(|e| e["properties"]["lost"].as_u64().unwrap())
                    .sum::<u64>(),
                8 + missing
            );
        }
    }

    #[test]
    fn ring_budget_includes_one_metadata_page_per_cpu() {
        assert_eq!(data_pages(14, 4096).unwrap(), 64);
        assert_eq!(data_pages(512, 4096).unwrap(), 32);
        assert_eq!(data_pages(1024, 65536).unwrap(), 1);
        assert_eq!(
            data_pages(1025, 65536).unwrap_err().kind,
            ErrorKind::LimitExceeded
        );
    }
}
