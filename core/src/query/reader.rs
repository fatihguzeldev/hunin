use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use rusqlite::{Connection, OpenFlags, Transaction};

use crate::project::{self, Error, Project, Result};

#[derive(Clone, Debug)]
pub struct QueryControl {
    pub timeout: Duration,
    pub cancel: Arc<AtomicBool>,
}

impl Default for QueryControl {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(2),
            cancel: Arc::new(AtomicBool::new(false)),
        }
    }
}

#[derive(Clone)]
pub(super) struct QueryBudget {
    deadline: Instant,
    cancel: Arc<AtomicBool>,
}

impl QueryControl {
    pub(super) fn budget(&self) -> Result<QueryBudget> {
        let deadline = Instant::now()
            .checked_add(self.timeout)
            .ok_or_else(|| Error::Invalid("query timeout exceeds clock range".into()))?;
        let budget = QueryBudget {
            deadline,
            cancel: self.cancel.clone(),
        };
        budget.check()?;
        Ok(budget)
    }
}

impl QueryBudget {
    fn expired(&self) -> bool {
        self.cancel.load(Ordering::Relaxed) || Instant::now() >= self.deadline
    }
    pub(super) fn check(&self) -> Result<()> {
        if self.expired() {
            Err(Error::Interrupted("query deadline or cancellation".into()))
        } else {
            Ok(())
        }
    }
}

pub(super) struct Reader<'a> {
    project: &'a Project,
    connection: Connection,
}

impl Reader<'_> {
    pub(super) fn transaction(&mut self) -> Result<Transaction<'_>> {
        let tx = self.connection.transaction()?;
        self.project.check_store(&tx)?;
        Ok(tx)
    }
}

impl Project {
    pub(super) fn reader(&self, budget: &QueryBudget) -> Result<Reader<'_>> {
        budget.check()?;
        let mut connection = Connection::open_with_flags(
            self.directory().join("project.sqlite"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        connection.busy_timeout(
            budget
                .deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_secs(2)),
        )?;
        let interrupted = budget.clone();
        connection.progress_handler(1000, Some(move || interrupted.expired()))?;
        connection.execute_batch("PRAGMA temp_store=MEMORY; PRAGMA trusted_schema=OFF;")?;
        connection.set_limit(
            rusqlite::limits::Limit::SQLITE_LIMIT_LENGTH,
            2 * 1024 * 1024,
        )?;
        Ok(Reader {
            project: self,
            connection,
        })
    }
}

pub(super) fn query_error(error: Error) -> Error {
    if matches!(
        &error,
        Error::Sqlite(rusqlite::Error::SqliteFailure(code, _))
            if code.code == rusqlite::ErrorCode::OperationInterrupted
    ) {
        Error::Interrupted("query deadline or cancellation".into())
    } else {
        error
    }
}

pub(super) fn as_i64(value: u64) -> Result<i64> {
    i64::try_from(value)
        .map_err(|_| Error::Invalid("revision exceeds sqlite integer domain".into()))
}

pub(super) fn checked_view(connection: &Connection, view: Option<u64>) -> Result<u64> {
    let current = project::revision(connection)?;
    let revision = view.unwrap_or(current);
    if revision > current {
        return Err(Error::Invalid("query view is unavailable".into()));
    }
    Ok(revision)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::query::{Query, QueryLimits};

    #[test]
    fn store_identity_is_checked_inside_the_read_snapshot() {
        let directory = tempfile::tempdir().unwrap();
        let project = Project::create(directory.path(), "p").unwrap();
        let budget = QueryControl::default().budget().unwrap();
        let mut reader = project.reader(&budget).unwrap();
        Project::open(directory.path(), "p")
            .unwrap()
            .invalidate_bindings()
            .unwrap();
        assert!(matches!(reader.transaction(), Err(Error::ForeignProject)));
    }

    #[test]
    fn a_running_sql_query_observes_deadline_and_external_cancellation() {
        let directory = tempfile::tempdir().unwrap();
        let project = Project::create(directory.path(), "p").unwrap();
        for cancelled in [false, true] {
            let control = QueryControl {
                timeout: if cancelled {
                    Duration::from_secs(2)
                } else {
                    Duration::from_millis(15)
                },
                cancel: Arc::new(AtomicBool::new(false)),
            };
            let budget = control.budget().unwrap();
            let mut connection = project.reader(&budget).unwrap();
            let reader = connection.transaction().unwrap();
            let signal = control.cancel.clone();
            let worker = cancelled.then(|| {
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(15));
                    signal.store(true, Ordering::Relaxed);
                })
            });
            let start = Instant::now();
            let error = reader
                .query_row(
                    "WITH RECURSIVE n(x) AS (
                    VALUES(0) UNION ALL SELECT x+1 FROM n WHERE x<1000000000
                 ) SELECT sum(x) FROM n",
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .unwrap_err();
            assert!(matches!(query_error(error.into()), Error::Interrupted(_)));
            assert!(start.elapsed() < Duration::from_secs(1));
            if let Some(worker) = worker {
                worker.join().unwrap();
            }
        }
        let cancelled = QueryControl {
            timeout: Duration::from_secs(1),
            cancel: Arc::new(AtomicBool::new(true)),
        };
        assert!(matches!(
            project.query_with_control(
                &Query::new(project.reference("missing")),
                QueryLimits::default(),
                None,
                &cancelled
            ),
            Err(Error::Interrupted(_))
        ));
    }
}
