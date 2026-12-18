use super::{Registry, fields, require, text, validate};
use crate::knowledge::artifact::artifact_bytes;
use hunin_core::{
    knowledge::parse,
    project::{Error, Result},
};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

#[derive(Serialize)]
pub struct FromRun {
    pub key: String,
    pub run: Value,
    pub request: Option<Value>,
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub sources: std::collections::BTreeMap<String, Value>,
    /// quantity name to one pinned exemplar. its reading is never an expectation.
    pub records: std::collections::BTreeMap<String, Value>,
    pub additions: Value,
}

pub enum Origin<'a> {
    Direct(Value),
    Manifest {
        length: u64,
        sha256: &'a str,
        bytes: Option<&'a [u8]>,
    },
    Artifact(Value),
    Run(&'a FromRun),
}

fn merge(to: &mut Value, additions: &Value, path: &str) -> Result<()> {
    if path == "/schemas" {
        require(
            *to == hunin_core::records::CustomSchemas::parse(additions)?.declarations(),
            "inherited schemas",
        )?;
        return Ok(());
    }
    if let (Some(dst), Some(src)) = (to.as_object_mut(), additions.as_object()) {
        for (key, value) in src {
            match dst.get_mut(key) {
                Some(old) => merge(old, value, &format!("{path}/{key}"))?,
                None => {
                    dst.insert(key.clone(), value.clone());
                }
            }
        }
    } else if to != additions {
        return Err(Error::Conflict(format!(
            "inherited measurement field {path}"
        )));
    }
    Ok(())
}

fn inherited(v: &Value, path: &mut Vec<String>, result: &mut Vec<Vec<String>>) {
    if let Some(map) = v.as_object().filter(|m| !m.is_empty()) {
        for (key, value) in map {
            if path.is_empty() && key == "key" {
                continue;
            }
            path.push(key.clone());
            inherited(value, path, result);
            path.pop();
        }
    } else {
        result.push(path.clone());
    }
}

fn manifest(bytes: &[u8]) -> Result<Value> {
    require(bytes.len() <= 65536, "manifest size")?;
    parse(bytes)
}

impl Registry<'_> {
    fn check(&self) -> Result<()> {
        if &self.store.project().binding() != self.project {
            return Err(Error::ForeignProject);
        }
        Ok(())
    }
    /// a preview can be incomplete. it never writes, launches or reads a workload.
    pub fn preview(&self, spec: &FromRun) -> Result<Value> {
        self.check()?;
        let run = &spec.run;
        require(
            run["kind"] == "run" && spec.additions.is_object(),
            "run and additions",
        )?;
        self.store.authorize(run)?;
        self.store.resolve(run)?;
        let id = text(run, "id", 256)?;
        let view = run["view"]
            .as_u64()
            .ok_or_else(|| Error::Invalid("run view".into()))?;
        let mut portable = json!({"format":"measurement/1","key":spec.key});
        let mut provenance = json!({"kind":"from_run","run":run,"sources":[],"records":[]});
        let launch = if let Some(request) = &spec.request {
            require(
                request["kind"] == "request" && request["view"] == view,
                "request reference",
            )?;
            self.store.authorize(request)?;
            let launch = self.store.resolve(request)?;
            require(
                launch["run_id"] == id && launch["action"] == "launch",
                "selected launch",
            )?;
            provenance["request"] = request.clone();
            Some(launch)
        } else {
            let launch = self
                .store
                .launch(&self.store.project().reference(id), view)?;
            if let Some(row) = &launch {
                self.store.authorize(&row["request"])?;
                provenance["request"] = row["request"].clone();
            }
            launch
        };
        let mut sources = spec.sources.clone();
        let mut planned = None;
        if let Some(launch) = launch {
            let args = &launch["arguments"];
            planned = args
                .get("schemas")
                .or_else(|| args["measurement"].get("custom_schemas"))
                .cloned();
            if planned.is_some() && sources.is_empty() {
                let role = args["measurement"]["roles"]
                    .as_object()
                    .and_then(|m| m.keys().next())
                    .map(String::as_str)
                    .unwrap_or(if args["import"] == 1 {
                        "import"
                    } else {
                        "probe"
                    });
                if let Some(source) = launch["result"]["collection_source"]
                    .as_str()
                    .or_else(|| launch["result"]["source"].as_str())
                {
                    sources.insert(
                        role.into(),
                        json!({"kind":"source","view":view,"run":id,"id":source}),
                    );
                }
            }
            if let Some(reference) = args["measurement"].get("definition") {
                self.store.authorize(reference)?;
                let entry = self.store.resolve(reference)?;
                portable = entry["body"]["definition"].clone();
                portable["key"] = json!(spec.key);
                portable["selectors"] = entry["selectors"].clone();
                require(
                    spec.records.is_empty(),
                    "records already specified by inherited definition",
                )?;
            } else if args["import"] == 1 {
                portable["driver"] = args["driver"].clone();
                for key in ["quantities", "checks"] {
                    if let Some(value) = args["intent"].get(key) {
                        portable[key] = value.clone();
                    }
                }
            } else if args["sdk"] == 1 {
                portable["driver"] = json!({"kind":"probe"});
                for key in [
                    "quantities",
                    "checks",
                    "operation",
                    "variables",
                    "controls",
                    "cases",
                ] {
                    if let Some(value) = args["intent"].get(key) {
                        portable[key] = value.clone();
                    }
                }
                if let Some(mode) = args.get("collector") {
                    portable["driver"]["collector"] = mode.clone();
                } else if args["plan"]["profile"] == false {
                    portable["driver"]["collector"] = json!("metrics");
                }
                if args["function"].is_string() {
                    portable["driver"]["function"] = args["function"].clone();
                }
            } else if args["native_command"] == 1 {
                portable["driver"] = json!({"kind":"native"});
            } else if args.get("runtime").is_some() || args.get("browser_kind").is_some() {
                portable["driver"] = json!({"kind":"capture"});
            }
        }
        for (role, source) in &sources {
            require(
                super::name(role, 256)
                    && source["kind"] == "source"
                    && source["view"] == view
                    && source["run"] == id,
                "selected source",
            )?;
            self.store.authorize(source)?;
            let definition: hunin_core::records::SourceDefinition =
                serde_json::from_value(self.store.resolve(source)?["definition"].take())?;
            let custom = definition.custom_schemas()?;
            if !custom.is_empty() {
                let declarations = custom.declarations();
                require(
                    planned.as_ref().is_none_or(|v| *v == declarations)
                        && portable.get("schemas").is_none_or(|v| *v == declarations),
                    "source contract differs from plan",
                )?;
                portable["schemas"] = declarations;
            }
            provenance["sources"]
                .as_array_mut()
                .unwrap()
                .push(source.clone());
        }
        if let Some(expected) = planned {
            require(
                portable["schemas"] == expected,
                "source missing declared schemas",
            )?;
        }
        for (quantity, reference) in &spec.records {
            require(
                reference["kind"] == "record"
                    && reference["view"] == view
                    && reference["run"] == id,
                "selected record",
            )?;
            self.store.authorize(reference)?;
            let record: hunin_core::records::Record =
                serde_json::from_value(self.store.resolve(reference)?)?;
            let source = json!({"kind":"source","view":view,"run":id,"id":reference["source"]});
            self.store.authorize(&source)?;
            let mut q = json!({"schema":record.schema,"version":record.schema_version});
            if let Some((role, _)) = sources.iter().find(|(_, s)| **s == source) {
                q["source"] = json!(role);
            }
            let definition: hunin_core::records::SourceDefinition =
                serde_json::from_value(self.store.resolve(&source)?["definition"].take())?;
            let schemas = definition.custom_schemas()?;
            if schemas.get(&record.schema).is_some() {
                require(
                    portable
                        .get("schemas")
                        .is_none_or(|v| *v == schemas.declarations()),
                    "selected schema mismatch",
                )?;
                portable["schemas"] = schemas.declarations();
                q.as_object_mut().unwrap().remove("version");
            }
            if record.schema == "sdk.event" {
                let p = &record.payload;
                q["where"] = json!({"name":p["name"],"kind":p["kind"],"unit":p["unit"]});
                q["unit"] = p["unit"].clone();
                q["field"] = json!("value");
            }
            if let Some(existing) = portable["quantities"].get(quantity) {
                require(
                    q.as_object()
                        .unwrap()
                        .iter()
                        .all(|(k, v)| existing.get(k) == Some(v)),
                    "exemplar",
                )?;
            } else {
                portable["quantities"][quantity] = q;
            }
            for (key, value) in [("sources", source), ("records", reference.clone())] {
                let list = provenance[key].as_array_mut().unwrap();
                if !list.contains(&value) {
                    list.push(value);
                }
            }
        }
        if portable.get("schemas").is_some() && portable.get("quantities").is_none() {
            portable["quantities"] = json!({});
        }
        let mut paths = vec![];
        inherited(&portable, &mut vec![], &mut paths);
        provenance["inherited"] = json!(paths);
        merge(&mut portable, &spec.additions, "")?;
        let invalid = validate(&portable).err().map(|e| e.to_string());
        Ok(json!({"portable":portable,"provenance":provenance,"invalid":invalid}))
    }

    pub fn register(&self, id: &str, previous: Value, origin: Origin<'_>) -> Result<Value> {
        self.check()?;
        require(self.register, "registration grant")?;
        let mut origin = origin;
        if let Origin::Direct(v) = &mut origin
            && v.get("schemas").is_some()
        {
            require(
                serde_json::to_vec(v)?.len() <= 65536,
                "portable definition size",
            )?;
            v["schemas"] = super::custom_schemas(v)?.declarations();
        }
        let source = match &origin {
            Origin::Direct(v) => json!({"kind":"direct","portable":v}),
            Origin::Manifest { length, sha256, .. } => {
                require(self.artifacts, "manifest grant")?;
                json!({"kind":"manifest","length":length,"sha256":sha256})
            }
            Origin::Artifact(reference) => {
                require(self.artifacts, "artifact grant")?;
                json!({"kind":"manifest","artifact":reference})
            }
            Origin::Run(spec) => json!({"kind":"from_run","input":spec}),
        };
        let intent = json!({"action":"register","previous":previous,"source":source});
        let prior = || self.store.prepare_write(self.project, id, &intent);
        if let Some(receipt) = prior()? {
            return Ok(receipt);
        }
        let prepare = || -> Result<Value> {
            let (mut portable, provenance) = match origin {
                Origin::Direct(portable) => (portable, json!({"kind":"direct"})),
                Origin::Manifest {
                    length,
                    sha256,
                    bytes,
                } => {
                    let bytes = bytes.ok_or_else(|| Error::NotFound("manifest bytes".into()))?;
                    require(
                        bytes.len() <= 65536
                            && bytes.len() as u64 == length
                            && format!("{:x}", Sha256::digest(bytes)) == sha256,
                        "manifest identity",
                    )?;
                    (manifest(bytes)?, json!({"kind":"manifest","sha256":sha256}))
                }
                Origin::Artifact(reference) => {
                    self.store.authorize(&reference)?;
                    let bytes = artifact_bytes(self.store, &reference)?;
                    (
                        manifest(&bytes)?,
                        json!({"kind":"manifest","artifact":reference,"sha256":format!("{:x}",Sha256::digest(&bytes))}),
                    )
                }
                Origin::Run(spec) => {
                    let mut preview = self.preview(spec)?;
                    (preview["portable"].take(), preview["provenance"].take())
                }
            };
            validate(&portable)?;
            if portable.get("schemas").is_some() {
                portable["schemas"] = super::custom_schemas(&portable)?.declarations();
            }
            let selectors = portable
                .as_object_mut()
                .unwrap()
                .remove("selectors")
                .unwrap_or(json!([]));
            let body = json!({"action":"register","previous":previous,"definition":portable,"provenance":provenance});
            require(serde_json::to_vec(&body)?.len() <= 65536, "capability size")?;
            Ok(
                json!({"entries":[{"version":1,"kind":"capability","selectors":selectors,"body":body}]}),
            )
        };
        match prepare() {
            Ok(batch) => self.store.commit_write(self.project, id, &intent, batch),
            Err(error) => prior()?.ok_or(error),
        }
    }

    pub fn retire(&self, id: &str, key: &str, previous: Value) -> Result<Value> {
        self.check()?;
        require(
            self.register && super::name(key, 256),
            "retirement grant and key",
        )?;
        fields(&previous, &["kind", "id", "view"], &[])?;
        let body = json!({"action":"retire","key":key,"previous":previous});
        self.store.publish(
            self.project,
            id,
            json!({"entries":[{"version":1,"kind":"capability","body":body}]}),
        )
    }
}
