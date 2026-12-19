use super::*;
use crate::project::{ProjectBinding, revision};
use rusqlite::{OpenFlags, Params};
use std::{
    cell::{Cell, RefCell},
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

/// host authority for the current call. no cached search or cursor grants access.
pub trait Access {
    fn generation(&self, binding: &ProjectBinding) -> Option<u64>;
    /// receives a typed identity or a selector. refusal fails a dependent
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
    pub(super) access: &'a dyn Access,
}

impl Store {
    /// use the same host secret across pages and across authorized clients.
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
    querying: Arc<AtomicBool>,
    cancel: Option<Arc<AtomicBool>>,
    rows: Cell<usize>,
    checked: RefCell<BTreeSet<String>>,
    pub bytes: Cell<usize>,
}

pub(super) fn denied() -> Error {
    Error::Invalid("insufficient authorized scope".into())
}
pub(super) fn invalid() -> Error {
    Error::Invalid("invalid knowledge read".into())
}

fn check_cancelled(cancel: &Option<Arc<AtomicBool>>) -> Result<()> {
    if cancel.as_ref().is_some_and(|x| x.load(Ordering::Relaxed)) {
        return Err(Error::Interrupted("read cancelled".into()));
    }
    Ok(())
}

impl Reader<'_> {
    pub(super) fn read(
        &self,
        summary: bool,
        action: impl FnOnce(&Frame<'_>) -> Result<Value>,
    ) -> Result<Value> {
        self.with_frame(summary, |frame| {
            frame.begin_queries()?;
            action(frame)
        })
    }

    pub(super) fn with_frame(
        &self,
        summary: bool,
        action: impl FnOnce(&Frame<'_>) -> Result<Value>,
    ) -> Result<Value> {
        let deadline = Instant::now() + Duration::from_millis(if summary { 50 } else { 2000 });
        let project = self.store.project();
        let binding = project.binding();
        let grant = self.access.generation(&binding).ok_or_else(denied)?;
        let cancel = self.access.cancellation();
        check_cancelled(&cancel)?;
        let flag = cancel.clone();
        let querying = Arc::new(AtomicBool::new(false));
        let active = querying.clone();
        let mut db = Connection::open_with_flags(
            project.directory().join("project.sqlite"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        db.busy_timeout(Duration::ZERO)?;
        db.progress_handler(
            1000,
            Some(move || {
                active.load(Ordering::Relaxed) && Instant::now() >= deadline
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
            querying,
            cancel: cancel.clone(),
            checked: RefCell::default(),
            rows: Cell::new(if summary { 256 } else { 2048 }),
            bytes: Cell::new(if summary { 256 * 1024 } else { 4 * 1024 * 1024 }),
        };
        check_cancelled(&cancel)?;
        let mut answer = frame.query_result(action(&frame))?;
        drop(tx);
        answer["binding"] = json!(binding);
        if answer.get("view").is_none() {
            answer["view"] = json!(view);
        }
        let bytes = size(&answer);
        project.check_binding(&binding)?;
        if self.access.generation(&binding) != Some(grant) {
            return Err(denied());
        }
        check_cancelled(&cancel)?;
        if bytes > if summary { 4096 } else { 65536 } {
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
    // keep the original deadline across setup. a search needs its authenticated
    // page before sqlite can interrupt work and leave a usable restart.
    pub(super) fn begin_queries(&self) -> Result<()> {
        self.querying.store(true, Ordering::Relaxed);
        self.check()
    }
    pub(super) fn query_result<T>(&self, result: Result<T>) -> Result<T> {
        match result {
            Err(Error::Sqlite(rusqlite::Error::SqliteFailure(e, _)))
                if e.code == rusqlite::ErrorCode::OperationInterrupted =>
            {
                self.check()?;
                Err(Error::Interrupted("query interrupted".into()))
            }
            other => other,
        }
    }
    pub fn check(&self) -> Result<()> {
        check_cancelled(&self.cancel)?;
        if Instant::now() >= self.deadline {
            return Err(Error::Limit("deadline".into()));
        }
        Ok(())
    }
    pub fn permit(&self, item: &Value) -> Result<()> {
        self.check()?;
        self.check_permit(item)
    }
    pub(super) fn permit_input(&self, item: &Value) -> Result<()> {
        check_cancelled(&self.cancel)?;
        self.check_permit(item)
    }
    fn check_permit(&self, item: &Value) -> Result<()> {
        if !self.access().permits(item) {
            return Err(denied());
        }
        Ok(())
    }
    // a reference inside an otherwise readable statement can itself cite
    // a restricted premise. traverse only typed links, once per read. a
    // shared ancestor or a correction pointing back must not recurse forever.
    pub fn authorize(&self, data: &Value) -> Result<()> {
        let mut queue = std::collections::VecDeque::new();
        self.references(data, &mut queue)?;
        while let Some(r) = queue.pop_front() {
            if !self.checked.borrow_mut().insert(r.to_string()) {
                continue;
            }
            self.permit(&r)?;
            let id = r["id"].as_str().ok_or_else(invalid)?;
            let view = r["view"].as_u64().ok_or_else(invalid)?;
            let kind = r["kind"].as_str().ok_or_else(invalid)?;
            if let Some(run) = r["run"].as_str() {
                queue.push_back(json!({"kind":"run","id":run,"view":view}));
            }
            if let Some(source) = r["source"].as_str() {
                self.permit(&json!({"kind":"source","run":r["run"],"id":source,"view":view}))?;
            }
            match kind {
                "entry" | "request" => {
                    let value = super::super::resolve(self.db, &r)?;
                    self.charge(size(&value))?;
                    self.references(&value, &mut queue)?;
                    if let Some(run) = value["run_id"].as_str() {
                        queue.push_back(json!({"kind":"run","id":run,"view":view}));
                    }
                }
                "run" => {
                    let mut stmt = self.db.prepare_cached(include_str!("run_references.sql"))?;
                    let mut rows = stmt.query(params![id, view])?;
                    while let Some(row) = rows.next()? {
                        let text: String = row.get(0)?;
                        self.charge(text.len())?;
                        self.references(&serde_json::from_str(&text)?, &mut queue)?;
                    }
                }
                _ => {}
            }
            if matches!(kind, "entry" | "record") {
                let mut stmt=self.db.prepare_cached("SELECT e.id,e.revision FROM knowledge_edges x JOIN knowledge_entries e ON e.id=x.entry
                    WHERE x.kind=? AND x.run=? AND x.source=? AND x.id=? AND x.role IN ('replaces','corrects_record','contradicts') AND e.revision<=?")?;
                let mut rows = stmt.query(params![
                    kind,
                    r["run"].as_str().unwrap_or_default(),
                    r["source"].as_str().unwrap_or_default(),
                    id,
                    self.view
                ])?;
                while let Some(row) = rows.next()? {
                    let next: String = row.get(0)?;
                    self.charge(next.len() + 8)?;
                    queue.push_back(json!({"kind":"entry","id":next,"view":row.get::<_,u64>(1)?}));
                }
            }
        }
        Ok(())
    }
    fn references(
        &self,
        data: &Value,
        queue: &mut std::collections::VecDeque<Value>,
    ) -> Result<()> {
        match data {
            Value::Object(o) => {
                if let Some(id) = data["investigation"].as_str() {
                    self.permit(&json!({"kind":"investigation","id":id}))?;
                }
                if o.contains_key("kind") && (o.contains_key("id") || o.contains_key("key")) {
                    self.permit(data)?;
                    if o.contains_key("id") && o.contains_key("view") {
                        queue.push_back(data.clone());
                        return Ok(());
                    }
                }
                for (name, v) in o {
                    if !matches!(name.as_str(), "attributes" | "metadata" | "payload") {
                        self.references(v, queue)?;
                    }
                }
            }
            Value::Array(items) => {
                for v in items {
                    self.references(v, queue)?;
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
        self.collect_matching(sql, args, |_| true)
    }
    pub fn collect_matching(
        &self,
        sql: &str,
        args: impl Params,
        matches: impl Fn(&Value) -> bool,
    ) -> Result<Vec<Value>> {
        self.check()?;
        let mut stmt = self.db.prepare_cached(sql)?;
        let mut rows = stmt.query(args)?;
        let mut values = Vec::new();
        while let Some(r) = rows.next()? {
            let raw = r.get_ref(0)?.as_str().map_err(|_| invalid())?;
            self.charge(raw.len())?;
            let item: Value = serde_json::from_str(raw)?;
            if matches(&item) {
                self.authorize(&item)?;
                values.push(item);
            }
        }
        Ok(values)
    }
    pub fn resolve(&self, r: &Value) -> Result<Value> {
        self.permit(r)?;
        if let Some(run) = r["run"].as_str() {
            self.authorize(&json!({"kind":"run","id":run,"view":r["view"]}))?;
        }
        let v = super::super::resolve(self.db, r)?;
        self.charge(size(&v))?;
        if let Some(run) = v["run_id"].as_str() {
            self.authorize(&json!({"kind":"run","id":run,"view":r["view"]}))?;
        }
        self.authorize(&v)?;
        Ok(v)
    }
}

/// a restart invalidates local continuations. a host owning a durable key
/// may supply its own key instead.
pub fn session_key() -> Result<[u8; 32]> {
    static KEY: std::sync::OnceLock<[u8; 32]> = std::sync::OnceLock::new();
    if let Some(k) = KEY.get() {
        return Ok(*k);
    }
    let mut key = [0; 32];
    getrandom::fill(&mut key).map_err(|_| Error::Invalid("cursor key unavailable".into()))?;
    Ok(*KEY.get_or_init(|| key))
}
