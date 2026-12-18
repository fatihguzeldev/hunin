use std::collections::BTreeSet;

use rusqlite::{OptionalExtension, Transaction, params};

use super::{SourceDefinition, SourceHandle};
use crate::control::RequestId;
use crate::project::{self, Error, Project, Reference, Result};

impl SourceDefinition {
    fn validate_for(&self, run: &Reference) -> Result<()> {
        project::validate_id(&self.id)?;
        project::validate_id(&self.interpretation)?;
        if self.schemas.len() > 64 || self.clocks.len() > 64 {
            return Err(Error::Limit("source exceeds 64 schemas or clocks".into()));
        }
        self.custom_schemas()?;
        let mut schemas = BTreeSet::new();
        for schema in &self.schemas {
            schema.validate_definition()?;
            if !schemas.insert((&schema.name, schema.version)) {
                return Err(Error::Invalid("duplicate source schema".into()));
            }
        }
        let mut clocks = BTreeSet::new();
        for clock in &self.clocks {
            project::validate_id(&clock.id)?;
            if clock.ticks_per_second == 0
                || clock.description.is_empty()
                || !clocks.insert(&clock.id)
            {
                return Err(Error::Invalid(
                    "clock needs unique identity, nonzero rate and meaning".into(),
                ));
            }
        }
        if let Some(target) = &self.target {
            if target.project != run.project {
                return Err(Error::ForeignProject);
            }
            if target.run != run.id {
                return Err(Error::Conflict(
                    "source target belongs to another run".into(),
                ));
            }
            project::validate_id(&target.id)?;
        }
        Ok(())
    }

    fn insert(
        &self,
        tx: &Transaction<'_>,
        run: &str,
        body: &str,
        request: Option<&RequestId>,
    ) -> Result<()> {
        project::ensure_run_active(tx, run)?;
        let revision = project::bump_revision(tx)?;
        tx.execute(
            "INSERT INTO sources(run,id,definition,created_revision) VALUES (?1,?2,?3,?4)",
            params![run, self.id, body, revision],
        )?;
        if let Some(request) = request {
            request.bind_source(tx, run, &self.id)?;
        }
        let mut insert = tx.prepare(
            "INSERT INTO source_schemas(run,source,name,version,body) VALUES (?1,?2,?3,?4,?5)",
        )?;
        for schema in &self.schemas {
            insert.execute(params![
                run,
                self.id,
                schema.name,
                schema.version,
                project::encode_bounded(schema)?
            ])?;
        }
        Ok(())
    }
}

impl Project {
    pub fn register_source(
        &self,
        run: &Reference,
        definition: SourceDefinition,
    ) -> Result<SourceHandle> {
        self.register_source_for(run, definition, None)
    }

    /// Tie this source to the lifetime of a dispatched capture. External producers
    /// can retain independent lifetimes through ordinary source registration.
    pub fn register_capture_source(
        &self,
        run: &Reference,
        definition: SourceDefinition,
        request: &RequestId,
    ) -> Result<SourceHandle> {
        if request.project != self.id() {
            return Err(Error::ForeignProject);
        }
        self.register_source_for(run, definition, Some(request))
    }

    fn register_source_for(
        &self,
        run: &Reference,
        definition: SourceDefinition,
        request: Option<&RequestId>,
    ) -> Result<SourceHandle> {
        self.check_reference(run)?;
        definition.validate_for(run)?;
        let body = project::encode_bounded(&definition)?;
        self.transaction(|tx| {
            project::require_run(tx, &run.id)?;
            if let Some(target) = &definition.target {
                let found: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM targets WHERE run=?1 AND id=?2)",
                    params![run.id, target.id],
                    |row| row.get(0),
                )?;
                if !found {
                    return Err(Error::NotFound(format!("target {}", target.id)));
                }
            }
            let existing: Option<String> = tx
                .query_row(
                    "SELECT definition FROM sources WHERE run=?1 AND id=?2",
                    params![run.id, definition.id],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(request) = request {
                let existing_id = existing.as_ref().map(|_| definition.id.as_str());
                self.require_capture_owner(tx, request, &run.id, existing_id)?;
            }
            if let Some(existing) = existing {
                if existing != body {
                    return Err(Error::Conflict(format!("source {}", definition.id)));
                }
            } else {
                definition.insert(tx, &run.id, &body, request)?;
            }
            Ok(SourceHandle {
                project: self.clone(),
                run: run.id.clone(),
                id: definition.id,
            })
        })
    }
}
