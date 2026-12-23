//! Script IDs and numeric execution context IDs are local to a DevTools
//! session. Each worker has its own session, script table and call tree.
use super::LIMIT;
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

pub(super) struct World {
    pub session: Option<String>,
    pub binding: Value,
    pub pending: Option<(u32, &'static str)>,
    pub error: Option<String>,
    pub announced: bool,
    pub report: Option<Value>,
    context: Option<i64>,
    scripts: HashMap<String, Value>,
    parsed: HashSet<String>,
}

impl World {
    pub fn new(session: Option<String>, binding: Value) -> Self {
        Self {
            session,
            binding,
            context: None,
            pending: None,
            error: None,
            announced: false,
            report: None,
            scripts: HashMap::new(),
            parsed: HashSet::new(),
        }
    }

    pub fn advance(
        &mut self,
        method: &str,
        mut reply: Value,
        at: u64,
    ) -> Result<Option<&'static str>> {
        ensure!(reply["result"].is_object(), "DevTools rejected {method}");
        match method {
            "Runtime.enable" => {
                ensure!(
                    self.context.is_some(),
                    "selected execution context unavailable"
                );
                Ok(Some("Debugger.enable"))
            }
            "Debugger.enable" => Ok(Some("Profiler.enable")),
            "Profiler.enable" => Ok(Some("Profiler.start")),
            "Profiler.start" => {
                self.binding["started_ns"] = json!(at);
                Ok(None)
            }
            "Profiler.stop" => {
                self.binding["stopped_ns"] = json!(at);
                self.report = Some(reply["result"]["profile"].take());
                Ok(None)
            }
            _ => bail!("unexpected profiling command"),
        }
    }

    pub fn event(&mut self, method: &str, p: &Value) -> Result<()> {
        match method {
            "Inspector.detached"
            | "Inspector.targetCrashed"
            | "Runtime.executionContextsCleared"
            | "Debugger.paused" => bail!("selected execution context interrupted"),
            "Runtime.executionContextDestroyed"
                if self.context.is_some()
                    && (p["executionContextId"].as_i64() == self.context
                        || p["executionContextUniqueId"] == self.binding["context"]) =>
            {
                bail!("selected execution context ended")
            }
            "Runtime.executionContextCreated" => {
                let c = &p["context"];
                let aux = &c["auxData"];
                let selected = if self.session.is_some() {
                    aux.is_null() || aux["isDefault"] == true
                } else {
                    aux["isDefault"] == true && aux["frameId"] == self.binding["frame"]
                };
                if selected {
                    ensure!(
                        self.context.is_none(),
                        "selected execution context replaced"
                    );
                    self.context = Some(c["id"].as_i64().context("no context id")?);
                    let unique = c["uniqueId"]
                        .as_str()
                        .filter(|s| !s.is_empty() && s.len() <= 128)
                        .context("no execution lifetime")?;
                    self.binding["context"] = json!(unique);
                }
            }
            "Debugger.scriptParsed" => {
                let id = p["scriptId"].as_str().context("missing script identity")?;
                ensure!(
                    id.len() <= 32 && id != "0" && self.parsed.insert(id.to_owned()),
                    "ambiguous script identity"
                );
                if self.context.is_some()
                    && p["executionContextId"].as_i64() == self.context
                    && p["hasSourceURL"] != true
                    && p["isLiveEdit"] != true
                {
                    let hash = p["hash"].as_str().context("missing script hash")?;
                    ensure!(hash.len() <= 128 && !hash.is_empty(), "invalid script hash");
                    self.scripts.insert(
                        id.to_owned(),
                        json!({
                            "scriptId":id,"executionContextId":self.context,"sha256":hash,
                            "startLine":p["startLine"],"startColumn":p["startColumn"],
                            "url":p["url"].as_str().filter(|s|s.len()<=4096),
                        "sourceMapURL":p["sourceMapURL"].as_str().filter(|s|!s.is_empty() && s.len()<=256)
                        }),
                    );
                }
            }
            _ => (),
        }
        Ok(())
    }

    pub fn restrict(&mut self, exclusive: &HashSet<String>, shared: usize) {
        let before = self.scripts.len();
        self.scripts.retain(|_, script| {
            script["url"]
                .as_str()
                .is_some_and(|url| exclusive.contains(url))
        });
        self.binding["unassigned_scripts"] = json!(before - self.scripts.len());
        self.binding["shared_resources"] = json!(shared);
    }

    pub fn artifact(&mut self, inputs: &Value, remaining: &mut u64) -> Result<Value> {
        let mut report = self.report.take().context("selected profile missing")?;
        let profile = scoped_profile(&mut report, &self.scripts, inputs, remaining)?;
        let count = profile["samples"].as_array().unwrap().len();
        self.binding["included_samples"] = json!(count);
        self.binding["excluded_samples"] =
            json!(report["samples"].as_array().unwrap().len() - count);
        let bytes = serde_json::to_vec(&profile)?;
        ensure!(bytes.len() <= LIMIT, "selected profile exceeds byte limit");
        Ok(
            json!({"artifact":{"format":"cpuprofile","base64":STANDARD.encode(bytes),"bindings":self.binding}}),
        )
    }
}

// A V8 isolate can include unrelated contexts. Keep only observed scripts
// belonging to the selected context. Drop samples of other leaves and their
// identity, rebuilding deltas between retained samples and trimming the tree.
fn scoped_profile(
    report: &mut Value,
    scripts: &HashMap<String, Value>,
    inputs: &Value,
    remaining: &mut u64,
) -> Result<Value> {
    let mut nodes = vec![];
    let mut bound = vec![];
    let mut linked = HashSet::new();
    let mut selected = HashSet::new();
    for node in report["nodes"]
        .as_array_mut()
        .context("missing profile nodes")?
    {
        let Some(script) = node["callFrame"]["scriptId"]
            .as_str()
            .and_then(|id| scripts.get(id))
        else {
            continue;
        };
        let id = node["id"].as_u64().context("invalid profile node")?;
        ensure!(selected.insert(id), "duplicate profile node");
        let mut frame = node["callFrame"].take();
        frame["script_hash"] = script["sha256"].clone();
        if bound.len() < 4096 && linked.insert(script["scriptId"].as_str().unwrap()) {
            bound.push(super::super::script::bind(script, inputs, remaining));
        }
        nodes.push(json!({"id":id,"callFrame":frame,"children":node["children"].take()}));
    }
    for node in &mut nodes {
        let mut children = node["children"].take();
        if let Some(ids) = children.as_array_mut() {
            ids.retain(|id| id.as_u64().is_some_and(|v| selected.contains(&v)))
        }
        node["children"] = children;
    }
    let mut samples = vec![];
    let mut deltas = vec![];
    let mut elapsed = 0i64;
    let ids = report["samples"].as_array().context("missing samples")?;
    let timings = report["timeDeltas"].as_array().context("missing deltas")?;
    ensure!(ids.len() == timings.len(), "sample count mismatch");
    for (id, delta) in ids.iter().zip(timings) {
        elapsed = elapsed
            .checked_add(delta.as_i64().context("invalid delta")?)
            .context("sample time overflow")?;
        if selected.contains(&id.as_u64().context("invalid sample node")?) {
            samples.push(id);
            deltas.push(elapsed);
            elapsed = 0;
        }
    }
    ensure!(
        !samples.is_empty(),
        "no samples attributed to selected context"
    );
    Ok(
        json!({"nodes":nodes,"samples":samples,"timeDeltas":deltas,"startTime":report["startTime"],"endTime":report["endTime"],"scripts":bound}),
    )
}
