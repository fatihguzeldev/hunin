//! run a named workload without a method registration. clients choose a name
//! and observations. executable paths and native arguments stay on the host.
use super::{Program, Record, control};
use crate::{
    probe::ProbeInput,
    sidecar::{
        Result, State,
        host::{Config, Producer},
        only,
        state::fingerprint,
        text,
    },
};
use hunin_core::{control::RequestOutcome, project::Project};
use serde_json::{Value, json};

impl Config {
    pub(in crate::sidecar) fn producers(&self, a: &Value) -> Result<Value> {
        only(a, "project catalog filters")?;
        let Some(filter) = a.get("filters") else {
            return Ok(super::super::complete(
                json!({"producers":self.producers.keys().collect::<Vec<_>>()}),
            ));
        };
        only(filter, "producer")?;
        let name = text(filter, "producer")?;
        let producer = self.producers.get(name).ok_or("unknown producer")?;
        let mut data = match producer {
            Producer::Probe(p) => json!({"probe":p,"default_collector":p.default_collector()?,
                "collectors":p.collectors().iter().map(|c|c.describe()).collect::<Vec<_>>()}),
            Producer::Native(p) => {
                json!({"probe":{"language":p.language,"executable":p.executable,"profile":true,"scope":"native command, root process only","timeout_ms":p.timeout_ms}})
            }
            Producer::Capture { capture, .. } => {
                json!({"capture":capture,"http_supported":*capture==hunin_runtimes::RuntimeKind::Node})
            }
            Producer::Import { parser } => {
                return Ok(super::super::complete(json!({"parser":parser})));
            }
        };
        data["producer"] = json!(name);
        data["digest"] = json!(fingerprint(&serde_json::to_value(producer)?));
        data["request_id"] = json!(Project::new_id()?);
        Ok(super::super::complete(data))
    }
    pub(super) fn producer(&self, i: &Value) -> Result<&Producer> {
        let producer = self
            .producers
            .get(text(i, "producer")?)
            .ok_or("unknown producer")?;
        if text(i, "digest")? != fingerprint(&serde_json::to_value(producer)?) {
            return Err("stale_binding: producer settings changed".into());
        }
        if text(i, "input")?.len() > 256 {
            return Err("input exceeds 256 bytes".into());
        }
        if let Some(f) = i.get("function")
            && (f.as_str().is_none() || text(i, "function")?.len() > 256)
        {
            return Err("invalid function".into());
        }
        let keys = "kind producer digest input";
        match producer {
            Producer::Probe(plan) => {
                only(i, &format!("{keys} collector function"))?;
                plan.select(
                    serde_json::from_value(i["collector"].clone())?,
                    i["function"].as_str(),
                )?;
            }
            Producer::Native(_) => only(i, keys)?,
            Producer::Capture { capture, .. } => {
                only(i, &format!("{keys} function expected http"))?;
                if let Some(http) = i.get("http")
                    && (!http.is_boolean() || *capture != hunin_runtimes::RuntimeKind::Node)
                {
                    return Err("http requires a node capture and a boolean".into());
                }
            }
            Producer::Import { .. } => return Err("use import for retained artifacts".into()),
        }
        Ok(producer)
    }
}

pub(super) fn run(
    config: &Config,
    project: &Project,
    state: &State,
    a: &Value,
) -> Result<RequestOutcome> {
    let i = &a["intent"];
    let input = text(i, "input")?.to_owned();
    let program = match config.producer(i)? {
        Producer::Probe(plan) => {
            return control::probe(
                project,
                a,
                state,
                plan,
                ProbeInput {
                    input,
                    collector: serde_json::from_value(i["collector"].clone())?,
                    function: i["function"].as_str().map(String::from),
                    selectors: vec![],
                    verified: Default::default(),
                },
                Value::Null,
            );
        }
        Producer::Native(n) => {
            let controller = hunin_core::control::Controller::new(project.clone());
            let accepted = n.submit(
                &controller,
                project.binding(),
                text(a, "request_id")?.into(),
                input,
            )?;
            if !accepted.newly_accepted {
                return Ok(accepted.outcome);
            }
            let peer = state.peer()?;
            let job = controller.dispatch(&accepted.outcome.request)?;
            let job = &job;
            return control::drive_job(project, state, job, "running", move |stop| {
                let mut published = Ok(());
                n.execute(project, &controller, job, Some(stop), |exit| {
                    published = peer.record(
                        &job.request.id,
                        &json!({
                            "status":"pending","phase":"finalizing","data":exit,
                            "receipt":{"request_id":job.request.id,"run":job.run.id}
                        }),
                    );
                })?;
                published
            });
        }
        Producer::Capture {
            capture,
            executable,
            workload,
            xdebug_extension,
        } => Program::Runtime {
            runtime: serde_json::to_value(capture)?
                .as_str()
                .ok_or("expected runtime name")?
                .to_owned(),
            executable: executable.clone(),
            workload: workload.clone(),
            directory: workload.parent().ok_or("invalid workload")?.to_owned(),
            arguments: vec![],
            xdebug_extension: xdebug_extension.clone(),
            timeout_ms: 60_000,
        },
        Producer::Import { .. } => return Err("expected executable producer".into()),
    };
    Record {
        input: Some(input),
        investigation: None,
        program,
    }
    .run(project, state, a)
}
