use super::{
    Result, State, binding, control, evidence, host::Config, import, only, text, workspace,
};
use crate::{
    measurements::{Host, Invocation},
    needs,
    probe::ProbeInput,
    read,
};
use hunin_core::{control::Investigation, knowledge::Store, project::Project};
use serde_json::{Value, json};

pub(super) struct Execution<'a> {
    pub config: &'a Config,
    pub store: &'a Store,
    pub state: Option<&'a State>,
}
impl Execution<'_> {
    fn current(&self, i: &Value) -> Result<Value> {
        let b = self
            .state
            .ok_or("binding_required")?
            .get("binding", text(i, "binding_revision")?)?
            .ok_or("stale_binding")?;
        if i["kind"] == "method" {
            if i["definition"] != b["definition"]
                || i["case"] != b["case"]
                || !i["case"].is_string()
            {
                return Err("stale_binding".into());
            }
            let methods = read::active_methods(
                &self.config.data_root,
                &self.store.project().binding(),
                &json!({"method":i["definition"]}),
            )?;
            let m = methods.first().ok_or("stale_binding")?;
            needs::check(i, Some(&m["definition"]))?;
        } else {
            let mut normalized = i.clone();
            for k in ["investigation", "run", "release", "selectors", "lifetime"] {
                if b["intent"].get(k).is_none() {
                    normalized.as_object_mut().unwrap().remove(k);
                }
            }
            if normalized != b["intent"] {
                return Err("stale_binding: intent differs from approval".into());
            }
        }
        Ok(b)
    }

    pub fn validate(&self, i: &Value, verify: bool) -> Result<()> {
        let kind = text(i, "kind")?;
        if !self.config.permits("hunin_measure", kind) {
            return Err("denied".into());
        }
        if i.get("lifetime")
            .is_some_and(|v| v != "background" && v != "foreground")
        {
            return Err("invalid lifetime".into());
        }
        match kind {
            "method" | "one_off" => {
                let b = self.current(i)?;
                if kind == "method" {
                    only(
                        i,
                        "kind definition case binding_revision investigation lifetime observations quantity need population boundary requirements artifact",
                    )?;
                    if verify {
                        binding::restore(self.store, self.config, self.state.unwrap(), &b)?;
                    }
                } else {
                    control::manual_release(i)?;
                    if !verify {
                        return Ok(());
                    }
                    let plan = binding::approved(self.config, self.state.unwrap(), &b)?;
                    binding::validate_probe(&plan, i)?;
                }
            }
            "observe" => {
                if !self.config.targets.contains(&i["target"]) {
                    return Err("denied".into());
                }
                control::validate_observe(i)?;
            }
            "import" => import::validate(self.store, i)?,
            "ordered" => {
                only(i, "kind trials limits lifetime")?;
                let trials = i["trials"]
                    .as_array()
                    .filter(|t| (1..=64).contains(&t.len()))
                    .ok_or("trial limit")?;
                if let Some(limits) = i.get("limits") {
                    only(limits, "runs")?;
                    if limits["runs"].as_u64() != Some(trials.len() as u64) {
                        return Err("ordered budget must match the number of trials".into());
                    }
                }
                let mut keys = std::collections::BTreeSet::new();
                for t in trials {
                    only(t, "request_id intent")?;
                    let key = text(t, "request_id")?;
                    if key.len() != 32
                        || !key
                            .bytes()
                            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
                        || !keys.insert(key)
                    {
                        return Err("invalid or duplicate trial key".into());
                    }
                    if t["intent"]["kind"] == "ordered" || t["intent"]["release"] == "manual" {
                        return Err(
                            "ordered trials must be independent automatic measurements".into()
                        );
                    }
                    super::tools::validate(
                        "hunin_measure",
                        &json!({"project":self.store.project().binding(),"request_id":key,"intent":t["intent"]}),
                    )?;
                    self.validate(&t["intent"], verify)?;
                }
            }
            _ => return Err("unknown measurement kind".into()),
        }
        Ok(())
    }

    fn preview_binding(&self, mut v: Value, mut details: Value, verify: bool) -> Result<Value> {
        if !self.config.permits("hunin_configure", "bind") {
            return Ok(v);
        }
        let source = &details["producer"];
        if source.is_object() {
            if !verify {
                v["missing"] = json!(["verify_inputs"]);
                return Ok(v);
            }
            let state = self.state.ok_or("binding_required")?;
            details["digest"] = json!(workspace::fingerprint(state, source)?);
        } else if !source
            .as_str()
            .is_some_and(|s| self.config.producers.contains_key(s))
        {
            return Ok(v);
        }
        v["status"] = json!("incomplete");
        v["missing"] = json!(["binding"]);
        v["next"] = json!({"name":"hunin_configure","arguments":{"project":self.store.project().binding(),"action":"bind","request_id":Project::new_id()?,"details":details}});
        Ok(v)
    }

    pub fn plan(&self, a: &Value) -> Result<Value> {
        let p = needs::proposal(a)?;
        let project = self.store.project();
        let b = project.binding();
        if let Some(from) = p.get("from_run") {
            only(&p, "from_run key")?;
            let data = evidence::registry(self.store, &b, false)
                .preview(&evidence::derive(text(&p, "key")?, from)?)?;
            return Ok(if data["invalid"].is_null() {
                super::complete(data)
            } else {
                json!({"status":"incomplete","missing":[data["invalid"]],"data":{"proposal":p,"portable":data["portable"],"provenance":data["provenance"]}})
            });
        }
        let methods = read::active_methods(&self.config.data_root, &b, &p)?;
        let mut v = needs::plan(&p, &methods)?;
        if p.get("method").is_none() && methods.len() >= 64 {
            v["data"]["more"] = json!({"name":"hunin_find","arguments":{"project":b,"catalog":"capabilities","mode":"browse"}});
        }
        let verify = a["verify_inputs"] == true;
        let d = &p["details"];
        let source = &d["producer"];
        let i = if p["target"].get("pid").is_some()
            || matches!(p["target"]["mode"].as_str(), Some("observe" | "attach"))
        {
            if !verify || !self.config.permits("hunin_measure", "observe") {
                v["status"] = json!("incomplete");
                v["missing"] = json!(["verify_inputs", "authorized process instance"]);
                return Ok(v);
            }
            only(&p["target"], "pid mode start_identity")?;
            let pid = p["target"]["pid"]
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .ok_or("target pid")?;
            let target = self
                .config
                .targets
                .iter()
                .find(|t| {
                    t["pid"] == pid
                        && p["target"]
                            .get("start_identity")
                            .is_none_or(|s| s == &t["start_identity"])
                })
                .ok_or("denied")?;
            let current = crate::borrowed::inspect_process(pid)?;
            if json!(current) != *target {
                return Err("stale_binding".into());
            }
            if let Some(details) = p.get("details") {
                only(details, "limits lifetime")?;
            }
            let obs = if let Some(items) = p.get("observations") {
                items.clone()
            } else {
                let mut item = json!({"key":"result"});
                for k in ["quantity", "need", "boundary", "population", "requirements"] {
                    if let Some(x) = p.get(k) {
                        item[k] = x.clone()
                    }
                }
                json!([item])
            };
            let schedule = d
                .get("limits")
                .cloned()
                .unwrap_or(json!({"count":2,"interval_ms":100}));
            json!({"kind":"observe","target":target,"observations":obs,"schedule":schedule})
        } else if let Some(trials) = p.get("trials") {
            only(&p, "trials")?;
            let mut items = vec![];
            for t in trials.as_array().ok_or("trials")? {
                let mut trial = t.clone();
                if !trial.is_object() {
                    return Err("expected trial object".into());
                }
                if t.get("request_id").is_none() {
                    trial["request_id"] = json!(Project::new_id()?);
                }
                items.push(trial);
            }
            json!({"kind":"ordered","trials":items,"limits":{"runs":items.len()}})
        } else if p.get("method").is_some() {
            let Some(m) = methods.first() else {
                return Ok(v);
            };
            if !p["case"].is_string() || v["data"]["joint"]["eligible"] != true {
                return Ok(v);
            }
            if source.is_object() || source.is_string() {
                return self.preview_binding(
                    v,
                    json!({"producer":source,"definition":m["ref"],"case":p["case"]}),
                    verify,
                );
            }
            let found = self
                .state
                .map(|s| s.method(&m["ref"], text(&p, "case")?))
                .transpose()?
                .flatten();
            let Some(found) = found else {
                v["missing"] = json!(["binding"]);
                v["data"]["bind"] =
                    json!({"definition":m["ref"],"case":p["case"],"missing":["producer"]});
                return Ok(v);
            };
            let mut i = json!({"kind":"method","definition":found["definition"],"case":p["case"],"binding_revision":found["binding_revision"]});
            for k in [
                "observations",
                "quantity",
                "need",
                "requirements",
                "population",
                "boundary",
            ] {
                if let Some(x) = p.get(k) {
                    i[k] = x.clone()
                }
            }
            i
        } else if source.is_string() || source.is_object() {
            if d.get("input").is_none() {
                return Ok(v);
            }
            let existing = match (source.as_str(), self.state) {
                (Some(id), Some(s)) => s.get("binding", id)?,
                _ => None,
            };
            if let Some(binding) = existing {
                let i = binding["intent"].clone();
                for (k, x) in p
                    .as_object()
                    .unwrap()
                    .iter()
                    .filter(|(k, _)| *k != "details")
                    .chain(d.as_object().unwrap())
                {
                    if &i[k] != x {
                        return Err("stale_binding: proposal changed".into());
                    }
                }
                i
            } else {
                if p.get("boundary").is_none() && p.get("observations").is_none() {
                    v["missing"] = json!(["boundary"]);
                    return Ok(v);
                }
                if let Some(super::host::Producer::Probe(plan)) =
                    source.as_str().and_then(|s| self.config.producers.get(s))
                    && let Err(e) = binding::intent(&p, plan)
                {
                    v["missing"] = json!([e.to_string()]);
                    return Ok(v);
                }
                return self.preview_binding(v, json!({"producer":source,"proposal":p}), verify);
            }
        } else {
            return Ok(v);
        };
        if let Err(e) = self.validate(&i, verify) {
            v["missing"] = json!([e.to_string()]);
            v["status"] = json!("incomplete");
            return Ok(v);
        }
        v.as_object_mut().unwrap().remove("missing");
        v["status"] = json!("complete");
        v["data"]["joint"]["eligible"] = json!(true);
        v["data"]["effects"] = json!({"runs":i["trials"].as_array().map_or(1,Vec::len),"readiness":if verify{"verified"}else{"unchecked"},"lifetime":"background","cost":"unknown","writes":"project evidence","cleanup":"owned process and scratch","checks":i["checks"]});
        if i["kind"] == "observe" {
            v["data"]["effects"]["cleanup"] =
                json!("detach only. the existing process remains alive");
            v["data"]["effects"]["schedule"] = i["schedule"].clone();
        }
        v["next"] = json!({"name":"hunin_measure","arguments":{"project":b,"request_id":Project::new_id()?,"intent":i}});
        Ok(v)
    }

    pub fn run(&self, a: &Value) -> Result<Value> {
        let state = self.state.ok_or("missing journal")?;
        let project = self.store.project();
        let i = &a["intent"];
        self.validate(i, false)?;
        let out = match text(i, "kind")? {
            "observe" => {
                let mut v = control::observe(project, a, state)?;
                v["view"] = json!(project.revision()?);
                coverage(&mut v, i);
                return Ok(v);
            }
            "import" => import::run(self.store, a)?,
            "one_off" => {
                let b = self.current(i)?;
                let plan = binding::approved(self.config, state, &b)?;
                let input = ProbeInput {
                    input: text(i, "input")?.into(),
                    collector: Some(serde_json::from_value(i["collector"].clone())?),
                    function: i["function"].as_str().map(String::from),
                    selectors: serde_json::from_value(
                        i.get("selectors").cloned().unwrap_or(json!([])),
                    )?,
                    verified: Default::default(),
                };
                control::probe(project, a, state, &plan, input, i.clone())?
            }
            "method" => {
                let b = self.current(i)?;
                let binding = binding::restore(self.store, self.config, state, &b)?;
                let host = Host {
                    store: self.store,
                    project: &project.binding(),
                    name: "local",
                    execute: true,
                    artifact: i.get("artifact"),
                    bindings: &[binding],
                };
                let invocation = Invocation {
                    definition: i["definition"].clone(),
                    case: text(i, "case")?.into(),
                    binding_revision: text(i, "binding_revision")?.into(),
                    artifact: i.get("artifact").cloned(),
                    investigation: match i["investigation"].as_str() {
                        Some(id) => Investigation::Existing(project.reference(id)),
                        None => Investigation::New {
                            name: "Measurement".into(),
                            metadata: json!({}),
                        },
                    },
                };
                let worker = host.background(
                    &self.config.data_root,
                    text(a, "request_id")?.into(),
                    invocation,
                )?;
                control::method(state, &worker, self.store)?
            }
            _ => return Err("invalid child".into()),
        };
        let view = project.revision()?;
        let mut v = json!({"status":if out.state=="uncertain"{"uncertain"}else{"terminal"},"phase":out.state,"view":view,"receipt":{"request_id":out.request.id,"run":out.run.id},"data":out.result});
        let checks = read::open(
            &self.config.data_root,
            &project.binding(),
            &json!({"action":"checks","lookup":{"run":out.run.id}}),
        );
        if let Ok(r) = checks {
            v["checks"] = r["data"].clone()
        } else {
            v["checks"] = json!({"status":"unavailable"})
        }
        coverage(&mut v, i);
        Ok(v)
    }
}

/// Keep the outcome of each request separate from workload success. A
/// delivery gap for one output cannot invalidate a complete peer stream.
fn coverage(answer: &mut Value, intent: &Value) {
    let items = intent["observations"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_else(|| std::slice::from_ref(intent));
    let data = &answer["data"];
    let outputs = &answer["checks"]["outputs"];
    let quality = &data["evidence_quality"];
    let mut results = json!({});
    for item in items {
        let key = item["key"].as_str().unwrap_or("result");
        let quantity = item["quantity"]
            .as_str()
            .and_then(|q| outputs["quantities"].get(q));
        let need = item["need"].as_str();
        let source = data.get("collection_source").or_else(|| data.get("source"));
        if let Some(q) = quantity {
            let result = &q["result"];
            results[key] = json!({"quantity":item["quantity"],"coverage":result["coverage"],"value":result["value"],"reason":result["reason"]});
        } else if let Some(need) = need {
            let available = match need {
                "snapshot" | "delta" if intent["kind"] == "observe" => {
                    data["series_count"].as_u64().unwrap_or_default()
                        >= if need == "delta" { 2 } else { 1 }
                }
                "snapshot" | "delta" => {
                    data["resource_sources"]
                        .as_array()
                        .is_some_and(|a| !a.is_empty())
                        && (need == "snapshot" || data["cpu_ns"].is_string())
                }
                "elapsed" => data.get("elapsed_ns").is_some_and(|v| !v.is_null()),
                "exact_count" => {
                    item.get("quantity").is_none()
                        && source.is_some_and(Value::is_string)
                        && data["collection_complete"] == true
                        && quality["schema"] == "php.monitor"
                        && quality["function"].is_string()
                        && quality["function"] == intent["function"]
                        && matches!(
                            quality["status"].as_str(),
                            Some("target_observed" | "target_not_observed")
                        )
                        && quality["matches"].is_u64()
                }
                "profile" | "events" | "intervals" => {
                    source.is_some_and(Value::is_string)
                        && data["collection_complete"] == true
                        && !matches!(
                            quality["status"].as_str(),
                            Some("empty" | "partial" | "not_profiled" | "target_not_observed")
                        )
                }
                _ => false,
            };
            results[key] = json!({"need":need,"coverage":if available{"observed"}else{"unknown"},"source":if matches!(need,"snapshot"|"delta")&&intent["kind"]!="observe"{&data["resource_sources"]}else{source.unwrap_or(&Value::Null)}});
            if available && need == "exact_count" {
                results[key]["value"] = quality["matches"].clone();
                results[key]["function"] = quality["function"].clone();
            }
        } else if item.get("quantity").is_some() {
            results[key] = json!({"quantity":item["quantity"],"coverage":"unknown"});
        }
    }
    if results != json!({}) {
        answer["observations"] = results
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_complete_monitor_can_report_the_named_total_including_zero() {
        let intent = json!({"function":"fold","need":"exact_count"});
        for (status, total) in [("target_observed", 13), ("target_not_observed", 0)] {
            let mut answer = json!({"data":{"collection_source":"code","collection_complete":true,
                "evidence_quality":{"schema":"php.monitor","function":"fold","status":status,"matches":total}}});
            coverage(&mut answer, &intent);
            assert_eq!(answer["observations"]["result"]["value"], total);
            for (field, bad) in [
                ("schema", "v8.sample"),
                ("function", "other"),
                ("status", "empty"),
                ("status", "partial"),
            ] {
                let mut invalid = answer.clone();
                invalid["data"]["evidence_quality"][field] = json!(bad);
                coverage(&mut invalid, &intent);
                assert_eq!(invalid["observations"]["result"]["coverage"], "unknown");
                assert!(invalid["observations"]["result"].get("value").is_none());
            }
            answer["data"]["collection_complete"] = json!(false);
            coverage(&mut answer, &intent);
            assert_eq!(answer["observations"]["result"]["coverage"], "unknown");
        }
    }

    #[test]
    fn completing_a_capture_does_not_prove_a_profile_observed_the_target() {
        for status in ["empty", "partial", "target_not_observed", "not_profiled"] {
            let mut answer = json!({"data":{"collection_source":"code","collection_complete":true,"evidence_quality":{"status":status}}});
            coverage(&mut answer, &json!({"need":"profile"}));
            assert_eq!(answer["observations"]["result"]["coverage"], "unknown");
        }
    }
}
