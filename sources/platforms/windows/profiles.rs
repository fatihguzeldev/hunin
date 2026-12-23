// Variable-length PROFILE_SOURCE_INFO records returned by the host. A
// source number identifies a candidate, not an enabled or measured event.
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

fn decode(mut bytes: &[u8]) -> Result<Vec<Value>> {
    let mut rows = Vec::new();
    while !bytes.is_empty() {
        ensure!(
            bytes.len() >= 26 && rows.len() < 4096,
            "invalid profile source list"
        );
        let field = |offset| u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap());
        let next = field(0) as usize;
        let length = if next == 0 { bytes.len() } else { next };
        ensure!(
            length >= 26 && length <= bytes.len() && (next == 0 || next < bytes.len()),
            "invalid profile source offset"
        );
        let units = bytes[24..length]
            .chunks_exact(2)
            .map(|b| u16::from_le_bytes([b[0], b[1]]))
            .collect::<Vec<_>>();
        let end = units
            .iter()
            .position(|&c| c == 0)
            .context("unterminated profile source")?;
        rows.push(
            json!({"source":field(4),"min_interval":field(8),"max_interval":field(12),
            "description":String::from_utf16(&units[..end])?}),
        );
        bytes = &bytes[length..];
    }
    Ok(rows)
}

#[cfg(windows)]
pub(crate) fn discover() -> Value {
    use windows_sys::Win32::System::Diagnostics::Etw::{
        CONTROLTRACE_HANDLE, PROFILE_SOURCE_INFO, TraceMaxPmcCounterQuery,
        TraceProfileSourceListInfo, TraceQueryInformation,
    };
    const _: () = assert!(std::mem::offset_of!(PROFILE_SOURCE_INFO, Description) == 24);
    let mut out = json!({"provider":"TraceQueryInformation","scope":"system","session_started":false,
        "events":super::counters::events(),
        "etw_pmcs":{"source":"windows.etw","trigger":"CSwitch","scope":"logical_processor",
            "selection":"ordered array of distinct source numbers, up to 64 and the reported session limit",
            "effect":"program counters on this system logger only. no global sampling interval changes"},
        "meaning":"reported profile sources and sampling intervals. Availability to this target is untested"});
    let mut count = 0u32;
    let mut used = 0;
    let result = unsafe {
        TraceQueryInformation(
            CONTROLTRACE_HANDLE::default(),
            TraceMaxPmcCounterQuery,
            std::ptr::from_mut(&mut count).cast(),
            4,
            &mut used,
        )
    };
    if result == 0 && used == 4 {
        out["max_simultaneous_sources"] = json!(count);
    } else {
        out["counter_limit_status"] = json!(result);
    }
    // Keep storage aligned for the native u64 Reserved field.
    let mut words = vec![0u64; 128 << 10];
    let limit = std::mem::size_of_val(&words[..]);
    let result = unsafe {
        TraceQueryInformation(
            CONTROLTRACE_HANDLE::default(),
            TraceProfileSourceListInfo,
            words.as_mut_ptr().cast(),
            limit as u32,
            &mut used,
        )
    };
    if result == 0 && used as usize <= limit {
        let bytes =
            unsafe { std::slice::from_raw_parts(words.as_ptr().cast::<u8>(), used as usize) };
        match decode(bytes) {
            Ok(list) => out["sources"] = json!(list),
            Err(e) => out["unavailable"] = json!(e.to_string()),
        }
    } else {
        out["unavailable"] = json!({"win32_error":result,"requested_bytes":used});
    }
    out
}

pub(crate) fn selection(inventory: &Value, ids: &[u32]) -> Result<Value> {
    let definitions = inventory["sources"].as_array().with_context(|| {
        format!(
            "ETW profile source list unavailable: {}",
            inventory["unavailable"]
        )
    })?;
    if let Some(max) = inventory["max_simultaneous_sources"].as_u64() {
        ensure!(
            ids.len() as u64 <= max,
            "ETW counter group {ids:?} exceeds the reported maximum of {max}. select fewer counters or arrange separate executions"
        );
    }
    let mut counters = Vec::new();
    for id in ids {
        let mut matches = definitions.iter().filter(|s| s["source"] == *id);
        let counter = matches
            .next()
            .with_context(|| format!("ETW counter source {id} unavailable"))?;
        ensure!(
            matches.next().is_none(),
            "ambiguous ETW counter source {id}"
        );
        counters.push(counter);
    }
    Ok(
        json!({"source_ids":ids,"definitions":counters,"trigger":"CSwitch",
        "scope":"logical_processor","mode":"counting","access":"rechecked on the owned ETW logger",
        "privilege_filter":"unknown","multiplexing":"unknown","scaled":false,
        "reported_width":64,"counter_width":"unknown","overflow":"unknown",
        "reset_reporting":"unavailable","enabled_ns":null,"running_ns":null,
        "group":"all requested sources per switch. missing vectors leave coverage incomplete"}),
    )
}

#[test]
fn pmc_selection_binds_order_and_refuses_ambiguous_or_oversubscribed_groups() {
    let mut inventory = json!({"sources":[{"source":4},{"source":1}],"max_simultaneous_sources":2});
    let review = selection(&inventory, &[1, 4]).unwrap();
    assert_eq!(review["definitions"][0]["source"], 1);
    assert_eq!(review["definitions"][1]["source"], 4);
    assert!(selection(&inventory, &[5]).is_err());
    assert!(selection(&inventory, &[1, 4, 5]).is_err());
    inventory["sources"][1]["source"] = json!(4);
    assert!(selection(&inventory, &[4]).is_err());
    assert!(selection(&json!({"unavailable":"access denied"}), &[4]).is_err());
}

#[test]
fn profile_source_offsets_and_utf16_must_stay_within_the_reply() {
    let mut bytes = vec![0; 64];
    bytes[..4].copy_from_slice(&32u32.to_le_bytes());
    bytes[4..8].copy_from_slice(&31u32.to_le_bytes());
    bytes[24] = b'a';
    bytes[36..40].copy_from_slice(&67u32.to_le_bytes());
    bytes[56] = b'b';
    let rows = decode(&bytes).unwrap();
    assert_eq!(rows[0]["source"], 31);
    assert_eq!(rows[1]["source"], 67);
    assert_eq!(rows[1]["description"], "b");
    assert!(decode(&bytes[..32]).is_err());
    bytes[24..32].fill(0xff);
    assert!(decode(&bytes).is_err());
    bytes[..4].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(decode(&bytes).is_err());
}
