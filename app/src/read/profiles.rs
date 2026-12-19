//! rank retained observations within one source and unit at a time.
use super::stack::Callers;
use hunin_core::{
    project::{Project, Reference},
    query::{Query, QueryLimits},
    records::Record,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// read at a single revision, refusing to rank a truncated scan.
pub fn profiles(
    project: &Project,
    run: &Reference,
    view: u64,
    source: Option<&str>,
    stacks: bool,
    limit: usize,
) -> Result<Value> {
    if !(1..=100).contains(&limit) {
        return Err("expected a limit between 1 and 100".into());
    }
    let mut q = Query::new(run.clone());
    q.source = source.map(str::to_owned);
    let mut cursor = None;
    let mut by_source = BTreeMap::<String, Vec<Record>>::new();
    let mut budget = hunin_runtimes::Limits::default();
    loop {
        let page = project.query_at(&q, QueryLimits::default(), view, None, cursor.as_ref())?;
        for item in page.records {
            if budget.max_records == 0 || item.value.bytes > budget.max_output_bytes {
                return Err(
                    "profile exceeds scan budget, select a single --source or inspect --records"
                        .into(),
                );
            }
            budget.max_records -= 1;
            budget.max_output_bytes -= item.value.bytes;
            let row = match item.record {
                Some(r) => r,
                None => project.record(&item.reference, Some(view))?,
            };
            by_source
                .entry(item.reference.source)
                .or_default()
                .push(row);
        }
        cursor = page.continuation;
        if cursor.is_none() {
            break;
        }
    }
    let store = hunin_core::knowledge::Store::new(project.clone());
    let mut sources = Vec::new();
    for (id, rows) in by_source {
        let data = if stacks {
            paths(project, run, &id, view, &rows, limit)?
        } else {
            rank(&rows, limit)?
        };
        if !data.is_empty() {
            let state =
                store.resolve(&json!({"kind":"source","run":run.id,"id":id,"view":view}))?;
            let outcome = &state["outcome"];
            sources.push(json!({
                "source":id,"items":data,"closed":state["closed"],"cutoff":state["cutoff"],
                "retention_complete":outcome["supported_retention_complete"],
                "warnings":outcome["warnings"]
            }));
        }
    }
    project.check_binding(&project.binding())?;
    if sources.is_empty() {
        return Err(
            "no supported observations for this view, inspect --sources or --records".into(),
        );
    }
    Ok(
        json!({"status":"complete","view":view,"project":project.binding(),"data":{"run":run.id,"mode":if stacks{"stacks"}else{"hotspots"},"sources":sources}}),
    )
}

fn rank(rows: &[Record], limit: usize) -> Result<Vec<Value>> {
    let mut groups = BTreeMap::<&str, Vec<Value>>::new();
    let mut totals = BTreeMap::new();
    let leaves: BTreeMap<_, _> = rows
        .iter()
        .filter(|r| r.schema == "native.frame" && r.payload["position"] == 0)
        .filter_map(|r| Some((r.payload["sample"].as_str()?, r)))
        .collect();
    for r in rows {
        let p = &r.payload;
        let (frame, unit, value) = match r.schema.as_str() {
            "native.sample" => (
                leaves.get(r.id.as_str()).copied(),
                p["weight_unit"]
                    .as_str()
                    .ok_or("missing native weight unit")?,
                p["weight"].as_f64().ok_or("missing native sample weight")?,
            ),
            "v8.sample" => (Some(r), "v8 samples", 1.),
            "ruby.event" if matches!(p["event"].as_str(), Some("call" | "c_call" | "b_call")) => {
                (Some(r), "ruby call events", 1.)
            }
            "eventpipe.event" if !p["stack"].is_null() => {
                (Some(r), "eventpipe events with stacks", 1.)
            }
            "xdebug.cost" => (
                Some(r),
                "xdebug 10ns ticks",
                p["time_10ns"].as_f64().ok_or("missing cost")?,
            ),
            "python.cprofile-function" => (
                Some(r),
                "self seconds",
                p["self_seconds"].as_f64().ok_or("missing function cost")?,
            ),
            _ => continue,
        };
        let key = (
            unit,
            frame.and_then(|f| f.function.as_deref()),
            frame.and_then(|f| f.location.as_deref()),
            frame.and_then(|f| f.payload.pointer("/frame/image")?.as_u64()),
        );
        let total = totals.entry(key).or_insert((0., &r.id));
        total.0 += value;
    }
    for ((unit, function, location, image), (value, example)) in totals {
        groups.entry(unit).or_default().push(json!({"function":function,"location":location,"image":image,"value":value,"record":example}));
    }
    if rows.iter().any(|r| r.schema == "jfr.sample") {
        let costs = hunin_runtimes::jfr::costs(rows)?;
        let group = groups.entry("jfr execution samples").or_default();
        for m in costs.methods {
            group.push(json!({"function":m.function,"descriptor":m.descriptor,"class_id":m.class_id,"value":m.self_samples}));
        }
        if costs.unresolved > 0 {
            group.push(json!({"value":costs.unresolved}));
        }
    }
    if rows.iter().any(|r| r.schema == "pprof.sample") {
        let costs = hunin_runtimes::pprof::costs(rows, "samples", "count")?;
        let group = groups.entry("pprof samples").or_default();
        for f in costs.functions {
            group.push(
                json!({"function":f.name,"location":f.filename,"id":f.id,"value":f.self_value}),
            );
        }
        if costs.unresolved_self_value > 0 {
            group.push(json!({"value":costs.unresolved_self_value}));
        }
    }
    let mut result = Vec::new();
    for (unit, mut rows) in groups {
        let total = rows
            .iter()
            .map(|r| r["value"].as_f64().ok_or("invalid profile cost"))
            .sum::<std::result::Result<f64, _>>()?;
        if !total.is_finite() {
            return Err("non-finite profile total".into());
        }
        rows.sort_by(|a, b| {
            b["value"]
                .as_f64()
                .partial_cmp(&a["value"].as_f64())
                .unwrap()
        });
        let count = rows.len();
        rows.truncate(limit);
        result.push(json!({"unit":unit,"total":total,"count":count,"rows":rows}));
    }
    Ok(result)
}

fn paths(
    project: &Project,
    run: &Reference,
    source: &str,
    view: u64,
    rows: &[Record],
    limit: usize,
) -> Result<Vec<Value>> {
    let mut paths = Vec::new();
    let mut callers = Callers::default();
    let mut frames = BTreeMap::new();
    for r in rows {
        let p = &r.payload;
        match r.schema.as_str() {
            "v8.edge" => callers.push(r)?,
            "native.frame" | "jfr.frame" => {
                let (sample, index) = if r.schema == "native.frame" {
                    (
                        p["sample"].as_str().ok_or("missing sample")?.to_owned(),
                        p["position"].as_u64(),
                    )
                } else {
                    (format!("sample:{}", p["sample"]), p["ordinal"].as_u64())
                };
                frames
                    .entry(sample)
                    .or_insert_with(BTreeMap::new)
                    .insert(index.ok_or("missing position")?, r);
            }
            _ => (),
        }
    }
    let index: BTreeMap<_, _> = rows.iter().map(|r| (r.id.as_str(), r)).collect();
    let lookup = |schema: &str, prefix: &str, id: &Value| -> Result<&Record> {
        let key = format!("{prefix}:{}", id.as_u64().ok_or("invalid stack identity")?);
        index
            .get(key.as_str())
            .copied()
            .filter(|r| r.schema == schema)
            .ok_or_else(|| "missing stack record".into())
    };
    let frame = |f: &Record| json!({"record":f.id,"function":f.function,"location":f.location});
    for r in rows {
        let (path, truncated) = match r.schema.as_str() {
            "v8.sample" => {
                let stack = callers.resolve(
                    project,
                    project.source(run, source)?.record_ref(&r.id),
                    r,
                    view,
                )?;
                (
                    stack
                        .frames
                        .into_iter()
                        .map(|f| json!({"record":f.id,"function":f.function,"location":f.location}))
                        .collect::<Vec<_>>(),
                    stack.truncated,
                )
            }
            "pprof.sample" => {
                let locations = r.payload["location_ids"]
                    .as_array()
                    .ok_or("missing location list")?;
                let path = locations
                    .iter()
                    .take(64)
                    .map(|id| lookup("pprof.location", "location", id).map(frame))
                    .collect::<Result<Vec<_>>>()?;
                (path, locations.len() > 64)
            }
            "eventpipe.event" if r.payload["stack"].is_number() => {
                let mut stack = &r.payload["stack"];
                let mut path = Vec::new();
                while !stack.is_null() && path.len() < 64 {
                    let part = lookup("eventpipe.stack", "stack", stack)?;
                    path.push(frame(lookup(
                        "eventpipe.frame",
                        "frame",
                        &part.payload["frame"],
                    )?));
                    stack = &part.payload["caller"];
                }
                (path, !stack.is_null())
            }
            "native.sample" | "jfr.sample" => {
                let Some(stack) = frames.get(&r.id) else {
                    continue;
                };
                (
                    stack.values().take(64).copied().map(frame).collect(),
                    stack.len() > 64 || r.payload["truncated"] == true,
                )
            }
            _ => continue,
        };
        paths.push(json!({"sample":r.id,"frames":path,"truncated":truncated}));
        if paths.len() == limit {
            break;
        }
    }
    Ok(paths)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, schema: &str, function: Option<&str>, payload: Value) -> Record {
        Record {
            id: id.into(),
            schema: schema.into(),
            schema_version: 1,
            subject: "worker".into(),
            time: None,
            function: function.map(str::to_owned),
            location: None,
            operation: None,
            payload,
        }
    }

    #[test]
    fn native_cost_is_weighted_once_per_sample_and_includes_unresolved_work() {
        let samples = [
            row(
                "frame-1",
                "native.frame",
                Some("draw"),
                json!({"position":0,"sample":"a"}),
            ),
            row(
                "frame-2",
                "native.frame",
                Some("parent"),
                json!({"position":1,"sample":"a"}),
            ),
            row(
                "a",
                "native.sample",
                None,
                json!({"weight":80,"weight_unit":"ns"}),
            ),
            row(
                "b",
                "native.sample",
                None,
                json!({"weight":20,"weight_unit":"ns"}),
            ),
            row(
                "c",
                "native.sample",
                None,
                json!({"weight":5,"weight_unit":"snapshot"}),
            ),
        ];
        let ranking = rank(&samples, 1).unwrap();
        assert_eq!(ranking.len(), 2);
        assert_eq!(ranking[0]["total"], 100.);
        assert_eq!(ranking[0]["count"], 2);
        assert_eq!(ranking[0]["rows"][0]["function"], "draw");
        assert_eq!(ranking[0]["rows"][0]["value"], 80.);
        assert_eq!(ranking[1]["total"], 5.);
    }
}
