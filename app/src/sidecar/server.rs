mod groups;
mod receipts;
use super::{execution::Execution, host::Config, *};
use hunin_core::{
    knowledge::{Indexer, Store},
    project::ProjectBinding,
};
use std::{path::PathBuf, sync::Mutex, time::Instant};

pub struct Server {
    pub(super) path: Option<PathBuf>,
    pub(super) worker: PathBuf,
    pub(super) config: Config,
    // keep one worker across requests, without keeping an idle project lease.
    indexer: Mutex<Option<Indexer>>,
}

impl Server {
    pub fn new(path: Option<PathBuf>, worker: PathBuf) -> Result<Self> {
        let config = Config::load(path.as_deref())?;
        Ok(Self {
            path,
            config,
            worker,
            indexer: Mutex::default(),
        })
    }

    pub fn select(&self, name: Option<&str>) -> Result<ProjectBinding> {
        match name {
            Some(id) if self.config.allowed(id) => {
                Ok(Project::discover_binding(&self.config.data_root, id)?)
            }
            Some(_) => Err("project not available".into()),
            None => self.config.select(&json!({})),
        }
    }

    pub fn reader(&self, binding: &ProjectBinding) -> Result<Project> {
        if !self.config.allowed(binding.project_id()) {
            return Err("project not available".into());
        }
        Ok(Project::open_read_only(&self.config.data_root, binding)?)
    }

    pub(super) fn writer(&self, binding: &ProjectBinding) -> Result<Store> {
        let project = Project::open_bound(&self.config.data_root, binding)?;
        let mut slot = self
            .indexer
            .lock()
            .map_err(|_| "index worker unavailable")?;
        if let Some(indexer) = slot.as_ref()
            && indexer.binding() == binding
        {
            let indexer = indexer.clone();
            drop(slot);
            return Ok(indexer.attach(project)?);
        }
        let indexer = Indexer::new(&project)?;
        let previous = slot.replace(indexer.clone());
        drop(slot);
        drop(previous);
        Ok(indexer.attach(project)?)
    }

    pub fn request(&self, operation: &str, a: Value) -> Value {
        self.request_at(operation, a, Instant::now())
    }

    /// count transport queue time against live control acknowledgment.
    pub fn request_at(&self, operation: &str, mut a: Value, received: Instant) -> Value {
        self.execute(operation, &mut a, received)
            .unwrap_or_else(error)
    }

    fn execute(&self, name: &str, a: &mut Value, received: Instant) -> Result<Value> {
        let prepared = prepare(&format!("hunin_{name}"), a)?;
        if name == "guide" {
            return prepared.ok_or("missing guide".into());
        }
        let c = &self.config;
        let root = &c.data_root;
        let action = a["action"].as_str().unwrap_or("");
        if name == "find" {
            match a["catalog"].as_str() {
                Some("roots") => return Ok(complete(json!({"roots":["local"]}))),
                Some("projects") => return c.projects(a),
                _ => (),
            }
        }
        if name == "configure" && action == "create_project" {
            return match prepared {
                Some(r) => Ok(r),
                None => c.create(a),
            };
        }
        if name == "open" && a["lookup"]["action"] == "create_project" {
            let s = State::reader(root, None)?.ok_or("not found")?;
            let r = s
                .receipt(text(&a["lookup"], "request_id")?)?
                .ok_or("not found")?;
            if !c.allowed(text(&r["project"], "project")?) {
                return Err("denied".into());
            }
            return Ok(r);
        }
        let b = match c.select(a) {
            Ok(b) => b,
            Err(_) if a.get("project").is_none() => {
                let mut v = tool_error(
                    "binding_required",
                    "choose a project and resubmit with its binding",
                );
                v["data"] = c.projects(&json!({}))?["data"].clone();
                return Ok(v);
            }
            Err(e) => return Err(e),
        };
        let offline = matches!(action, "purge_retired" | "retire_project")
            || matches!(
                a["lookup"]["action"].as_str(),
                Some("purge_retired" | "retire_project")
            );
        let live = name == "control" && control::is_live(action) && prepared.is_none();
        if !offline && !live && Project::discover_binding(root, b.project_id())? != b {
            return Err("stale_binding".into());
        }
        if let Some(reply) = prepared {
            return Ok(reply);
        }
        let mut reply = match name {
            "find" if a["catalog"] == "custom" => {
                super::only(a, "project catalog cursor")?;
                let mut names = State::reader(root, Some(&b))?
                    .map(|s| s.custom_names(a["cursor"].as_str().unwrap_or("")))
                    .transpose()?
                    .unwrap_or_default();
                let cursor = (names.len() > 64).then(|| names[63].clone());
                names.truncate(64);
                json!({"status":"complete","data":{"custom":names},"cursor":cursor})
            }
            "find" if a["catalog"] == "producers" => c.producers(a)?,
            "find" if a["catalog"] == "groups" || groups::continuation(a).is_some() => {
                self.groups(&b, a)?
            }
            "find" => crate::read::find(root, &b, a)?,
            "open" => self.open(c, &b, a)?,
            "compare" => evidence::compare(&Project::open_read_only(root, &b)?, a)?,
            "plan" => {
                let s = State::reader(root, Some(&b))?;
                let store = Store::new(Project::open_read_only(root, &b)?);
                Execution {
                    config: c,
                    store: &store,
                    state: s.as_ref(),
                }
                .plan(a)?
            }
            "publish" => {
                let store = self.writer(&b)?;
                let p = store.project();
                let r =
                    crate::publication::publish(p, a, c.publisher.as_deref().unwrap_or("local"))?;
                json!({"status":"committed","receipt":r,"view":p.revision()?})
            }
            "control" if live => control::live(root, &b, a, received)?,
            _ => self.write(c, &b, name, a)?,
        };
        if name == "find"
            && let Some(reasons) = reply.get_mut("reasons").and_then(Value::as_array_mut)
            && reasons
                .iter()
                .any(|r| r == "index lag" || r == "index unavailable")
            && let Ok(slot) = self.indexer.try_lock()
            && let Some(worker) = slot.as_ref().filter(|i| i.binding() == &b)
            && let Some(reason) = worker.failure()
        {
            reasons.push(json!(reason));
        }
        if reply.get("control").is_some() {
            let mut controls = reply
                .pointer("/data/controls")
                .or_else(|| reply.get("control"))
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            for item in &mut controls {
                item["arguments"]["project"] = json!(b);
            }
            if let Some(first) = controls.first() {
                reply["control"] = first.clone()
            } else {
                reply.as_object_mut().unwrap().remove("control");
            }
            reply["data"]["controls"] = json!(controls);
        }
        if matches!(
            reply["status"].as_str(),
            Some("accepted" | "pending" | "uncertain")
        ) && reply["receipt"]["request_id"].is_string()
        {
            reply["next"] = json!({"name":"hunin_open","arguments":{"project":b,"lookup":{"request_id":reply["receipt"]["request_id"]}}});
        }
        reply["project"] = json!(b);
        Ok(reply)
    }
    fn open(&self, c: &Config, b: &ProjectBinding, a: &Value) -> Result<Value> {
        let root = &c.data_root;
        if matches!(
            a["action"].as_str(),
            Some("http" | "functions" | "callers" | "measurements" | "hotspots" | "evidence")
        ) {
            return profile::open(&Project::open_read_only(root, b)?, a);
        }
        if matches!(a["action"].as_str(), Some("select" | "ratio" | "series")) {
            return evidence::calculate(&Project::open_read_only(root, b)?, a);
        }
        let lookup = &a["lookup"];
        if a.get("ref").is_none()
            && a["action"].as_str().is_none_or(|t| t == "detail")
            && let Some(s) = State::reader(root, Some(b))?
        {
            if let Some(id) = lookup["coordination"].as_str() {
                return jobs::progress(&s, id);
            }
            if let Some(id) = lookup["request_id"].as_str()
                && let Some(mut r) = jobs::wait(&s, id, a["wait_ms"].as_u64().unwrap_or(0))?
            {
                only(lookup, "request_id action")?;
                r = self.resolve(&s, b, id, r)?;
                if let Some(action) = lookup.get("action")
                    && r["receipt"]["action"] != *action
                {
                    return Err("not found".into());
                }
                if r["receipt"]["action"] == "stage_sdk" {
                    workspace::replay(&s, &mut r)?;
                }
                return Ok(r);
            }
        }
        Ok(crate::read::open(root, b, a)?)
    }
    pub(super) fn write(
        &self,
        c: &Config,
        b: &ProjectBinding,
        name: &str,
        a: &Value,
    ) -> Result<Value> {
        let root = &c.data_root;
        let id = text(a, "request_id")?;
        let action = a["action"].as_str().unwrap_or("");
        if name == "save"
            && let Some(s) = State::reader(root, Some(b))?
            && let Some(digest) = s.digest(name, id)?
        {
            if digest != state::request_digest(name, a)? {
                return Err("conflict: request key already reserved".into());
            }
            let prior = s
                .receipt(id)?
                .ok_or("conflict: request reservation changed")?;
            return self.resolve(&s, b, id, prior);
        }
        let mut s = State::writer(root, Some(b))?;
        // a rejected group must never leave executable unstarted children.
        // existing submissions resolve before any current file inspection.
        if name == "measure"
            && a["intent"]["kind"] == "producer"
            && c.direct_replay(&s, id, &a["intent"])?
        {
            let prior = s
                .receipt(id)?
                .ok_or("conflict: request reservation changed")?;
            return self.resolve(&s, b, id, prior);
        }
        let mut queued = None;
        if name == "measure" && s.receipt(id)?.is_none() {
            let store = Store::new(Project::open_read_only(root, b)?);
            if a["intent"]["kind"] == "profile" {
                jobs::profile::validate(&store, &a["intent"])?;
            } else {
                let execution = Execution {
                    config: c,
                    store: &store,
                    state: Some(&s),
                };
                if a["intent"]["kind"] == "custom" {
                    let pin = execution.pin_custom(&a["intent"])?;
                    let args = queued.insert(a.clone());
                    args["custom_inputs"] = pin;
                } else {
                    execution.validate(&a["intent"], true)?;
                }
            }
        }
        if let Some(mut prior) = s.reserve(name, a)? {
            if name == "maintain"
                && action == "purge_retired"
                && prior["status"] == "committed"
                && prior["limits"]["host_cleanup"] == "pending"
            {
                return Ok(s.finish_purge(id, prior["receipt"].take()));
            }
            if name == "measure"
                && let Some(ms) = a["wait_ms"].as_u64().filter(|ms| *ms > 0)
                && matches!(prior["status"].as_str(), Some("pending" | "accepted"))
            {
                prior = jobs::wait(&s, id, ms)?.unwrap_or(prior);
            }
            if action == "stage_sdk" {
                workspace::replay(&s, &mut prior)?
            }
            return self.resolve(&s, b, id, prior);
        }
        let result = (|| -> Result<Value> {
            if name == "maintain" {
                // finish pending writes before explicit maintenance or an exclusive lease.
                let mut slot = self
                    .indexer
                    .lock()
                    .map_err(|_| "index worker unavailable")?;
                if slot.as_ref().is_some_and(|i| i.binding() == b) {
                    slot.take();
                }
                return admin::admin(root, b, a, &mut s);
            }
            if name == "measure" {
                // check write access before admission. the detached owner indexes its commits.
                if a["intent"]["kind"] != "profile" {
                    Project::open_bound(root, b)?;
                }
                return jobs::submit(self, &s, queued.as_ref().unwrap_or(a));
            }
            let store = self.writer(b)?;
            let p = store.project();
            match name {
                "configure" if action == "edit_project" => admin::edit(p, a),
                "control" if action == "continue" => jobs::control(self, &s, a),
                "control" => control::control(p, a, &s),
                "configure" if matches!(action, "stage_sdk" | "release_sdk") => {
                    if a["action"] == "stage_sdk" && a["details"].get("context").is_some() {
                        let preview = binding::context::preview(c, &a["details"])?;
                        if preview["status"] != "complete" {
                            return Ok(preview);
                        }
                        let mut stage = a.clone();
                        stage["details"]["context"] = preview["data"]["context"].clone();
                        stage["details"]["runtime"] = preview["data"]["runtime"].clone();
                        workspace::stage(p, &stage, &s)
                    } else {
                        workspace::stage(p, a, &s)
                    }
                }
                "configure" if action == "edit_context" => {
                    workspace::edit_context(c, &s, &a["details"])
                }
                "configure" => binding::configure(c, &store, &s, a),
                "save" => {
                    let digest = s.digest(name, id)?.ok_or("missing request reservation")?;
                    contribution::save(&store.for_submission(id, digest)?, a)
                }
                _ => Err("unknown tool".into()),
            }
        })();
        let mut r = match result {
            Ok(v) if name == "measure" || (name == "maintain" && action == "purge_retired") => {
                return Ok(v);
            }
            Ok(v) => v,
            Err(e) => error(e),
        };
        if r["status"] == "complete" {
            r["status"] = json!("committed")
        }
        r["receipt"]["request_id"] = json!(id);
        if !action.is_empty() {
            r["receipt"]["action"] = json!(action)
        }
        Ok(s.acknowledge(id, r))
    }
}

impl Server {
    pub fn request_id(&self, binding: &ProjectBinding, prefix: &str) -> Result<String> {
        if self.select(Some(binding.project_id()))? != *binding {
            return Err("stale_binding".into());
        }
        State::reader(&self.config.data_root, Some(binding))?
            .ok_or("request not found")?
            .request_id(prefix)
    }
}
