//! A capacity check may reject a combination or omit an optional source.
//! It never partitions the workload or authorizes another launch.
use anyhow::{Context, Result};
use serde_json::{Value, json};

fn conflict(facility: &str, capacity: u64, members: &[Value]) -> Value {
    let mut alternatives = Vec::new();
    let mut separate = Vec::new();
    if capacity > 0 {
        // Called only on excess demand. The limit fits a slice index.
        let width = capacity as usize;
        separate.extend(members.chunks(width));
        if members.len() == width + 1 {
            for omit in 0..members.len() {
                let mut subset = members.to_vec();
                subset.remove(omit);
                alternatives.push(subset);
            }
        }
    }
    json!({"facility":facility,"capacity":capacity,"requested":members,
        "one_pass_subsets":alternatives,"separate_passes":separate,
        "automatic_replay":false,
        "effects":if capacity == 0 {"no slots available. omit these sources or review the limit"}
            else {"capacity only. check each selection separately. different passes need separate authorization and cannot show these observations on the same workload execution"}})
}

pub(super) fn instrumentation(plan: &Value, offers: &mut [Value]) -> Result<()> {
    let Some(limit) = plan.get("max_instrumentation") else {
        return Ok(());
    };
    let capacity = limit
        .as_u64()
        .context("expected a nonnegative max_instrumentation")?;
    let mut helpers = offers
        .iter()
        .enumerate()
        .filter(|(_, offer)| offer["available"] == true && offer["launch_instrumentation"] == true)
        .map(|(i, _)| i)
        .collect::<Vec<_>>();
    if helpers.len() as u64 <= capacity {
        return Ok(());
    }
    // Required helpers take precedence, then optional helpers in request order.
    helpers.sort_by_key(|&i| offers[i]["required"] == false);
    let required = helpers.partition_point(|&i| offers[i]["required"] == true);
    let first = if required as u64 > capacity {
        0
    } else {
        capacity as usize
    };
    let ids: Vec<_> = helpers.iter().map(|&i| offers[i]["id"].clone()).collect();
    let combination = conflict("caller launch instrumentation limit", capacity, &ids);
    let reason = format!(
        "requested launch instrumentation {ids} exceeds max_instrumentation={capacity}. reduce the selection or review separate executions without simultaneous observations",
        ids = json!(ids)
    );
    for &index in &helpers[first..] {
        let offer = &mut offers[index];
        offer["available"] = json!(false);
        offer["reason"] = json!(reason);
        offer["conflict"] = combination.clone();
    }
    Ok(())
}

#[cfg(any(windows, test))]
pub(super) fn pmcs(offer: &mut Value, inventory: &Value, ids: &[u32]) {
    match crate::platforms::profiles::selection(inventory, ids) {
        Ok(group) => offer["pmc"] = group,
        Err(error) => {
            offer["available"] = json!(false);
            offer["reason"] = json!(error.to_string());
            if let Some(max) = inventory["max_simultaneous_sources"].as_u64()
                && ids.len() as u64 > max
            {
                let ids = ids.iter().copied().map(Value::from).collect::<Vec<_>>();
                offer["conflict"] = conflict("ETW context-switch counters", max, &ids);
            }
        }
    }
}

#[test]
fn etw_reports_each_pair_but_never_schedules_a_third_counter() {
    let inventory = json!({"max_simultaneous_sources":2,"sources":[
        {"source":3},{"source":7},{"source":11}]});
    let mut triple = json!({"available":true,"required":true});
    pmcs(&mut triple, &inventory, &[3, 7, 11]);
    assert_eq!(triple["available"], false);
    assert!(triple.get("pmc").is_none());
    let conflict = &triple["conflict"];
    assert_eq!(conflict["requested"], json!([3, 7, 11]));
    assert_eq!(conflict["separate_passes"], json!([[3, 7], [11]]));
    assert_eq!(conflict["automatic_replay"], false);
    let pairs = [[7, 11], [3, 11], [3, 7]];
    assert_eq!(conflict["one_pass_subsets"], json!(pairs));
    for pair in pairs {
        let mut offer = json!({"available":true,"required":true});
        pmcs(&mut offer, &inventory, &pair);
        assert_eq!(offer["available"], true);
        assert_eq!(offer["pmc"]["source_ids"], json!(pair));
    }
}
