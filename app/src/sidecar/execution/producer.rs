//! run a named workload without a method registration. clients choose a name
//! and observations. executable paths and native arguments stay on the host.
use super::{Program, Record, control};
use crate::{
    probe::ProbeInput,
    sidecar::{
        Result, State, binding,
        host::{Config, Producer},
        only,
        state::{self, fingerprint},
        text,
    },
};
use hunin_core::{control::RequestOutcome, project::Project};
use serde_json::{Value, json};

#[derive(serde::Deserialize)]
#[serde(untagged)]
pub enum DirectProbe {
    Sdk(Box<crate::probe::ProbePlan>),
    Native(crate::direct::NativeCommand),
}

impl DirectProbe {
    pub fn measure(
        self,
        root: &std::path::Path,
        project: &Project,
        id: String,
        input: String,
    ) -> Result<RequestOutcome> {
        let binding = project.binding();
        let controller = hunin_core::control::Controller::new(project.clone());
        controller.request_key(&id)?;
        // claim the same host key as other writes before the project can launch.
        // retries read the original outcome without inspecting changed inputs.
        let journal = State::writer(root, Some(&binding))?;
        if let Some(original) = journal.digest("direct", &id)? {
            let producer = match self {
                Self::Sdk(p) => Producer::Probe(p),
                Self::Native(p) => Producer::Native(p),
            };
            if state::request_digest("direct", &producer.direct_request(&id, &input))? != original {
                return Err("conflict: request key already reserved".into());
            }
            let proof = journal
                .get("submission", &id)?
                .ok_or("missing submission proof")?;
            return controller
                .matching_submission(&id, &serde_json::from_value(proof)?)?
                .ok_or_else(|| "conflict: request key already reserved".into());
        }
        let (producer, intent) = match self {
            Self::Sdk(p) => {
                let intent = p.launch_intent(
                    project,
                    ProbeInput {
                        input: input.clone(),
                        collector: None,
                        function: None,
                        selectors: vec![],
                        verified: Default::default(),
                    },
                    Value::Null,
                )?;
                (Producer::Probe(p), intent)
            }
            Self::Native(p) => {
                let intent = p.launch_intent(input.clone())?;
                (Producer::Native(p), intent)
            }
        };
        let proof = intent.digest()?;
        let replay = || -> Result<RequestOutcome> {
            controller
                .matching_submission(&id, &proof)?
                .ok_or_else(|| "conflict: request key already reserved".into())
        };
        if journal.digest("measure", &id)?.is_some() {
            return replay();
        }
        let args = producer.direct_request(&id, &input);
        let digest = producer.digest()?;
        let prior = journal.reserve_with("direct", &args, |s| {
            s.put("submission", &id, &json!(proof))?;
            s.put("input", &id, &json!(digest))?;
            Ok(None)
        })?;
        if prior.is_some() {
            return replay();
        }
        Ok(match producer {
            Producer::Probe(p) => p.measure(project, binding, id, input)?,
            Producer::Native(p) => p.measure(project, binding, id, input)?,
            _ => unreachable!(),
        })
    }
}

impl Producer {
    fn direct_request(&self, id: &str, input: &str) -> Value {
        json!({"request_id":id,"plan":self,"input":input})
    }

    fn recording(&self) -> Result<Record> {
        let program = match self {
            Self::Native(n) if n.executable.is_absolute() => Program::Native(n.clone()),
            Self::Capture {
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
            _ => return Err("expected a recording producer".into()),
        };
        Ok(Record {
            context: None,
            input: None,
            investigation: None,
            program,
        })
    }

    fn digest(&self) -> Result<String> {
        match self {
            Self::Probe(plan) => Ok(fingerprint(&binding::files(plan)?)),
            _ => self.recording()?.producer_digest(),
        }
    }

    pub(super) fn verify(&self, intent: &Value) -> Result<()> {
        let digest = self
            .digest()
            .map_err(|_| "stale_binding: cannot verify producer inputs")?;
        if text(intent, "digest")? != digest {
            return Err("stale_binding: producer settings or inputs changed".into());
        }
        Ok(())
    }
}

impl Config {
    pub(in crate::sidecar) fn direct_replay(
        &self,
        journal: &State,
        id: &str,
        i: &Value,
    ) -> Result<bool> {
        let Some(original) = journal.digest("direct", id)? else {
            return Ok(false);
        };
        let producer = self.producer(i)?;
        let args = producer.direct_request(id, text(i, "input")?);
        if i.get("collector").is_some()
            || i.get("function").is_some()
            || state::request_digest("direct", &args)? != original
            || journal.get("input", id)?.as_ref() != Some(&i["digest"])
        {
            return Err("conflict: request key already reserved".into());
        }
        Ok(true)
    }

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
        // keep the catalog readable when an input is missing. only a
        // complete snapshot can authorize a new execution.
        match producer.digest() {
            Ok(digest) => data["digest"] = json!(digest),
            Err(_) => data["missing"] = json!(["producer inputs"]),
        }
        data["request_id"] = json!(Project::new_id()?);
        Ok(super::super::complete(data))
    }
    pub(super) fn producer(&self, i: &Value) -> Result<&Producer> {
        let producer = self
            .producers
            .get(text(i, "producer")?)
            .ok_or("unknown producer")?;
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
        let digest = text(i, "digest")?;
        if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("invalid producer digest".into());
        }
        Ok(producer)
    }
}

pub(super) fn run(
    producer: &Producer,
    project: &Project,
    state: &State,
    a: &Value,
) -> Result<RequestOutcome> {
    let i = &a["intent"];
    let input = text(i, "input")?.to_owned();
    let mut record = match producer {
        Producer::Probe(plan) => {
            producer.verify(i)?;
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
            producer.verify(i)?;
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
        Producer::Capture { .. } => producer.recording()?,
        Producer::Import { .. } => return Err("expected executable producer".into()),
    };
    record.input = Some(input);
    record.run(project, state, a)
}
