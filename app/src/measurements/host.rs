//! A host resolves project definitions against its approved local grants.
mod approval;
mod decoder;
mod inputs;
mod invocation;
mod outputs;
pub use decoder::Decoder;
pub use invocation::Invocation;
pub use outputs::validate_probe_outputs;

use super::text;
use crate::{Error, direct::NativeCommand, probe::ProbePlan};
use hunin_core::{
    knowledge::Store,
    project::{Error as CoreError, ProjectBinding},
};
use hunin_runtimes::RuntimeKind;
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::PathBuf, time::SystemTime};

type Result<T> = std::result::Result<T, Error>;

#[derive(Clone)]
pub enum Plan {
    Probe(ProbePlan),
    Capture {
        runtime: RuntimeKind,
        executable: PathBuf,
        workload: PathBuf,
        xdebug_extension: Option<PathBuf>,
    },
    Native(NativeCommand),
    Import(Decoder),
}

/// Host configuration only. The host must keep these roots immutable and
/// enforce the approved effects for the entire lifetime of the borrowed grant.
/// A hash check alone is not an execution boundary.
#[derive(Clone)]
pub struct Grant {
    pub plan: Plan,
    /// The single primary output of the selected driver. A new role in a
    /// definition cannot implicitly select a different source.
    pub source_role: String,
    pub protected_roots: Vec<PathBuf>,
    pub inputs: BTreeMap<String, PathBuf>,
    pub conditions: BTreeMap<String, Value>,
    pub effects: String,
}

type PinnedInputs = BTreeMap<String, (PathBuf, String)>;

#[derive(Clone)]
pub struct Binding {
    project: ProjectBinding,
    host: String,
    entry: Value,
    case: String,
    grant: Grant,
    pinned: PinnedInputs,
    descriptor: Value,
}

fn ensure(test: bool, reason: &'static str) -> Result<()> {
    if !test {
        return Err(Error::Invalid(reason));
    }
    Ok(())
}

/// A borrowed grant is limited to one host, selected project and permitted plans.
/// Revoking execution removes bindings from this slice. It never removes history.
pub struct Host<'a> {
    pub store: &'a Store,
    pub project: &'a ProjectBinding,
    pub name: &'a str,
    pub execute: bool,
    /// Only this exact input is approved for a new decoder invocation.
    pub artifact: Option<&'a Value>,
    pub bindings: &'a [Binding],
}

impl Host<'_> {
    fn check(&self) -> Result<()> {
        if &self.store.project().binding() != self.project {
            return Err(CoreError::ForeignProject.into());
        }
        Ok(())
    }

    fn binding(&self, definition: &Value, case: &str) -> Result<&Binding> {
        self.store.authorize(definition)?;
        let entry = self.store.resolve(definition)?;
        let driver = &entry["body"]["definition"]["driver"];
        let mut choices = self.bindings.iter().filter(|b| {
            b.host == self.name
                && &b.project == self.project
                && b.case == case
                && b.descriptor["driver"]["name"] == driver["name"]
                && b.descriptor["driver"]["kind"] == driver["kind"]
                && b.descriptor["driver"]["version"] == driver["version"]
        });
        let b = choices.next().ok_or(Error::Invalid("missing"))?;
        ensure(choices.next().is_none(), "ambiguous")?;
        ensure(
            definition["kind"] == "entry"
                && entry["entry_id"] == b.entry["entry_id"]
                && b.descriptor["driver"] == *driver,
            "incompatible",
        )?;
        let head = self.store.head(
            text(&entry["body"]["definition"], "key", 256)?,
            self.store.project().revision()?,
        )?;
        ensure(
            head.is_some_and(|v| v["entry_id"] == entry["entry_id"]),
            "retired",
        )?;
        Ok(b)
    }

    pub fn discover(&self, definition: &Value, case: &str, check_files: bool) -> Result<Value> {
        self.check()?;
        self.store.authorize(definition)?;
        let entry = self.store.resolve(definition)?;
        ensure(
            entry["kind"] == "capability"
                && entry["body"]["definition"]["cases"].get(case).is_some(),
            "unknown case",
        )?;
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let mut response = json!({"access":self.execute,"host":self.name,"observed_ms":now,"readiness":"unchecked"});
        if self.execute {
            match self.binding(definition, case) {
                Ok(b) => {
                    response["binding"] = json!("bound");
                    response["binding_revision"] = json!(b.revision());
                    response["effects"] = b.descriptor["effects"].clone();
                    if check_files {
                        response["readiness"] = json!(match b.verify() {
                            Ok(()) => "verified",
                            Err(Error::Io(_)) => "unavailable",
                            Err(_) => "stale",
                        });
                    }
                }
                Err(Error::Invalid(reason)) => response["binding"] = json!(reason),
                Err(error) => return Err(error),
            }
        }
        self.store.authorize(definition)?;
        Ok(response)
    }
}
