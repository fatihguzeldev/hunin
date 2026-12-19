use super::Execution;
use crate::{
    needs, read,
    sidecar::{Result, State, binding, control, import, only, text, tools},
};
use serde_json::{Value, json};

pub(super) enum Resolved {
    Method(Value),
    OneOff(Value),
    Observe,
    Producer,
    Import,
    Ordered,
    Record(Box<super::Record>),
}

impl Execution<'_> {
    fn current(&self, state: &State, i: &Value) -> Result<Value> {
        let b = state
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
                return Err("stale_binding: intent differs from binding".into());
            }
        }
        Ok(b)
    }

    pub fn validate(&self, i: &Value, verify: bool) -> Result<()> {
        self.resolve(i, verify).map(drop)
    }

    pub(super) fn resolve(&self, i: &Value, verify: bool) -> Result<Resolved> {
        let kind = text(i, "kind")?;
        if i.get("lifetime")
            .is_some_and(|v| v != "background" && v != "foreground")
        {
            return Err("invalid lifetime".into());
        }
        match kind {
            "method" | "one_off" => {
                let state = self.state.ok_or("binding_required")?;
                let b = self.current(state, i)?;
                if kind == "method" {
                    only(
                        i,
                        "kind definition case binding_revision investigation lifetime observations quantity need population boundary requirements artifact",
                    )?;
                    if verify {
                        binding::restore(self.store, self.config, state, &b)?;
                    }
                    Ok(Resolved::Method(b))
                } else {
                    control::manual_release(i)?;
                    if verify {
                        let plan = binding::approved(self.config, state, &b)?;
                        binding::validate_probe(&plan, i)?;
                    }
                    Ok(Resolved::OneOff(b))
                }
            }
            "producer" => {
                self.config.producer(i)?;
                Ok(Resolved::Producer)
            }
            "record" => Ok(Resolved::Record(Box::new(super::Record::from_intent(i)?))),
            "observe" => {
                let instance = control::validate_observe(i)?;
                if verify
                    && !instance
                        .same_instance(&hunin_platforms::process::inspect_identity(instance.pid)?)
                {
                    return Err("stale_binding".into());
                }
                Ok(Resolved::Observe)
            }
            "import" => import::validate(self.store, i).map(|()| Resolved::Import),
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
                    if !hunin_core::control::is_sidecar_request_id(key) || !keys.insert(key) {
                        return Err("invalid or duplicate trial key".into());
                    }
                    if t["intent"]["kind"] == "ordered" || t["intent"]["release"] == "manual" {
                        return Err(
                            "ordered trials must be independent automatic measurements".into()
                        );
                    }
                    tools::validate(
                        "hunin_measure",
                        &json!({"project":self.store.project().binding(),"request_id":key,"intent":t["intent"]}),
                    )?;
                    self.validate(&t["intent"], verify)?;
                }
                Ok(Resolved::Ordered)
            }
            _ => Err("unknown measurement kind".into()),
        }
    }
}
