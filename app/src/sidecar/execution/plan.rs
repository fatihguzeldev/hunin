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
            details["digest"] = json!(workspace::binding_digest(state, source)?);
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

    fn observe(p: &Value) -> Result<Value> {
        only(&p["target"], "pid mode start_identity")?;
        let pid = p["target"]["pid"]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .ok_or("target pid")?;
        let target = serde_json::to_value(crate::borrowed::inspect_process(pid)?)?;
        if p["target"]
            .get("start_identity")
            .is_some_and(|s| s != &target["start_identity"])
        {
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
        let view = self.store.project().revision()?;
        let mut result = self.plan_at(a, view)?;
        result["view"] = json!(view);
        Ok(result)
    }

    fn plan_at(&self, a: &Value, view: u64) -> Result<Value> {
        if a["details"].get("context").is_some() || a["details"].get("custom").is_some() {
            only(a, "project details verify_inputs")?;
            let d = &a["details"];
            if d.get("custom").is_some() {
                only(d, "custom")?;
                return self.preview_custom(text(d, "custom")?, a["verify_inputs"] == true);
            }
            only(d, "language runtime browser context")?;
            if a["verify_inputs"] != true {
                return Ok(json!({"status":"incomplete","missing":["verify_inputs"]}));
            }
            return binding::context::preview(self.config, d);
        }
        let mut request = a.clone();
        let revision = request.as_object_mut().unwrap().remove("binding_revision");
        let p = needs::proposal(&request)?;
        if revision.is_some()
            && (p.get("method").is_none()
                || p.get("case").is_none()
                || p["details"].get("producer").is_some())
        {
            return Err("select a method and case for binding_revision".into());
        }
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
        let mut methods = Vec::new();
        let mut exhausted = true;
        if let Some(method) = p.get("method") {
            methods.extend(read::active_method(self.store, view, method)?);
        } else if let Some(selected) = needs::selector(&p)? {
            exhausted = self.store.visit_capabilities(view, |entry| {
                let method = read::method_at(entry, view);
                if selected(&method) {
                    if methods.len() == 64 {
                        return false;
                    }
                    methods.push(method);
                }
                true
            })?;
        }
        let mut v = needs::plan(&p, &methods)?;
        // a method can supply candidates for many observations. keep the
        // same set across observations when narrowing the response.
        while !methods.is_empty()
            && p.get("method").is_none()
            && serde_json::to_vec(&v)?.len() > crate::sidecar::MAX_BYTES - 4096
        {
            exhausted = false;
            methods.truncate(methods.len() / 2);
            v = needs::plan(&p, &methods)?;
        }
        if !exhausted {
            v["status"] = json!("incomplete");
            v["missing"] = json!(["method"]);
            v["data"]["proposal"] = p.clone();
            v["reasons"] = json!(["capability limit"]);
            v["data"]["more"] = json!({"name":"hunin_find","arguments":{"project":b,"catalog":"capabilities","mode":"browse"}});
            v["next"] = v["data"]["more"].clone();
            if v["data"]["joint"]["eligible"] != true {
                v["data"]["joint"] = json!({"eligible":null});
            }
            for item in v["data"]["observations"]
                .as_object_mut()
                .unwrap()
                .values_mut()
            {
                item.as_object_mut().unwrap().remove("missing");
            }
            return Ok(v);
        }
        let verify = a["verify_inputs"] == true;
        let d = &p["details"];
        let source = &d["producer"];
        let i = if p["target"].get("pid").is_some()
            || matches!(p["target"]["mode"].as_str(), Some("observe" | "attach"))
        {
            if !verify {
                v["status"] = json!("incomplete");
                v["missing"] = json!(["verify_inputs"]);
                return Ok(v);
            }
            Self::observe(&p)?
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
            let mut bindings = self
                .state
                .map(|s| {
                    s.methods(
                        &m["ref"],
                        text(&p, "case")?,
                        revision.as_ref().and_then(Value::as_str),
                    )
                })
                .transpose()?
                .unwrap_or_default();
            if bindings.len() > 1 {
                let ids = bindings
                    .iter()
                    .take(64)
                    .map(|b| &b["binding_revision"])
                    .collect::<Vec<_>>();
                v["status"] = json!("incomplete");
                v["missing"] = json!(["binding_revision"]);
                v["data"]["choices"] = json!({"binding_revision":ids});
                v["data"]["bindings"] = Value::Array(bindings.iter().take(64)
                    .map(|b| json!({"binding_revision":b["binding_revision"],"producer":b["source"]}))
                    .collect());
                v["data"]["more_bindings"] = json!(bindings.len() > 64);
                return Ok(v);
            }
            let Some(found) = bindings.pop() else {
                if revision.is_some() {
                    return Err("stale_binding".into());
                }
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
        // a direct observation just resolved its target. ordered trials supply their own.
        if let Err(e) = self.validate(&i, verify && i["kind"] != "observe") {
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
