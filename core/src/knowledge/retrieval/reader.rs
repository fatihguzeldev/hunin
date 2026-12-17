use super::*;
use crate::project::{ProjectBinding, revision};
use rusqlite::{OpenFlags, Params};
use std::{
    cell::Cell,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

pub struct CalculationBudget {
    pub rows: usize,
    pub bytes: usize,
    pub control: crate::query::QueryControl,
}

/// Host authority for the current call. No cached search or cursor grants access.
pub trait Access {
    fn generation(&self, binding: &ProjectBinding) -> Option<u64>;
    /// Receives a typed identity or a selector. Refusal fails a dependent
    /// read as a whole rather than silently removing contrary evidence.
    fn permits(&self, value: &Value) -> bool;
    fn cancellation(&self) -> Option<Arc<AtomicBool>> {
        None
    }
    fn evaluate(
        &self,
        _finding: &Value,
        _target: &Value,
        _uses: &[&str],
        _view: u64,
        _remaining: &mut CalculationBudget,
    ) -> Result<Value> {
        Ok(json!({"state":"unknown","reasons":["assessment unavailable"]}))
    }
    fn quantities(
        &self,
        _run: &Value,
        _view: u64,
        _remaining: &mut CalculationBudget,
    ) -> Result<Value> {
        Ok(Value::Null)
    }
}

pub struct Reader<'a> {
    pub(super) store: &'a Store,
    pub(super) key: [u8; 32],
    access: &'a dyn Access,
}

impl Store {
    /// Use the same host secret across pages and across authorized clients.
    pub fn reader<'a>(&'a self, key: [u8; 32], access: &'a dyn Access) -> Reader<'a> {
        Reader {
            store: self,
            key,
            access,
        }
    }
}

pub(super) struct Frame<'a> {
    pub reader: &'a Reader<'a>,
    pub db: &'a Connection,
    pub binding: ProjectBinding,
    pub grant: u64,
    pub view: u64,
    pub summary: bool,
    deadline: Instant,
    cancel: Option<Arc<AtomicBool>>,
    rows: Cell<usize>,
    pub bytes: Cell<usize>,
}

pub(super) fn denied() -> Error {
    Error::Invalid("insufficient authorized scope".into())
}
pub(super) fn invalid() -> Error {
    Error::Invalid("invalid knowledge read".into())
}

impl Reader<'_> {
    pub(super) fn read(
        &self,
        summary: bool,
        action: impl FnOnce(&Frame<'_>) -> Result<Value>,
    ) -> Result<Value> {
        let deadline = Instant::now() + Duration::from_millis(if summary { 50 } else { 2000 });
        let project = self.store.project();
        let binding = project.binding();
        let grant = self.access.generation(&binding).ok_or_else(denied)?;
        let cancel = self.access.cancellation();
        let flag = cancel.clone();
        let mut db = Connection::open_with_flags(
            project.directory().join("project.sqlite"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        db.busy_timeout(Duration::ZERO)?;
        db.progress_handler(
            1000,
            Some(move || {
                Instant::now() >= deadline
                    || flag.as_ref().is_some_and(|x| x.load(Ordering::Relaxed))
            }),
        )?;
        db.execute_batch("PRAGMA temp_store=MEMORY; PRAGMA trusted_schema=OFF;")?;
        let tx = db.transaction()?;
        project.check_store(&tx)?;
        let view = revision(&tx)?;
        let frame = Frame {
            reader: self,
            db: &tx,
            binding: binding.clone(),
            grant,
            view,
            summary,
            deadline,
            cancel,
            rows: Cell::new(if summary { 256 } else { 2048 }),
            bytes: Cell::new(if summary { 256 * 1024 } else { 4 * 1024 * 1024 }),
        };
        frame.check()?;
        let mut answer = match action(&frame) {
            Err(Error::Sqlite(rusqlite::Error::SqliteFailure(e, _)))
                if e.code == rusqlite::ErrorCode::OperationInterrupted =>
            {
                frame.check()?;
                return Err(Error::Interrupted("query interrupted".into()));
            }
            other => other?,
        };
        drop(tx);
        project.check_binding(&binding)?;
        if self.access.generation(&binding) != Some(grant) {
            return Err(denied());
        }
        answer["binding"] = json!(binding);
        if answer.get("view").is_none() {
            answer["view"] = json!(view);
        }
        if size(&answer) > if summary { 4096 } else { 65536 } {
            return Err(Error::Limit(format!(
                "open a narrower selection or browse at view {view}"
            )));
        }
        Ok(answer)
    }
}

pub(super) fn size(value: &Value) -> usize {
    value.to_string().len()
}

impl Frame<'_> {
    pub fn access(&self) -> &dyn Access {
        self.reader.access
    }
    pub fn check(&self) -> Result<()> {
        if self
            .cancel
            .as_ref()
            .is_some_and(|x| x.load(Ordering::Relaxed))
        {
            return Err(Error::Interrupted("read cancelled".into()));
        }
        if Instant::now() >= self.deadline {
            return Err(Error::Limit("deadline".into()));
        }
        Ok(())
    }
    pub fn permit(&self, item: &Value) -> Result<()> {
        self.check()?;
        if !self.access().permits(item) {
            return Err(denied());
        }
        Ok(())
    }
    pub fn authorize(&self, data: &Value) -> Result<()> {
        match data {
            Value::Object(o) => {
                if o.contains_key("kind") && (o.contains_key("id") || o.contains_key("key")) {
                    self.permit(data)?;
                }
                for (name, v) in o {
                    if !matches!(
                        name.as_str(),
                        "attributes" | "metadata" | "payload" | "arguments"
                    ) {
                        self.authorize(v)?;
                    }
                }
            }
            Value::Array(items) => {
                for v in items {
                    self.authorize(v)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    pub fn charge(&self, bytes: usize) -> Result<()> {
        self.check()?;
        self.rows.set(
            self.rows
                .get()
                .checked_sub(1)
                .ok_or_else(|| Error::Limit("rows".into()))?,
        );
        self.bytes.set(
            self.bytes
                .get()
                .checked_sub(bytes)
                .ok_or_else(|| Error::Limit("bytes".into()))?,
        );
        Ok(())
    }
    pub fn calculate(
        &self,
        action: impl FnOnce(&mut CalculationBudget) -> Result<Value>,
    ) -> Result<Value> {
        let mut remaining = CalculationBudget {
            rows: self.rows.get(),
            bytes: self.bytes.get(),
            control: crate::query::QueryControl {
                timeout: self.deadline.saturating_duration_since(Instant::now()),
                cancel: self.cancel.clone().unwrap_or_default(),
            },
        };
        let result = action(&mut remaining);
        self.rows.set(remaining.rows.min(self.rows.get()));
        self.bytes.set(remaining.bytes.min(self.bytes.get()));
        self.check()?;
        result
    }
    pub fn collect(&self, sql: &str, args: impl Params) -> Result<Vec<Value>> {
        self.check()?;
        let mut stmt = self.db.prepare_cached(sql)?;
        let mut rows = stmt.query(args)?;
        let mut values = Vec::new();
        while let Some(r) = rows.next()? {
            let raw = r.get_ref(0)?.as_str().map_err(|_| invalid())?;
            self.charge(raw.len())?;
            let item: Value = serde_json::from_str(raw)?;
            self.authorize(&item)?;
            values.push(item);
        }
        Ok(values)
    }
    pub fn resolve(&self, r: &Value) -> Result<Value> {
        self.permit(r)?;
        let v = super::super::resolve(self.db, r)?;
        self.charge(size(&v))?;
        self.authorize(&v)?;
        Ok(v)
    }
}
