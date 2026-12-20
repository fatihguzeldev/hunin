//! explicit, host-administered storage operations. never run on capture or lookup.
use super::{Error, Project, ProjectBinding, Result, revision};
use rusqlite::Connection;
use serde::Serialize;
use std::{fs, path::Path};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ScratchArea {
    pub name: String,
    pub bytes: u64,
    pub files: u64,
}

#[derive(Debug, Serialize)]
pub struct SourceUsage {
    pub run: String,
    pub source: String,
    pub records: u64,
    pub body_bytes: u64,
}

#[derive(Debug, Serialize)]
pub struct UnresolvedEffect {
    pub caller: String,
    pub id: String,
    pub run: String,
    pub state: String,
    pub cleanup_pending: bool,
}

/// logical payload sizes overlap the database file sizes. filesystem sizes are
/// observations, not part of sqlite's snapshot or a promise of reclaimable space.
#[derive(Debug, Serialize)]
pub struct StorageReport {
    pub binding: ProjectBinding,
    pub revision: u64,
    pub database_bytes: u64,
    pub build_cache_bytes: Option<u64>,
    pub wal_bytes: u64,
    pub shared_memory_bytes: u64,
    pub reusable_page_bytes: u64,
    pub investigations: u64,
    pub runs: u64,
    pub entries: u64,
    pub records: u64,
    pub record_body_bytes: u64,
    pub largest_sources: Vec<SourceUsage>,
    pub open_sources: u64,
    pub owners: u64,
    pub unresolved: u64,
    pub effects: Vec<UnresolvedEffect>,
    pub scratch: Vec<ScratchArea>,
}

// reconciliation receipts snapshot the reviewed effect. only the effect owns cleanup.
pub(super) const UNRESOLVED: &str = "action != 'reconcile' AND (
    state IN ('accepted','dispatched','uncertain') OR json_extract(result,'$.cleanup_pending')=1)";

fn file_size(path: &Path) -> Result<u64> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_file() => Ok(m.len()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(0),
        Err(e) => Err(e.into()),
        _ => Err(Error::Invalid("expected regular project file".into())),
    }
}

pub(super) fn scratch(directory: &Path) -> Result<Vec<ScratchArea>> {
    let root = directory.join("tmp");
    match fs::symlink_metadata(&root) {
        Ok(m) if m.is_dir() => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(e.into()),
        _ => return Err(Error::Invalid("invalid scratch root".into())),
    }
    let mut areas = Vec::new();
    let mut remaining = 100_000usize;
    for area in fs::read_dir(root)? {
        let area = area?;
        if areas.len() >= 4096 {
            return Err(Error::Limit("too many scratch areas".into()));
        }
        let name = area
            .file_name()
            .into_string()
            .map_err(|_| Error::Invalid("invalid scratch name".into()))?;
        areas.push(usage(&area.path(), name, &mut remaining)?);
    }
    areas.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(areas)
}

fn usage(path: &Path, name: String, remaining: &mut usize) -> Result<ScratchArea> {
    let mut item = ScratchArea {
        name,
        bytes: 0,
        files: 0,
    };
    let mut stack = vec![path.to_owned()];
    while let Some(path) = stack.pop() {
        let m = fs::symlink_metadata(&path)?;
        if m.is_dir() {
            for entry in fs::read_dir(path)? {
                *remaining = remaining
                    .checked_sub(1)
                    .ok_or_else(|| Error::Limit("directory inventory".into()))?;
                stack.push(entry?.path());
            }
        } else if m.is_file() {
            item.bytes = item
                .bytes
                .checked_add(m.len())
                .ok_or_else(|| Error::Limit("directory size".into()))?;
            item.files += 1;
        } else {
            return Err(Error::Invalid("unexpected link or device".into()));
        }
    }

    Ok(item)
}

fn count(db: &Connection, sql: &str) -> Result<u64> {
    Ok(db.query_row(sql, [], |r| r.get(0))?)
}

impl Project {
    /// requires administrative access to the entire selected project.
    /// inspect at most 32 largest sources and 64 unresolved requests with exact totals.
    pub fn storage_report(&self) -> Result<StorageReport> {
        self.check_binding(&self.binding())?;
        let dir = self.directory();
        let scratch = scratch(dir)?;
        // compiler files may be evicted while the inventory is being read.
        let cache = self.build_cache_root();
        let build_cache_bytes = match fs::symlink_metadata(&cache) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(0),
            Ok(m) if m.is_dir() => usage(&cache, String::new(), &mut 100_000)
                .ok()
                .map(|u| u.bytes),
            _ => None,
        };
        self.with_connection(|db| self.inventory(db, scratch, build_cache_bytes))
    }

    fn inventory(
        &self,
        db: &mut Connection,
        scratch: Vec<ScratchArea>,
        build_cache_bytes: Option<u64>,
    ) -> Result<StorageReport> {
        let dir = self.directory();
        let tx = db.transaction()?;
        self.check_store(&tx)?;
        let largest_sources = tx
            .prepare(
                "SELECT run,source,count(*),sum(body_bytes) FROM records
                 GROUP BY run,source ORDER BY 4 DESC,1,2 LIMIT 32",
            )?
            .query_map([], |r| {
                Ok(SourceUsage {
                    run: r.get(0)?,
                    source: r.get(1)?,
                    records: r.get(2)?,
                    body_bytes: r.get(3)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        let query = format!(
                "SELECT caller,id,run_id,state,coalesce(json_extract(result,'$.cleanup_pending')=1,0)
                 FROM control_requests WHERE {UNRESOLVED} ORDER BY created_revision,caller,id LIMIT 64"
            );
        let effects = tx
            .prepare(&query)?
            .query_map([], |r| {
                Ok(UnresolvedEffect {
                    caller: r.get(0)?,
                    id: r.get(1)?,
                    run: r.get(2)?,
                    state: r.get(3)?,
                    cleanup_pending: r.get(4)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        let (records, record_body_bytes) = tx.query_row(
            "SELECT count(*),coalesce(sum(body_bytes),0) FROM records",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        Ok(StorageReport {
            binding: self.binding(),
            revision: revision(&tx)?,
            build_cache_bytes,
            database_bytes: file_size(&dir.join("project.sqlite"))?,
            wal_bytes: file_size(&dir.join("project.sqlite-wal"))?,
            shared_memory_bytes: file_size(&dir.join("project.sqlite-shm"))?,
            reusable_page_bytes: count(&tx, "PRAGMA freelist_count")?
                * count(&tx, "PRAGMA page_size")?,
            investigations: count(&tx, "SELECT count(*) FROM investigations")?,
            runs: count(&tx, "SELECT count(*) FROM runs")?,
            entries: count(&tx, "SELECT count(*) FROM knowledge_entries")?,
            open_sources: count(&tx, "SELECT count(*) FROM sources WHERE closed=0")?,
            owners: count(&tx, "SELECT count(*) FROM control_owners")?,
            unresolved: count(
                &tx,
                &format!("SELECT count(*) FROM control_requests WHERE {UNRESOLVED}"),
            )?,
            records,
            record_body_bytes,
            largest_sources,
            effects,
            scratch,
        })
    }
}
