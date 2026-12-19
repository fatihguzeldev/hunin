//! target-only join index. late stacks, pid reuse and duplicate sample keys
//! are resolved after the last event, independently of trace buffer boundaries.
use super::{StackEvent, stacks};
use crate::{
    native::Sample,
    process::{Error, Result},
};
use rusqlite::{Connection, params};
use std::{cell::Cell, path::Path};

pub(in crate::native) struct Join {
    db: Connection,
    file: tempfile::TempPath,
    pending: Cell<usize>,
}

fn error(e: rusqlite::Error) -> Error {
    Error::invalid(format!("etl join scratch: {e}"))
}

impl Join {
    pub(in crate::native) fn new(area: &Path) -> Result<Self> {
        crate::capacity::check_space(area)?;
        let file = tempfile::NamedTempFile::new_in(area)?.into_temp_path();
        let db = Connection::open(&file).map_err(error)?;
        // this database is disposable. only the immutable etl can seed a retry.
        db.execute_batch("PRAGMA journal_mode=OFF; PRAGMA synchronous=OFF; PRAGMA cache_size=-8192; PRAGMA mmap_size=0;
        CREATE TABLE samples(qpc INTEGER,tid INTEGER,data BLOB);
        CREATE TABLE keys(qpc INTEGER,tid INTEGER,n INTEGER DEFAULT 0,w INTEGER DEFAULT 0,first BLOB,second BLOB,PRIMARY KEY(qpc,tid)) WITHOUT ROWID;
        BEGIN").map_err(error)?;
        Ok(Self {
            db,
            file,
            pending: Cell::new(0),
        })
    }

    fn check_space(&self, bytes: usize) -> Result<()> {
        // include room for integer keys and sqlite pages as well as the blobs.
        let pending = self.pending.get() + bytes + 128;
        if pending >= 32 << 20 {
            crate::capacity::check_space(self.file.parent().unwrap())?;
            self.pending.set(0);
        } else {
            self.pending.set(pending);
        }
        Ok(())
    }

    pub(in crate::native) fn sample(&self, sample: &Sample) -> Result<()> {
        let data = serde_json::to_vec(sample).map_err(std::io::Error::from)?;
        self.check_space(data.len())?;
        self.db
            .prepare_cached("INSERT INTO samples VALUES(?,?,?)")
            .map_err(error)?
            .execute(params![sample.timestamp, sample.thread_id, data])
            .map_err(error)?;
        self.db.prepare_cached("INSERT INTO keys(qpc,tid,n) VALUES(?,?,1) ON CONFLICT(qpc,tid) DO UPDATE SET n=n+1").map_err(error)?
            .execute(params![sample.timestamp,sample.thread_id]).map_err(error)?;
        Ok(())
    }
    pub(in crate::native) fn insert(&self, stack: &StackEvent, width: usize) -> Result<()> {
        let data = serde_json::to_vec(&(stack.process_id, width, &stack.addresses))
            .map_err(std::io::Error::from)?;
        self.check_space(data.len())?;
        self.db.prepare_cached("INSERT INTO keys(qpc,tid,w,first) VALUES(?,?,1,?) ON CONFLICT(qpc,tid) DO UPDATE SET w=w+1,
            first=CASE WHEN w=0 THEN excluded.first ELSE first END,
            second=CASE WHEN w=1 THEN excluded.first ELSE second END").map_err(error)?
            .execute(params![stack.timestamp,stack.thread_id,data]).map_err(error)?;
        Ok(())
    }
    pub(super) fn visit(
        &self,
        end: u64,
        mut emit: impl FnMut(Sample, bool, stacks::Index) -> Result<()>,
    ) -> Result<Counts> {
        // timestamps in event headers are nonnegative signed qpc counts.
        let last = end.saturating_sub(1).min(i64::MAX as u64) as i64;
        let limit = if end == 0 { -1 } else { last };
        let counts=self.db.query_row("SELECT count(*) FILTER(WHERE n>1 AND qpc<=?1), count(*) FILTER(WHERE w>1),
            count(*) FILTER(WHERE w=1 AND (n=0 OR qpc>?1)), count(*) FILTER(WHERE n>0 AND qpc>?1) FROM keys",[limit],|r|Ok(Counts{
                duplicate:r.get(0)?,ambiguous:r.get(1)?,unmatched:r.get(2)?,excluded:r.get::<_,usize>(3)?>0
            })).map_err(error)?;
        let mut query = self
            .db
            .prepare(
                "SELECT s.data,k.n,k.w,k.first,k.second FROM samples s CROSS JOIN keys k
            WHERE s.qpc=k.qpc AND s.tid=k.tid AND s.qpc<=? ORDER BY s.rowid",
            )
            .map_err(error)?;
        let mut rows = query.query([limit]).map_err(error)?;
        while let Some(row) = rows.next().map_err(error)? {
            let data: Vec<u8> = row.get(0).map_err(error)?;
            let sample: Sample = serde_json::from_slice(&data).map_err(std::io::Error::from)?;
            let unique = row.get::<_, usize>(1).map_err(error)? == 1;
            let walks: usize = row.get(2).map_err(error)?;
            let mut index = stacks::Index::default();
            if unique && walks <= 2 {
                for i in 0..walks {
                    let data: Vec<u8> = row.get(3 + i).map_err(error)?;
                    let (process_id, width, addresses) =
                        serde_json::from_slice(&data).map_err(std::io::Error::from)?;
                    index.insert(
                        StackEvent {
                            timestamp: sample.timestamp,
                            thread_id: sample.thread_id as u32,
                            process_id,
                            addresses,
                        },
                        width,
                    );
                }
            }
            emit(sample, unique, index)?;
        }
        Ok(counts)
    }
}
pub(super) struct Counts {
    pub duplicate: usize,
    pub ambiguous: usize,
    pub unmatched: usize,
    pub excluded: bool,
}
