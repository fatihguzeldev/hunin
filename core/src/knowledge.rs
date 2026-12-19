//! project-scoped evidence and contributions.
mod conditions;
mod entry;
mod grant;
mod history;
mod indexer;
mod input;
mod receipt;
mod reference;
pub mod retrieval;
pub(crate) mod schema;
mod snapshot;
mod write;

pub use conditions::validate_condition_key;
pub use grant::{Permission, WriteAccess};
pub use indexer::Indexer;
pub use input::{MAX_ENVELOPE_BYTES, parse, parse_envelope};
pub(crate) use receipt::guard_key;
pub(crate) use snapshot::{execution, preparation};

use crate::project::{self, Error, Project, Result};
use history::{head, leaves};
use reference::resolve;
use rusqlite::{Connection, OptionalExtension, Params};
use serde_json::Value;

#[derive(Clone)]
pub struct Store {
    grant: Option<grant::Grant>,
    pub(crate) project: Project,
}

fn invalid(field: &str) -> Error {
    Error::Invalid(format!("knowledge {field}"))
}

fn unavailable() -> Error {
    Error::NotFound("knowledge reference unavailable".into())
}

fn string<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v[k].as_str().ok_or_else(|| invalid(k))
}

fn one(db: &Connection, sql: &str, args: impl Params) -> Result<Option<Value>> {
    let raw: Option<String> = db.query_row(sql, args, |r| r.get(0)).optional()?;
    raw.map(|s| Ok(serde_json::from_str(&s)?)).transpose()
}

fn check_view(db: &Connection, view: u64) -> Result<()> {
    if view > project::revision(db)? {
        Err(unavailable())
    } else {
        Ok(())
    }
}

impl Store {
    /// trusted host access to a selected project. use a scoped writer and
    /// reader for calls on behalf of participants with restricted grants.
    pub fn new(project: Project) -> Self {
        Self {
            project,
            grant: None,
        }
    }

    pub fn project(&self) -> &Project {
        &self.project
    }

    fn read<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        self.authorized()?;
        self.project.check_binding(&self.project.binding())?;
        self.project.with_connection(|db| {
            let tx = db.transaction()?;
            self.project.check_store(&tx)?;
            let output = f(&tx)?;
            self.authorized()?;
            Ok(output)
        })
    }
}
