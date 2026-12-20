//! a named workspace stays editable. each admission selects one immutable input set.
use super::{Execution, Result, binding, control, text};
use crate::{
    probe::{ProbeInput, ProbePlan},
    sidecar::{complete, only, state::fingerprint, workspace},
};
use hunin_core::{control::RequestOutcome, project::Project};
use serde_json::{Value, json};

impl Execution<'_> {
    fn named(&self, name: &str) -> Result<Value> {
        self.state
            .ok_or("no custom workspaces")?
            .named(name)?
            .ok_or_else(|| "custom workspace not found".into())
    }

    fn custom_plan(&self, item: &Value) -> Result<(ProbePlan, String, Value)> {
        let state = self.state.ok_or("missing workspace")?;
        let producer = &item["producer"];
        let (current, path) = workspace::resolve(state, producer)?;
        if current != *item {
            return Err("stale_binding: workspace changed".into());
        }
        let plan = binding::runtime::probe(self.config, item, path)?;
        let tree = workspace::fingerprint(state, producer)?;
        let files = binding::files(&plan)?;
        let pin = json!({"workspace":item["workspace"],"revision":item["revision"],"digest":tree,"plan":fingerprint(&files)});
        Ok((plan, tree, pin))
    }

    pub(super) fn preview_custom(&self, name: &str, verify: bool) -> Result<Value> {
        let mut item = self.named(name)?;
        if !verify {
            item.as_object_mut().unwrap().remove("digest");
            item["effects"] = json!({"readiness":"unchecked"});
            return Ok(complete(item));
        }
        let (plan, tree, pin) = match self.custom_plan(&item) {
            Ok(v) => v,
            Err(e) => {
                return Ok(
                    json!({"status":"incomplete","missing":["context"],"reasons":[e.to_string()],"data":{"revision":item["revision"]}}),
                );
            }
        };
        item["digest"] = json!(tree);
        item["scope"] = json!(
            "declared input files and selected tools; dynamic dependencies are not exhaustively tracked"
        );
        item["collectors"] = json!(
            plan.collectors()
                .iter()
                .map(|v| v.describe())
                .collect::<Vec<_>>()
        );
        item["effects"] = json!({"runs":1,"readiness":"verified","build":plan.context.as_ref().is_some_and(|c|c.compiler.is_some()),"writes":"private scratch and evidence; project code runs with your permissions"});
        let mut v = complete(item);
        v["next"] = json!({"name":"hunin_measure","arguments":{"project":self.store.project().binding(),"request_id":Project::new_id()?,"intent":{"kind":"custom","name":name,"input":name,"digest":fingerprint(&pin)}}});
        Ok(v)
    }

    pub(in crate::sidecar) fn pin_custom(&self, i: &Value) -> Result<Value> {
        if let Some(lifetime) = i.get("lifetime")
            && lifetime != "background"
            && lifetime != "foreground"
        {
            return Err("invalid lifetime".into());
        }
        only(
            i,
            "kind name input collector function schemas quantities checks selectors release investigation lifetime digest",
        )?;
        let (plan, _, pin) = self.custom_plan(&self.named(text(i, "name")?)?)?;
        if i.get("digest").is_some_and(|d| d != &fingerprint(&pin)) {
            return Err("stale_binding: custom inputs changed".into());
        }
        control::manual_release(i)?;
        observation(i)?;
        binding::validate_probe(&plan, i)?;
        Ok(pin)
    }

    pub(super) fn run_custom(&self, a: &Value) -> Result<RequestOutcome> {
        let i = &a["intent"];
        let project = self.store.project();
        let (mut plan, digest, pin) = self.custom_plan(&self.named(text(i, "name")?)?)?;
        if a["custom_inputs"] != pin {
            return Err("stale_binding: custom inputs changed after admission".into());
        }
        let copy = workspace::private_copy(project, &plan.workload, &digest)?;
        plan.workload = copy
            .path()
            .join(plan.workload.file_name().ok_or("missing entry")?);
        let mut intent = i.clone();
        intent["digest"] = json!(fingerprint(&pin));
        control::probe(
            project,
            a,
            self.state.ok_or("missing workspace")?,
            &plan,
            observation(i)?,
            intent,
        )
    }
}

fn observation(i: &Value) -> Result<ProbeInput> {
    let input = text(i, "input")?;
    if input.len() > 256 {
        return Err("input exceeds 256 bytes".into());
    }
    Ok(ProbeInput {
        input: input.into(),
        collector: serde_json::from_value(i["collector"].clone())?,
        function: i
            .get("function")
            .map(|_| text(i, "function").map(String::from))
            .transpose()?,
        selectors: i
            .get("selectors")
            .cloned()
            .map(serde_json::from_value)
            .transpose()?
            .unwrap_or_default(),
        verified: Default::default(),
    })
}
