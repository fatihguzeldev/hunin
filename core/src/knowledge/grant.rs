//! Admission checks on a host-held project grant. The host owns the policy
//! lock. Neither an entry nor a receipt conveys authority for a later call.
use super::{Store, resolve, retrieval};
use crate::project::{Error, Project, Result};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{collections::BTreeSet, sync::Arc};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Permission {
    Contribute,
    Register,
    Artifact,
    Maintain,
}

pub trait WriteAccess: retrieval::Access + Send + Sync {
    fn allows(&self, permission: Permission) -> bool;
}

#[derive(Clone)]
pub(super) struct Grant {
    policy: Arc<dyn WriteAccess>,
    generation: u64,
}

fn denied() -> Error {
    Error::NotFound("insufficient authorized scope".into())
}

impl Store {
    /// Bind the writer for a single policy generation. Adapters hold the
    /// host's grant through publication. Scoped reads go through Reader.
    pub fn writer(project: Project, policy: Arc<dyn WriteAccess>) -> Result<Self> {
        let generation = policy.generation(&project.binding()).ok_or_else(denied)?;
        Ok(Self {
            project,
            grant: Some(Grant { policy, generation }),
        })
    }
    pub(super) fn authorized(&self) -> Result<()> {
        if let Some(grant) = &self.grant
            && grant.policy.generation(&self.project.binding()) != Some(grant.generation)
        {
            return Err(denied());
        }
        Ok(())
    }
    pub(super) fn require(&self, permission: Permission) -> Result<()> {
        self.authorized()?;
        if let Some(grant) = &self.grant
            && !grant.policy.allows(permission)
        {
            return Err(denied());
        }
        Ok(())
    }
    pub(super) fn authorize_write(&self, db: &Connection, batch: &Value) -> Result<()> {
        let Some(grant) = &self.grant else {
            return Ok(());
        };
        if batch.get("new_investigation").is_some() {
            self.require(Permission::Contribute)?
        }
        let mut visited = BTreeSet::new();
        for entry in batch["entries"].as_array().into_iter().flatten() {
            self.require(if entry["kind"] == "capability" {
                Permission::Register
            } else {
                Permission::Contribute
            })?;
            if entry["kind"] == "artifact" || entry["body"]["provenance"]["kind"] == "manifest" {
                self.require(Permission::Artifact)?
            }
            grant.inspect(db, entry, &mut visited)?;
            for parent in entry["replaces"].as_array().into_iter().flatten() {
                let mut history=db.prepare("SELECT id,revision FROM knowledge_entries WHERE root=(SELECT root FROM knowledge_entries WHERE id=?)")?;
                let mut rows = history.query([parent["id"].as_str()])?;
                while let Some(row) = rows.next()? {
                    grant.inspect(db,&json!({"kind":"entry","id":row.get::<_,String>(0)?,"view":row.get::<_,u64>(1)?}),&mut visited)?;
                }
            }
        }
        self.authorized()
    }
    pub(super) fn authorize_receipt(&self, db: &Connection, receipt: &Value) -> Result<()> {
        let Some(grant) = &self.grant else {
            return Ok(());
        };
        let mut visited = BTreeSet::new();
        grant.inspect(
            db,
            &json!({"investigation":receipt["investigation"]}),
            &mut visited,
        )?;
        for entry in receipt["entries"].as_array().into_iter().flatten() {
            grant.inspect(
                db,
                &json!({"kind":"entry","id":entry["id"],"view":receipt["revision"]}),
                &mut visited,
            )?;
        }
        self.authorized()
    }
}

impl Grant {
    fn inspect(&self, db: &Connection, v: &Value, visited: &mut BTreeSet<String>) -> Result<()> {
        let mut work = vec![v.clone()];
        let mut budget = 4 * 1024 * 1024;
        while let Some(value) = work.pop() {
            let mut nodes = vec![&value];
            while let Some(v) = nodes.pop() {
                if let Some(home) = v["investigation"].as_str()
                    && !self
                        .policy
                        .permits(&json!({"kind":"investigation","id":home}))
                {
                    return Err(denied());
                }
                if v["kind"].is_string()
                    && (v["id"].is_string() || v["key"].is_string())
                    && !self.policy.permits(v)
                {
                    return Err(denied());
                }
                if v["kind"] == "entry"
                    && let Some(id) = v["id"].as_str()
                    && visited.insert(id.into())
                {
                    if visited.len() > 2048 {
                        return Err(Error::Limit("authorization graph".into()));
                    }
                    let past = resolve(db, v).map_err(|_| denied())?;
                    let bytes = past.to_string().len();
                    if bytes > budget {
                        return Err(Error::Limit("authorization bytes".into()));
                    }
                    budget -= bytes;
                    work.push(past);
                }
                if let Some(map) = v.as_object() {
                    for (k, x) in map {
                        if !matches!(k.as_str(), "attributes" | "metadata" | "payload") {
                            nodes.push(x)
                        }
                    }
                } else if let Some(items) = v.as_array() {
                    for x in items {
                        nodes.push(x)
                    }
                }
            }
        }
        Ok(())
    }
}

impl Store {
    /// An execution owner must use its own connection and retain the same selection.
    pub fn reopen(&self, mut project: Project) -> Result<Self> {
        self.authorized()?;
        project.check_binding(&self.project.binding())?;
        project.publications = self.project.publications.clone();
        Ok(Self {
            project,
            grant: self.grant.clone(),
        })
    }

    pub fn authorize(&self, reference: &Value) -> Result<()> {
        if let Some(p) = reference.get("project")
            && p != &json!(self.project.binding())
        {
            return Err(Error::ForeignProject);
        }
        if let Some(grant) = &self.grant {
            self.read(|db| grant.inspect(db, reference, &mut BTreeSet::new()))?;
        }
        Ok(())
    }
}
