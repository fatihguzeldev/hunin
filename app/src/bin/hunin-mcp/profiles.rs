use super::Result;
use hunin_core::{
    control::Controller,
    project::Project,
    query::{Query, QueryLimits},
    records::{Record, SourceHandle},
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn profile(project: &Project, run: &str, runtime: &str) -> Result<(SourceHandle, Value)> {
    let run = project.reference(run);
    let launch = Controller::new(project.clone()).launch_for_run(&run)?;
    if launch.arguments["runtime"] != runtime
        || !matches!(launch.state.as_str(), "succeeded" | "failed")
    {
        return Err("select a finalized capture for this runtime".into());
    }
    let result = launch.result.ok_or("missing capture result")?;
    let source = project.source(
        &run,
        result["collection_source"]
            .as_str()
            .ok_or("missing profile source")?,
    )?;
    Ok((source, result))
}

fn scan<'a>(
    source: &SourceHandle,
    schema: impl Into<Option<&'a str>>,
    mut visit: impl FnMut(Record) -> Result<()>,
) -> Result<()> {
    let mut query = Query::new(source.run());
    query.source = Some(source.id().to_owned());
    query.schema = schema.into().map(str::to_owned);
    let mut cursor = None;
    let mut budget = hunin_runtimes::Limits::default();
    loop {
        let page = source
            .project()
            .query(&query, QueryLimits::default(), cursor.as_ref())?;
        for entry in page.records {
            if budget.max_records == 0 || entry.value.bytes > budget.max_output_bytes {
                return Err("profile exceeds the runtime record or byte budget".into());
            }
            budget.max_records -= 1;
            budget.max_output_bytes -= entry.value.bytes;
            let record = match entry.record {
                Some(record) => record,
                None => source
                    .project()
                    .record(&entry.reference, Some(page.revision))?,
            };
            visit(record)?;
        }
        cursor = page.continuation;
        if cursor.is_none() {
            return Ok(());
        }
    }
}

pub(super) fn sampled(
    project: &Project,
    run: &str,
    runtime: hunin_runtimes::RuntimeKind,
    offset: usize,
    limit: usize,
) -> Result<Value> {
    use hunin_runtimes::{RuntimeKind, jfr, pprof};
    use std::cmp::Reverse;
    if !(1..=30).contains(&limit) {
        return Err("limit must be between 1 and 30".into());
    }
    let (source, result) = profile(project, run, &format!("{runtime:?}"))?;
    let mut records = Vec::new();
    scan(&source, None, |r| {
        records.push(r);
        Ok(())
    })?;
    let (unit, total_samples, unresolved, total, items) =
        match runtime {
            RuntimeKind::Go => {
                let mut costs = pprof::costs(&records, "samples", "count")?;
                let unresolved = u64::try_from(costs.unresolved_self_value)?;
                let rows = &mut costs.functions;
                let samples = rows
                    .iter()
                    .try_fold(unresolved, |sum, row| {
                        sum.checked_add(u64::try_from(row.self_value).ok()?)
                    })
                    .ok_or("invalid pprof sample total")?;
                rows.sort_by_key(|f| (Reverse(f.self_value), f.id));
                let items: Vec<_> = rows
                    .iter()
                    .skip(offset)
                    .take(limit)
                    .map(|f| {
                        json!({"function":f.name,"id":f.id,"file":f.filename,
                "self_samples":f.self_value,"inclusive_samples":f.inclusive_value})
                    })
                    .collect();
                ("samples", samples, unresolved, rows.len(), items)
            }
            RuntimeKind::HotSpot => {
                let mut costs = jfr::costs(&records)?;
                let rows = &mut costs.methods;
                let samples = costs.unresolved + rows.iter().map(|m| m.self_samples).sum::<usize>();
                rows.sort_by_key(|m| Reverse(m.self_samples));
                let items = rows.iter().skip(offset).take(limit).map(|m|
                json!({"function":m.function,"descriptor":m.descriptor,"class_id":m.class_id,
                "self_samples":m.self_samples,"inclusive_samples":m.inclusive_samples})
            ).collect();
                (
                    "events",
                    samples as u64,
                    costs.unresolved as u64,
                    rows.len(),
                    items,
                )
            }
            _ => return Err("expected a sampled go or java profile".into()),
        };
    if offset > total {
        return Err("offset exceeds retained rows".into());
    }
    let next = offset + items.len();
    Ok(
        json!({"run":run,"application_success":result["application_success"],
        "collection_complete":result["collection_complete"],"unit":unit,
        "sample_type": if runtime==RuntimeKind::Go {"samples/count"} else {"jdk.ExecutionSample"},
        "total_samples":total_samples,"unresolved_samples":unresolved,
        "total":total,"next_offset":(next<total).then_some(next),"functions":items,
        "scope":"whole recording including runtime frames. self counts leaf samples. inclusive counts each function once per observed stack. sample weights are not elapsed time or per-request attribution."}),
    )
}

pub(super) fn python(
    project: &Project,
    run: &str,
    callee: Option<u64>,
    offset: usize,
    limit: usize,
) -> Result<Value> {
    if !(1..=30).contains(&limit) {
        return Err("limit must be between 1 and 30".into());
    }
    let (source, result) = profile(project, run, "CPython")?;
    let header = project.record(&source.record_ref("profile"), None)?;
    let metadata = hunin_runtimes::python::profile_metadata(&header)?;
    let function = |id| -> Result<Record> {
        let record = project.record(&source.record_ref(format!("function:{id}")), None)?;
        if record.schema != "python.cprofile-function" {
            return Err("select a retained python function".into());
        }
        Ok(record)
    };
    let mut rows = Vec::new();
    let mut unresolved = 0;
    let key = if let Some(id) = callee {
        function(id)?;
        scan(&source, "python.cprofile-edge", |edge| {
            match edge.payload["callee"].as_u64() {
                None => unresolved += 1,
                Some(target) if target == id => rows.push(edge),
                _ => {}
            }
            Ok(())
        })?;
        rows.sort_by_key(|r| {
            (
                std::cmp::Reverse(r.payload["calls"].as_u64()),
                r.payload["caller"].as_u64(),
            )
        });
        "callers"
    } else {
        scan(&source, "python.cprofile-function", |row| {
            rows.push(row);
            Ok(())
        })?;
        let cost = |r: &Record| r.payload["self_seconds"].as_f64().unwrap_or(-1.0);
        rows.sort_by(|a, b| cost(b).total_cmp(&cost(a)).then_with(|| a.id.cmp(&b.id)));
        "functions"
    };
    let total = rows.len();
    let page = rows.get(offset..).ok_or("offset exceeds retained rows")?;
    let mut items = Vec::new();
    for row in page.iter().take(limit) {
        let p = &row.payload;
        let caller;
        let identity = if callee.is_some() {
            caller = function(p["caller"].as_u64().ok_or("missing caller")?)?;
            &caller
        } else {
            row
        };
        items.push(
            json!({"id":identity.payload["id"],"function":identity.function,
            "location":identity.location,"calls":p["calls"],"recursive_calls":p["recursive_calls"],
            "self_seconds":p["self_seconds"],"total_seconds":p["total_seconds"]}),
        );
    }
    let next = offset + items.len();
    let mut response = json!({"run":run,"application_success":result["application_success"],
        "collection_complete":result["collection_complete"],"thread_coverage":metadata["thread_coverage"],
        "total":total,"next_offset":(next<total).then_some(next),(key):items,
        "scope":"cProfile aggregates in elapsed seconds, including imports and setup. total includes descendants. counts include recursive calls. caller costs describe edges. no per-invocation chronology, thread identity or process cpu attribution."});
    if let Some(id) = callee {
        response["function_id"] = json!(id);
        response["unresolved_edges_in_profile"] = json!(unresolved);
    }
    Ok(response)
}

pub(super) fn requests(
    project: &Project,
    run: &str,
    request: Option<u64>,
    offset: Option<usize>,
) -> Result<Value> {
    if request.is_none() && offset.is_some() {
        return Err("offset requires a request id".into());
    }
    let (source, result) = profile(project, run, "Node")?;
    let reference = serde_json::from_value(result["application_report"].clone())?;
    let report = project.record(&reference, None)?;
    let http = report
        .payload
        .get("http")
        .filter(|v| v.is_object())
        .ok_or("no http observations for this run. capture with http=true")?;
    let mut response = json!({
        "run":run, "http":http, "application_success":result["application_success"],
        "collection_complete":result["collection_complete"],
        "scope":"incoming node:http requests, loaded drivers only. at_ms and end_ms are offsets from request entry. client_time covers retained calls with observed ends. in_flight_ms counts overlapping calls once, overlap_ms counts time with at least two active. includes client queues and scheduling, does not measure server execution or exclusive waiting. continued_from links a direct promise continuation or callback to a request-local call id. resumed_via follows an indirect promise settlement chain and may identify only the last input at a join. missing links mean unknown. site is a workload-relative frame, one-based. labels are approximate. older runs may only have starts."
    });
    if let Some(id) = request {
        let mut row = project.record(&source.record_ref(format!("http:{id}")), None)?;
        let mut counts = BTreeMap::new();
        let mut unaggregated = 0;
        let calls = row.payload["calls"]
            .as_array_mut()
            .ok_or("missing dispatch details")?;
        for call in calls.iter() {
            let key = format!(
                "{} {}",
                call["driver"].as_str().ok_or("missing driver")?,
                call["operation"].as_str().ok_or("missing operation")?
            );
            // Bound the summary independently of the selected page.
            if counts.len() >= 128 && !counts.contains_key(&key) {
                unaggregated += 1;
            } else {
                *counts.entry(key).or_insert(0usize) += 1;
            }
        }
        response["retained_call_counts"] = json!(counts);
        response["unaggregated_calls"] = json!(unaggregated);
        let start = offset.unwrap_or(0);
        let page = calls.get(start..).ok_or("offset exceeds retained calls")?;
        // Reserve 32 KiB for the bounded labels, request metadata and tool envelope.
        let mut remaining = 224 * 1024usize;
        let mut end = start;
        for call in page {
            let Some(left) = remaining.checked_sub(call.to_string().len() + 1) else {
                break;
            };
            remaining = left;
            end += 1;
        }
        if end == start && !page.is_empty() {
            return Err("call exceeds the page budget".into());
        }
        response["next_offset"] = json!((end < calls.len()).then_some(end));
        calls.truncate(end);
        calls.drain(..start);
        response["request"] = row.payload;
    } else {
        let mut rows = Vec::new();
        scan(&source, "node.http.request", |mut r| {
            r.payload
                .as_object_mut()
                .ok_or("invalid http record")?
                .remove("calls");
            rows.push(r.payload);
            Ok(())
        })?;
        rows.sort_by_key(|r| r["id"].as_u64());
        response["requests"] = json!(rows);
    }
    Ok(response)
}

pub(super) fn hotspots(project: &Project, run: &str, limit: usize) -> Result<Value> {
    if !(1..=30).contains(&limit) {
        return Err("limit must be between 1 and 30".into());
    }
    let (source, result) = profile(project, run, "Node")?;
    let mut counts = BTreeMap::new();
    let mut total = 0usize;
    scan(&source, "v8.sample", |record| {
        total += 1;
        let group = counts
            .entry((record.function, record.location))
            .or_insert((0usize, record.id));
        group.0 += 1;
        Ok(())
    })?;
    let mut ranked: Vec<_> = counts.into_iter().collect();
    ranked.sort_by_key(|(_, (count, _))| std::cmp::Reverse(*count));
    let rows: Vec<_> = ranked
        .into_iter()
        .take(limit)
        .map(|((function, location), (count, sample))| {
            json!({"function":function, "location":location, "self_samples":count, "sample":sample})
        })
        .collect();
    Ok(json!({
        "run":run,"source":source.id(),"collection_complete":result["collection_complete"],
        "application_success":result["application_success"],"total_samples":total,"hotspots":rows,
        "scope":"node main isolate, sampled leaves grouped by function and location, including setup, runtime and idle samples. counts do not measure calls or elapsed time."
    }))
}

pub(super) fn evidence(project: &Project, run: &str, sample: &str) -> Result<Value> {
    let (source, result) = profile(project, run, "Node")?;
    let record = project.record(&source.record_ref(sample), None)?;
    if record.schema != "v8.sample" {
        return Err("select a sample returned by hotspots".into());
    }
    let mut node = record.payload["node"]
        .as_u64()
        .ok_or("missing sampled node")?;
    let mut parents = BTreeMap::new();
    scan(&source, "v8.edge", |edge| {
        let child = edge.payload["child"].as_u64().ok_or("missing child node")?;
        let parent = edge.payload["parent"]
            .as_u64()
            .ok_or("missing parent node")?;
        parents.insert(child, parent);
        Ok(())
    })?;
    let mut stack = Vec::new();
    let truncated = loop {
        let frame = project.record(&source.record_ref(format!("node:{node}")), None)?;
        stack.push(json!({"function":frame.function,"location":frame.location}));
        let Some(&parent) = parents.get(&node) else {
            break false;
        };
        if stack.len() == 64 {
            break true;
        }
        node = parent;
    };
    Ok(json!({
        "run":run,"source":source.id(),"collection_complete":result["collection_complete"],
        "application_success":result["application_success"],"sample":sample,"profile_time_us":record.time,
        "stack":stack,"stack_truncated":truncated,
        "scope":"one observed stack, sampled leaf first, followed by its callers. locations are one-based function positions."
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use hunin_core::{
        control::{Action, Controller, RequestId},
        records::SourceDefinition,
    };

    #[test]
    fn retained_samples_stay_with_the_launch_and_show_one_observed_stack() {
        let dir = tempfile::tempdir().unwrap();
        let project = Project::create(dir.path(), "p").unwrap();
        let inv = project
            .create_investigation("i", "test", json!({}))
            .unwrap();
        let run = project.create_run(&inv, "r", json!({})).unwrap();
        let controller = Controller::new(project.clone());
        let key = RequestId {
            project: "p".into(),
            caller: "test".into(),
            id: "r".into(),
        };
        controller
            .accept(&key, &run, Action::Launch, json!({"runtime":"Node"}))
            .unwrap();
        let effect = controller.dispatch(&key).unwrap();
        let node = |id: u64, name: &str, line: u64, children: &[u64]| {
            json!({
                "id":id, "children":children,
                "callFrame":{"functionName":name, "scriptId":"1", "url":"work.js", "lineNumber":line, "columnNumber":0}
            })
        };
        let profile = json!({
            "nodes":[node(1,"run",0,&[2,3,4]), node(2,"sort",1,&[]),
                     node(3,"other",2,&[5]), node(4,"sort",3,&[]), node(5,"sort",1,&[])],
            "samples":([vec![2; 65], vec![5; 65], vec![4; 80]].concat()),
            "timeDeltas":vec![1;210], "startTime":0, "endTime":210
        });
        let data = hunin_runtimes::v8::extract(
            profile.to_string().as_bytes(),
            "target",
            Default::default(),
        )
        .unwrap();
        for id in ["other-source", "code"] {
            let source = project
                .register_source(
                    &run,
                    SourceDefinition {
                        id: id.into(),
                        target: None,
                        schemas: data.schemas.clone(),
                        clocks: data.clocks.clone(),
                        interpretation: "test".into(),
                        metadata: json!({}),
                    },
                )
                .unwrap();
            source.ready(json!({})).unwrap();
            source.append(&data.records).unwrap();
            source.close(json!({})).unwrap();
        }
        controller
            .complete(
                &key,
                effect.generation,
                false,
                json!({"collection_source":"code","application_success":true,"collection_complete":false}),
            )
            .unwrap();
        let result = hotspots(&project, "r", 1).unwrap();
        assert_eq!(result["collection_complete"], false);
        assert_eq!(result["total_samples"], 210);
        assert_eq!(result["hotspots"].as_array().unwrap().len(), 1);
        let top = &result["hotspots"][0];
        assert_eq!(top["self_samples"], 130);
        assert_eq!(top["location"], "work.js:2:1");
        let proof = evidence(&project, "r", top["sample"].as_str().unwrap()).unwrap();
        assert_eq!(proof["stack"][0]["function"], "sort");
        assert_eq!(proof["stack"][1]["function"], "run");
        assert_eq!(
            evidence(&project, "r", "sample:65").unwrap()["stack"][1]["function"],
            "other"
        );
        assert!(evidence(&project, "r", "node:2").is_err());
        assert!(hotspots(&project, "r", 0).is_err());
    }
}
