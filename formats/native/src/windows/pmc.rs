// PMC counters in an ETL are snapshots of the processor on which a
// context switch was recorded. Neither thread owns the cumulative total.
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

fn counts(data: &[u8]) -> Result<Value> {
    ensure!(
        (8..=512).contains(&data.len()) && data.len().is_multiple_of(8),
        "invalid ETW PMC vector length"
    );
    Ok(json!(
        data.chunks_exact(8)
            .map(|word| u64::from_le_bytes(word.try_into().unwrap()))
            .collect::<Vec<_>>()
    ))
}

#[cfg(windows)]
pub(super) fn extension(
    event: &windows_sys::Win32::System::Diagnostics::Etw::EVENT_RECORD,
) -> Result<Option<Value>> {
    use windows_sys::Win32::System::Diagnostics::Etw::EVENT_HEADER_EXT_TYPE_PMC_COUNTERS;
    let len = usize::from(event.ExtendedDataCount);
    if len == 0 {
        return Ok(None);
    }
    ensure!(
        !event.ExtendedData.is_null() && len <= 256,
        "invalid ETW extended data"
    );
    // ProcessTrace owns the descriptors and their payloads for this
    // callback. Copy scalars before returning. No alignment assumption on
    // the payload or dereferencing a pointer from the event's UserData.
    let items = unsafe { std::slice::from_raw_parts(event.ExtendedData, len) };
    let mut vectors = items
        .iter()
        .filter(|entry| u32::from(entry.ExtType) == EVENT_HEADER_EXT_TYPE_PMC_COUNTERS);
    let Some(entry) = vectors.next() else {
        return Ok(None);
    };
    ensure!(vectors.next().is_none(), "multiple ETW PMC vectors");
    let ptr = usize::try_from(entry.DataPtr)?;
    let size = usize::from(entry.DataSize);
    ensure!(
        ptr != 0 && size <= 512 && ptr.checked_add(size).is_some(),
        "invalid ETW PMC payload"
    );
    counts(unsafe { std::slice::from_raw_parts(ptr as *const u8, size) }).map(Some)
}

pub(super) fn project(
    rows: &mut Vec<Value>,
    report: &mut Value,
    group: &Value,
    mut budget: usize,
) -> Result<()> {
    let selected = group["source_ids"].as_array();
    let mut missing = 0;
    let mut invalid = 0;
    let mut delivered = 0;
    let mut switches = 0;
    let len = rows.len();
    for i in 0..len {
        let index = rows.len();
        let switch = &mut rows[i];
        if switch["kind"] != "windows.etw.switch" {
            continue;
        }
        let active = selected.is_some()
            && group["armed_qpc"]
                .as_u64()
                .is_some_and(|arm| switch["qpc"].as_u64().is_some_and(|t| t > arm));
        switches += usize::from(active);
        if switch["pmc_error"].is_string() {
            invalid += 1;
            continue;
        }
        let Some(values) = switch.as_object_mut().unwrap().remove("pmc_counts") else {
            if active {
                missing += 1;
                switch["pmc_error"] = json!("missing PMC vector after arming");
            }
            continue;
        };
        let mut row = json!({"kind":"windows.etw.pmc","name":"CSwitch counters","scope":"logical_processor",
            "mode":"counting","switch_record":i,"record_index":index,"counter":["CSwitch",switch["cpu"]],"raw_counts":values,
            "reported_width":64,"scaled":false,"quantity":"cumulative","unit":"count"});
        for key in [
            "cpu",
            "qpc",
            "clock",
            "event_number",
            "time_ns",
            "source_ns",
            "alignment_uncertainty_ns",
            "outside_recording",
        ] {
            if let Some(value) = switch.get(key) {
                row[key] = value.clone();
            }
        }
        if let Some(ids) = selected.filter(|_| active) {
            if values.as_array().is_some_and(|v| v.len() == ids.len()) {
                row["mapping"] = json!("requested source order, no IDs in the vector");
                row["requested_sources"] = json!(ids);
                delivered += 1;
            } else {
                row["pmc_error"] = json!("vector length differs from the requested group");
                invalid += 1;
            }
        } else {
            row["mapping"] = json!("unknown, no active group binding");
        }
        budget = budget
            .checked_sub(serde_json::to_vec(&row)?.len())
            .context("ETL PMC expansion exceeds limit")?;
        rows.push(row);
    }
    if selected.is_some() || rows.len() != len || invalid > 0 {
        let incomplete = invalid > 0 || missing > 0 || (selected.is_some() && delivered == 0);
        report["pmc"] = json!({"scope":"logical_processor","vectors":rows.len()-len,
            "switches_after_arming":switches,"matching_width":delivered,"missing":missing,"invalid":invalid,
            "incomplete":incomplete,"trace_loss":report["lost"]});
        if incomplete {
            report["lost"] = json!(true);
        }
    }
    Ok(())
}

#[test]
fn vectors_preserve_unsigned_width_and_reject_misaligned_or_unbounded_data() {
    assert_eq!(counts(&[255; 8]).unwrap(), json!([u64::MAX]));
    for invalid in [&[][..], &[0; 9], &[0; 520]] {
        assert!(counts(invalid).is_err());
    }
}
