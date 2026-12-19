//! a rebuildable, private database. no durable project connection or writer lock.
use crate::capacity::Grant;
use hunin_core::project::{Project, Result};
use rusqlite::Connection;
use tempfile::NamedTempFile;

pub(crate) struct Scratch {
    pub db: Connection,
    _file: NamedTempFile,
    _grant: Grant,
}
impl Scratch {
    pub fn open(project: &Project) -> Result<Self> {
        let grant = Grant::acquire()?;
        let area = project.directory().join("tmp");
        if !std::fs::symlink_metadata(&area)?.is_dir() {
            return Err(hunin_core::project::Error::ForeignProject);
        }
        let file = NamedTempFile::new_in(area)?;
        let db = Connection::open(file.path())?;
        db.execute_batch("pragma journal_mode=off; pragma synchronous=off; pragma trusted_schema=off; pragma temp_store=memory; pragma mmap_size=0;")?;
        db.pragma_update(None, "cache_size", -(grant.mib() as i64 * 256))?;
        db.execute_batch("begin")?;
        Ok(Self {
            db,
            _file: file,
            _grant: grant,
        })
    }
}
