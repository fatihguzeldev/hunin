use super::*;
use crate::compare::CheckOutcome;
use std::collections::BTreeMap;

pub(super) const CHECK_SUBJECT: &str = "hunin.output-check";

impl Project {
    /// record the caller's independent verdict for a named output requirement.
    pub fn record_output_check(
        &self,
        run: &Reference,
        id: &str,
        scope: &str,
        outcome: CheckOutcome,
    ) -> Result<u64> {
        if scope.trim().is_empty() || scope.len() > 1024 {
            return Err(Error::Invalid(
                "output check needs a scope of 1..=1024 bytes".into(),
            ));
        }
        self.add_context(
            run,
            Context {
                id: id.into(),
                subject: CHECK_SUBJECT.into(),
                origin: Origin::Contributed,
                value: serde_json::json!({"scope":scope, "outcome":outcome}),
                corrects: None,
            },
        )
    }

    /// return effective checks at the selected evidence revision, including the
    /// original output-check context convention and corrections to those checks.
    pub fn output_checks(
        &self,
        run: &Reference,
        revision: u64,
    ) -> Result<BTreeMap<String, CheckOutcome>> {
        self.check_reference(run)?;
        let budget = QueryControl::default().budget()?;
        let mut connection = self.reader(&budget)?;
        let tx = connection.transaction()?;
        project::require_run(&tx, &run.id)?;
        checked_view(&tx, Some(revision))?;
        let mut statement = tx.prepare(
            "WITH RECURSIVE checks(id) AS (
                SELECT id FROM contexts WHERE run=?1 AND revision<=?2 AND (
                    subject=?3 OR (id='output-check' AND origin='contributed'
                    AND json_type(body,'$.value.scope')='text'
                    AND json_extract(body,'$.value.outcome') IN ('passed','failed','missing'))
                )
                UNION
                SELECT c.id FROM contexts c JOIN checks ON c.corrects=checks.id WHERE c.run=?1 AND c.revision<=?2
             )
             SELECT json_extract(c.body,'$.value.scope'), json_extract(c.body,'$.value.outcome'), c.origin
             FROM checks JOIN contexts c ON c.run=?1 AND c.id=checks.id
             WHERE NOT EXISTS (
                SELECT 1 FROM contexts n WHERE n.run=c.run AND n.corrects=c.id AND n.revision<=?2
             ) LIMIT 257",
        )?;
        let mut rows = statement.query(params![run.id, revision, CHECK_SUBJECT])?;
        let mut checks = BTreeMap::new();
        while let Some(row) = rows.next()? {
            let scope: String = row.get(0)?;
            let outcome: String = row.get(1)?;
            if checks.len() == 256 || scope.trim().is_empty() || scope.len() > 1024 {
                return Err(Error::Limit(
                    "output check count or scope exceeds comparison limits".into(),
                ));
            }
            let origin: String = row.get(2)?;
            let outcome = if origin == "contributed" {
                serde_json::from_value(Value::String(outcome))?
            } else {
                CheckOutcome::Missing
            };
            if checks.insert(scope.clone(), outcome).is_some() {
                return Err(Error::Conflict(format!(
                    "multiple effective output checks for {scope}"
                )));
            }
        }
        Ok(checks)
    }
}
