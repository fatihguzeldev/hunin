mod retained;

use super::Result;
use hunin_core::{project::Project, records::Record};
use retained::Profile;
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub(super) fn sampled(
    project: &Project,
    run: &str,
    runtime: hunin_runtimes::RuntimeKind,
    offset: usize,
    limit: usize,
) -> Result<Value> {
    use hunin_runtimes::RuntimeKind;
    if !(1..=30).contains(&limit) {
        return Err("limit must be between 1 and 30".into());
    }
    let (profile, result) = Profile::open(project, run, &format!("{runtime:?}"))?;
    let go = match runtime {
        RuntimeKind::Go => true,
        RuntimeKind::HotSpot => false,
        _ => return Err("expected a sampled go or java profile".into()),
    };
    let unit = if go { "samples" } else { "events" };
    let crate::read::profiles::SamplePage {
        items,
        total,
        samples: total_samples,
        unresolved,
    } = crate::read::profiles::sampled(
        project,
        &profile.source.run(),
        profile.view,
        profile.source.id(),
        go,
        offset,
        limit,
    )?;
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
    let (profile, result) = Profile::open(project, run, "CPython")?;
    let header = profile.record("profile")?;
    let metadata = hunin_runtimes::python::profile_metadata(&header)?;
    let function = |id| -> Result<Record> {
        let record = profile.record(format!("function:{id}"))?;
        if record.schema != "python.cprofile-function" {
            return Err("select a retained python function".into());
        }
        Ok(record)
    };
    let key = if let Some(id) = callee {
        function(id)?;
        "callers"
    } else {
        "functions"
    };
    let (total, unresolved, page) =
        crate::read::profiles::python_page(&profile.source, profile.view, callee, offset, limit)?;
    let mut items = Vec::new();
    for row in &page {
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
        "scope":"cProfile aggregates in elapsed seconds, including workload imports and profiler boundary calls. total includes descendants. counts include recursive calls. caller costs describe edges. no per-invocation chronology, thread identity or process cpu attribution."});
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
    start_request: usize,
) -> Result<Value> {
    if request.is_some() && start_request != 0 {
        return Err("start applies to the request list".into());
    }
    if request.is_none() && offset.is_some() {
        return Err("offset requires a request id".into());
    }
    let (profile, result) = Profile::open(project, run, "Node")?;
    let reference = serde_json::from_value(result["application_report"].clone())?;
    let report = project.record(&reference, Some(profile.view))?;
    let http = report
        .payload
        .get("http")
        .filter(|v| v.is_object())
        .ok_or("no http observations for this run. capture with http=true")?;
    let mut response = json!({
        "run":run, "http":http, "application_success":result["application_success"],
        "collection_complete":result["collection_complete"],
        "scope":"incoming node:http requests, loaded drivers only. at_ms and end_ms are offsets from request entry. client_time covers retained calls with observed ends. in_flight_ms counts overlapping calls once, overlap_ms counts time with at least two active. includes client queues and scheduling, does not measure server execution or exclusive waiting. continued_from links a direct promise continuation or callback to a request-local call id. resumed_via follows an indirect promise settlement chain and may identify only the last input at a join. missing links mean unknown. site is a workload-relative frame, one-based. labels are approximate."
    });
    if let Some(id) = request {
        let mut row = profile.record(format!("http:{id}"))?;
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
            // bound the summary independently of the selected page.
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
        // reserve 32 KiB for the bounded labels, request metadata and tool envelope.
        let mut remaining = 32 * 1024usize;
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
        let mut bytes = 0;
        project.scan_profile(
            &profile.source.run(),
            Some(profile.source.id()),
            Some("node.http.request"),
            profile.view,
            |_, mut r| -> Result<()> {
                bytes += r.encoded_len()?;
                if bytes > 64 * 1024 * 1024 {
                    return Err("http request summaries exceed budget".into());
                }
                r.payload
                    .as_object_mut()
                    .ok_or("invalid http record")?
                    .remove("calls");
                rows.push(r.payload);
                Ok(())
            },
        )?;
        rows.sort_by_key(|r| r["id"].as_u64());
        let rest = rows.get(start_request..).ok_or("invalid request offset")?;
        let mut bytes = 0;
        let n = rest
            .iter()
            .take_while(|r| {
                bytes += r.to_string().len() + 1;
                bytes <= 48 * 1024
            })
            .count();
        if n == 0 && !rest.is_empty() {
            return Err("request exceeds page budget".into());
        }
        response["next_start"] = json!((n < rest.len()).then_some(start_request + n));
        response["requests"] = json!(&rest[..n]);
    }
    Ok(response)
}

pub(super) fn hotspots(project: &Project, run: &str, limit: usize) -> Result<Value> {
    if !(1..=30).contains(&limit) {
        return Err("limit must be between 1 and 30".into());
    }
    let (profile, result) = Profile::open(project, run, "Node")?;
    let ranked = crate::read::profiles::profiles(
        project,
        &profile.source.run(),
        profile.view,
        Some(profile.source.id()),
        false,
        limit,
    )?;
    let group = &ranked["data"]["sources"][0]["items"][0];
    let total = group["total"].as_f64().ok_or("missing sample total")? as u64;
    let rows:Vec<_>=group["rows"].as_array().ok_or("missing sample rows")?.iter().map(|r|json!({"function":r["function"],"location":r["location"],"self_samples":r["value"].as_f64().unwrap() as u64,"sample":r["record"]})).collect();
    Ok(json!({
        "run":run,"source":profile.source.id(),"collection_complete":result["collection_complete"],
        "application_success":result["application_success"],"total_samples":total,"hotspots":rows,
        "scope":"node main isolate, sampled leaves grouped by function and location, including workload loading, runtime and idle samples. counts do not measure calls or elapsed time."
    }))
}

pub(super) fn evidence(project: &Project, run: &str, sample: &str) -> Result<Value> {
    let (profile, result) = Profile::open(project, run, "Node")?;
    let reference = profile.source.record_ref(sample);
    let record = profile.record(sample)?;
    if record.schema != "v8.sample" {
        return Err("select a sample returned by hotspots".into());
    }
    let stack = crate::read::profiles::sampled_path(project, reference, &record, profile.view)?;
    let frames: Vec<_> = stack
        .frames
        .into_iter()
        .map(|frame| json!({"function": frame.function, "location": frame.location}))
        .collect();
    Ok(json!({
        "run":run,"source":profile.source.id(),"collection_complete":result["collection_complete"],
        "application_success":result["application_success"],"sample":sample,"profile_time_us":record.time,
        "stack":frames,"stack_truncated":stack.truncated,
        "scope":"one observed stack, sampled leaf first, followed by its callers. locations are one-based function positions."
    }))
}

pub(super) fn open(project: &Project, a: &Value) -> Result<Value> {
    use super::{only, text};
    use hunin_core::control::Controller;
    only(a, "project lookup action details")?;
    only(&a["lookup"], "run")?;
    let run = text(&a["lookup"], "run")?;
    let d = &a["details"];
    let index = |key: &str, default: usize| -> Result<usize> {
        Ok(match d.get(key) {
            Some(v) => serde_json::from_value(v.clone())?,
            None => default,
        })
    };
    let action = text(a, "action")?;
    let view = project.revision()?;
    let data = match action {
        "http" => requests(
            project,
            run,
            d.get("request")
                .map(|v| serde_json::from_value(v.clone()))
                .transpose()?,
            d.get("offset")
                .map(|v| serde_json::from_value(v.clone()))
                .transpose()?,
            index("start", 0)?,
        )?,
        "hotspots" => hotspots(project, run, index("limit", 10)?)?,
        "evidence" => evidence(project, run, text(d, "sample")?)?,
        "callers" => python(
            project,
            run,
            Some(serde_json::from_value(d["function_id"].clone())?),
            index("offset", 0)?,
            index("limit", 10)?,
        )?,
        "functions" => {
            let launch =
                Controller::new(project.clone()).launch_for_run(&project.reference(run))?;
            let (offset, limit) = (index("offset", 0)?, index("limit", 10)?);
            match launch.arguments["runtime"].as_str() {
                Some("CPython") => python(project, run, None, offset, limit)?,
                Some("Go") => {
                    sampled(project, run, hunin_runtimes::RuntimeKind::Go, offset, limit)?
                }
                Some("HotSpot") => sampled(
                    project,
                    run,
                    hunin_runtimes::RuntimeKind::HotSpot,
                    offset,
                    limit,
                )?,
                _ => return Err("expected a cpython, go or java capture".into()),
            }
        }
        "measurements" => {
            let r = project.reference(run);
            let launch = Controller::new(project.clone()).launch_for_run(&r)?;
            if launch.arguments["sdk"] == 1 || launch.arguments["native_command"] == 1 {
                let cursor = d
                    .get("cursor")
                    .map(|v| serde_json::from_value(v.clone()))
                    .transpose()?;
                crate::probe::read(
                    project,
                    run,
                    d.get("name").map(|_| text(d, "name")).transpose()?,
                    cursor.as_ref(),
                )?
            } else {
                if d.get("name").is_some() || d.get("cursor").is_some() {
                    return Err("event filters require an sdk probe".into());
                }
                let result = launch.result.ok_or("no application result yet")?;
                if let Some(reference) =
                    serde_json::from_value::<Option<_>>(result["application_report"].clone())?
                {
                    let report = project.record(&reference, Some(view))?.payload;
                    let check =
                        if launch.arguments["intent"]["checks"][0]["mode"] == "output_equals" {
                            let outputs =
                                crate::knowledge::Calculation::new(project).outputs(&r, view)?;
                            let computed = &outputs["checks"][0];
                            match computed["outcome"].as_str() {
                                Some("failed") => "failed",
                                Some("missing") if report.get("output").is_none() => "failed",
                                Some("passed")
                                    if computed["mechanism"] == "computed"
                                        && computed["conflict"] == false =>
                                {
                                    "passed"
                                }
                                _ => "missing",
                            }
                        } else {
                            "missing"
                        };
                    let error = ["applicationError", "application_error", "failure"]
                        .iter()
                        .find_map(|k| report.get(*k));
                    json!({"run":run,"state":launch.state,"cpu_ns":result["cpu_ns"],"capture_elapsed_ns":result["elapsed_ns"],
                    "elapsed_scope":result["elapsed_scope"],"controller_elapsed_ns":result["controller_elapsed_ns"],"cpu_scope":result["cpu_scope"],
                    "preparation":result["preparation"],"finalization_ms":result["finalization_ms"],
                    "output":report["output"],"output_present":report.get("output").is_some(),"output_check":check,
                    "application_success":result["application_success"],"application_error":error,"collection_complete":result["collection_complete"],
                    "http":report["http"],"warnings":result["warnings"],"evidence_quality":result["evidence_quality"],"application_report":result["application_report"]})
                } else if launch.state == "succeeded" {
                    return Err("missing application report".into());
                } else {
                    // a capture can fail before the application starts. preserve the launch
                    // failure in the same form as an sdk probe without a report.
                    json!({"request_id":launch.request.id,"run":run,"state":launch.state,"failure":result})
                }
            }
        }
        _ => return Err("unknown profile read".into()),
    };
    Ok(json!({"status":"complete","view":view,"data":data}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use hunin_core::{
        control::{Controller, RunIntent},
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
        let key = controller
            .submit_known(
                &hunin_core::project::Project::new_id().unwrap(),
                RunIntent::Launch {
                    run: run.clone(),
                    arguments: json!({"runtime":"Node"}),
                },
            )
            .unwrap()
            .outcome
            .request;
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
