mod coverage;
mod plan;
mod producer;
mod record;
mod resolve;
pub use record::{Program, Record};

use super::{Result, State, binding, control, host::Config, import, text};
use crate::{
    measurements::{Host, Invocation},
    probe::ProbeInput,
    read,
};
pub(super) use coverage::coverage;
use hunin_core::{control::Investigation, knowledge::Store};
use resolve::Resolved;
use serde_json::{Value, json};

pub(super) struct Execution<'a> {
    pub config: &'a Config,
    pub store: &'a Store,
    pub state: Option<&'a State>,
}
impl Execution<'_> {
    pub fn run(&self, a: &Value) -> Result<Value> {
        match self.execute(a) {
            Ok(reply) => Ok(reply),
            Err(error) => {
                // after dispatch, a collector error must not replace the
                // durable outcome with a new argument error in the journal.
                let id = text(a, "request_id")?;
                let state = self.state.ok_or("missing journal")?;
                let Some(phase) = state.get("phase", id)? else {
                    return Err(error);
                };
                let project = self.store.project();
                let outcome =
                    hunin_core::control::Controller::new(project.clone()).recorded_request(id)?;
                if phase["run"] != outcome.run.id {
                    return Err(error);
                }
                let mut reply = control::response(&outcome);
                if reply["status"] == "pending" {
                    reply["status"] = json!("uncertain");
                    reply["phase"] = json!("owner_lost");
                    reply["control"] = json!([{"name":"hunin_control","arguments":{"launch":id,"run":outcome.run.id,"action":"recover"}}]);
                }
                reply["view"] = json!(project.revision()?);
                coverage(&mut reply, &a["intent"]);
                Ok(reply)
            }
        }
    }

    fn execute(&self, a: &Value) -> Result<Value> {
        let state = self.state.ok_or("missing journal")?;
        let project = self.store.project();
        let i = &a["intent"];
        let out = match self.resolve(i, false)? {
            Resolved::Producer => producer::run(self.config, project, state, a)?,
            Resolved::Record(record) => record.run(project, state, a)?,
            Resolved::Observe => {
                let mut v = control::observe(project, a, state)?;
                v["view"] = json!(project.revision()?);
                coverage(&mut v, i);
                return Ok(v);
            }
            Resolved::Import => import::run(self.store, a)?,
            Resolved::OneOff(b) => {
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
            Resolved::Method(b) => {
                let binding = binding::restore(self.store, self.config, state, &b)?;
                let host = Host {
                    store: self.store,
                    project: &project.binding(),
                    name: "local",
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
            Resolved::Ordered => return Err("invalid child".into()),
        };
        let mut v = launch_report(&self.config.data_root, project, &out)?;
        coverage(&mut v, i);
        Ok(v)
    }
}

pub(super) fn launch_report(
    root: &std::path::Path,
    project: &hunin_core::project::Project,
    out: &hunin_core::control::RequestOutcome,
) -> Result<Value> {
    let mut v = control::response(out);
    v["view"] = json!(project.revision()?);
    v["checks"] = match read::open(
        root,
        &project.binding(),
        &json!({"action":"checks","lookup":{"run":out.run.id}}),
    ) {
        Ok(mut answer) => answer["data"].take(),
        Err(_) => json!({"status":"unavailable"}),
    };
    Ok(v)
}
