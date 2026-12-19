use super::Execution;
use crate::{
    needs, read,
    sidecar::{Result, binding, complete, contribution, host::Producer, only, text, workspace},
};
use hunin_core::project::Project;
use serde_json::{Value, json};

fn ordered(p: &Value) -> Result<Value> {
    only(p, "trials")?;
    let mut items = vec![];
    for t in p["trials"].as_array().ok_or("trials")? {
        let mut trial = t.clone();
        if !trial.is_object() {
            return Err("expected trial object".into());
        }
        if t.get("request_id").is_none() {
            trial["request_id"] = json!(Project::new_id()?);
        }
        items.push(trial);
    }
    Ok(json!({"kind":"ordered","trials":items,"limits":{"runs":items.len()}}))
}

impl Execution<'_> {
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
            if let Err(e) = binding::verify_runtime(self.config, state, source) {
                v["status"] = json!("incomplete");
                v["missing"] = json!([e.to_string()]);
                return Ok(v);
            }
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

    fn observe(&self, p: &Value) -> Result<Value> {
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
        let schedule = p["details"]
            .get("limits")
            .cloned()
            .unwrap_or(json!({"count":2,"interval_ms":100}));
        Ok(json!({"kind":"observe","target":target,"observations":obs,"schedule":schedule}))
    }

    pub fn plan(&self, a: &Value) -> Result<Value> {
        let p = needs::proposal(a)?;
        let project = self.store.project();
        let b = project.binding();
        if let Some(from) = p.get("from_run") {
            only(&p, "from_run key")?;
            let data = contribution::preview(self.store, &b, text(&p, "key")?, from)?;
            return Ok(if data["invalid"].is_null() {
                complete(data)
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
            self.observe(&p)?
        } else if p.get("trials").is_some() {
            ordered(&p)?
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
                if let Some(Producer::Probe(plan)) =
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
        v["data"]["effects"] = json!({
            "runs": i["trials"].as_array().map_or(1, Vec::len),
            "readiness": if verify {"verified"} else {"unchecked"},
            "lifetime": "background",
            "cost": "unknown",
            "writes": "project evidence",
            "cleanup": "owned process and scratch",
            "checks": i["checks"]
        });
        if i["kind"] == "observe" {
            v["data"]["effects"]["cleanup"] =
                json!("detach only. the existing process remains alive");
            v["data"]["effects"]["schedule"] = i["schedule"].clone();
        }
        v["next"] = json!({"name":"hunin_measure","arguments":{"project":b,"request_id":Project::new_id()?,"intent":i}});
        Ok(v)
    }
}
