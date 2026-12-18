use crate::{Error, Result};
use hunin_core::records::Record;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FunctionCost {
    pub id: u64,
    pub name: String,
    pub filename: String,
    pub self_value: i64,
    pub inclusive_value: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Costs {
    pub value_type: String,
    pub unit: String,
    pub functions: Vec<FunctionCost>,
    pub unresolved_self_value: i64,
}

/// queries one retained source's records without reopening its protobuf container.
/// recursion contributes once per function to a sample's inclusive value.
pub fn costs(records: &[Record], value_type: &str, unit: &str) -> Result<Costs> {
    let headers = records
        .iter()
        .filter(|r| r.schema == "pprof.profile")
        .collect::<Vec<_>>();
    if headers.len() != 1 {
        return Err(Error("pprof query requires one source profile".into()));
    }
    let types = headers[0].payload["sample_types"]
        .as_array()
        .ok_or_else(|| Error("missing pprof value type table".into()))?;
    let positions = types
        .iter()
        .enumerate()
        .filter(|(_, v)| v["type"].as_str() == Some(value_type) && v["unit"].as_str() == Some(unit))
        .map(|(i, _)| i)
        .collect::<Vec<_>>();
    if positions.len() != 1 {
        return Err(Error(
            "requested pprof value type/unit is missing or ambiguous".into(),
        ));
    }
    let index = positions[0];
    let mut functions = BTreeMap::new();
    let mut locations = BTreeMap::new();
    for row in records.iter().filter(|r| r.schema == "pprof.function") {
        let id = row.payload["id"]
            .as_u64()
            .ok_or_else(|| Error("missing pprof function id".into()))?;
        let cost = FunctionCost {
            id,
            name: row.payload["name"]
                .as_str()
                .ok_or_else(|| Error("missing pprof function name".into()))?
                .into(),
            filename: row.payload["filename"]
                .as_str()
                .ok_or_else(|| Error("missing pprof function filename".into()))?
                .into(),
            self_value: 0,
            inclusive_value: 0,
        };
        if functions.insert(id, cost).is_some() {
            return Err(Error("duplicate pprof function".into()));
        }
    }
    for row in records.iter().filter(|r| r.schema == "pprof.location") {
        let id = row.payload["id"]
            .as_u64()
            .ok_or_else(|| Error("missing pprof location id".into()))?;
        let lines = row.payload["lines"]
            .as_array()
            .ok_or_else(|| Error("missing pprof inline frames".into()))?
            .iter()
            .map(|l| {
                l["function_id"]
                    .as_u64()
                    .ok_or_else(|| Error("missing pprof frame function".into()))
            })
            .collect::<Result<Vec<_>>>()?;
        if lines.iter().any(|id| !functions.contains_key(id))
            || locations.insert(id, lines).is_some()
        {
            return Err(Error("invalid pprof inline frame reference".into()));
        }
    }
    let mut unresolved_self_value = 0i64;
    for row in records.iter().filter(|r| r.schema == "pprof.sample") {
        let values = row.payload["values"]
            .as_array()
            .ok_or_else(|| Error("missing pprof sample values".into()))?;
        if values.len() != types.len() {
            return Err(Error("pprof sample value cardinality changed".into()));
        }
        let value = values[index]
            .as_i64()
            .ok_or_else(|| Error("invalid pprof sample value".into()))?;
        let stack = row.payload["location_ids"]
            .as_array()
            .ok_or_else(|| Error("missing pprof sample stack".into()))?;
        let mut inclusive = BTreeSet::new();
        let mut leaf = None;
        for (ordinal, location) in stack.iter().enumerate() {
            let id = location
                .as_u64()
                .ok_or_else(|| Error("invalid pprof stack id".into()))?;
            let frames = locations
                .get(&id)
                .ok_or_else(|| Error("unknown pprof stack location".into()))?;
            if ordinal == 0 {
                leaf = frames.first().copied();
            }
            inclusive.extend(frames.iter().copied());
        }
        if let Some(id) = leaf {
            let cost = functions.get_mut(&id).unwrap();
            cost.self_value = cost
                .self_value
                .checked_add(value)
                .ok_or_else(|| Error("pprof self aggregate overflow".into()))?;
        } else {
            unresolved_self_value = unresolved_self_value
                .checked_add(value)
                .ok_or_else(|| Error("pprof unresolved aggregate overflow".into()))?;
        }
        for id in inclusive {
            let cost = functions.get_mut(&id).unwrap();
            cost.inclusive_value = cost
                .inclusive_value
                .checked_add(value)
                .ok_or_else(|| Error("pprof inclusive aggregate overflow".into()))?;
        }
    }
    Ok(Costs {
        value_type: value_type.into(),
        unit: unit.into(),
        functions: functions.into_values().collect(),
        unresolved_self_value,
    })
}
