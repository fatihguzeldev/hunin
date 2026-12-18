use super::*;
use crate::project::revision;

/// each call makes at most one bounded advance. `cutoff` is the last complete
/// pass, including while a replacement generation is under construction.
#[derive(Clone, Copy, Debug)]
pub struct Progress {
    pub generation: u64,
    pub cutoff: u64,
    pub complete: bool,
}

// only relations supplying selectors need postings. source closures, control
// transitions and reverse links are qualified directly against indexed authority.
const PARTS: &[(&str, &str, &str, &str)] = &[
    (
        "sources",
        "created_revision",
        "source",
        "run,'',id,json_object('definition',json(definition))",
    ),
    ("records", "revision", "record", "run,source,id,body"),
    (
        "contexts",
        "revision",
        "context",
        "run,'',id,json_object('subject',subject)",
    ),
    ("knowledge_entries", "revision", "entry", "'','',id,body"),
    ("runs", "created_revision", "run", "'','',id,conditions"),
    (
        "control_requests",
        "created_revision",
        "run",
        "'','',run_id,CASE WHEN action='launch' THEN json_object('capability',json_extract(arguments,'$.measurement.definition'),'selectors',json_extract(arguments,'$.selectors')) ELSE '{}' END",
    ),
];

// schema versions are source-local. an ordinary schema sharing the name
// of a custom declaration on another source is never a custom hit.
pub(super) fn contract(
    db: &Connection,
    run: &str,
    source: &str,
    schema: &str,
) -> Result<Option<String>> {
    use rusqlite::OptionalExtension;
    Ok(db.query_row("SELECT json_extract(m.value,'$.digest') FROM sources s, json_each(s.definition,'$.metadata.hunin_custom_schemas') m WHERE s.run=? AND s.id=? AND m.key=?",params![run,source,schema], |r|r.get(0)).optional()?)
}

pub(super) fn pinned_keys(db: &Connection, data: &Value, view: u64) -> Result<Keys> {
    let mut out = keys("run", data);
    if let Some(id) = data["capability"]["id"].as_str() {
        use rusqlite::OptionalExtension;
        let body:Option<String>=db.query_row("SELECT body FROM knowledge_entries WHERE id=? AND kind='capability' AND revision<=?",params![id,view], |r|r.get(0)).optional()?;
        if let Some(body) = body {
            out.extend(keys("entry", &serde_json::from_str(&body)?));
        }
    }
    Ok(out)
}

impl Store {
    /// set rebuild on the initial call only. subsequent slices resume the
    /// pending pass, even when new evidence has arrived in the meantime.
    pub fn maintain(&self, rebuild: bool) -> Result<Progress> {
        self.require(super::super::Permission::Maintain)?;
        self.project.transaction(|tx| {
            let result = advance(tx, rebuild)?;
            self.authorized()?;
            Ok(result)
        })
    }
}

// derived tables may be discarded independently of the authority. a read
// cannot recreate them or treat their absence as evidence of no matches.
pub(super) fn available(db: &Connection) -> Result<bool> {
    // the declaration index also marks the first generation with schema postings.
    let present:bool=db.query_row("SELECT count(*)=3 FROM sqlite_schema WHERE name IN ('search_state','search_postings','search_source_declarations_v2')",[],|r|r.get(0))?;
    Ok(present
        && db.query_row("SELECT EXISTS(SELECT 1 FROM search_state)", [], |r| {
            r.get::<_, bool>(0)
        })?)
}

fn advance(tx: &Connection, rebuild: bool) -> Result<Progress> {
    if !available(tx)? {
        tx.execute_batch(SCHEMA)?;
        tx.execute(
            "UPDATE search_state SET generation=0,cutoff=0,building=0,skip=0",
            [],
        )?;
    }
    let now = revision(tx)?;
    let (
        mut generation,
        mut cutoff,
        mut building,
        mut floor,
        mut ceiling,
        mut part,
        mut rev,
        mut pos,
        mut skip,
    ): (u64, u64, u64, u64, u64, usize, u64, i64, usize) = tx.query_row(
        "SELECT generation,cutoff,building,floor,ceiling,part,rev,position,skip FROM search_state",
        [],
        |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
                r.get(8)?,
            ))
        },
    )?;
    if building == 0 {
        if !rebuild && generation > 0 && cutoff == now {
            return Ok(Progress {
                generation,
                cutoff,
                complete: true,
            });
        }
        building = if rebuild || generation == 0 {
            // losing the projection must invalidate previously issued cursors,
            // even when the new pass covers the exact same revisions.
            tx.query_row("SELECT 1 + abs(random() >> 1)", [], |r| r.get(0))?
        } else {
            generation
        };
        floor = if rebuild { 0 } else { cutoff };
        ceiling = now;
        part = 0;
        rev = floor;
        pos = if floor == 0 { -1 } else { i64::MAX };
    }
    let migration: u64 = tx.query_row("SELECT migration FROM knowledge_meta", [], |r| r.get(0))?;
    let mut slots = 4096usize;
    let mut room = 4 * 1024 * 1024usize;
    let mut remaining = 256usize;
    let mut put = tx.prepare("INSERT OR IGNORE INTO search_postings VALUES(?,?,?,?,?,?,?,?)")?;
    'pass: while let Some(&(table, time, kind, fields)) = PARTS.get(part) {
        let mut stmt = tx.prepare(&format!(
            "SELECT {time},rowid,{fields} FROM {table}
                    WHERE ({time},rowid)>(?1,?2) AND {time}<=?3 ORDER BY {time},rowid LIMIT ?4"
        ))?;
        let mut rows = stmt.query(params![rev, pos, ceiling, remaining])?;
        while let Some(row) = rows.next()? {
            let r: u64 = row.get(0)?;
            let publication = if r == 0 { migration } else { r };
            let cost = (2..=5).try_fold(16, |n, i| -> rusqlite::Result<usize> {
                Ok(n + row.get::<_, String>(i)?.len())
            })?;
            if cost > room {
                break 'pass;
            }
            room -= cost;
            remaining -= 1;
            let mut body: Value = serde_json::from_str(&row.get::<_, String>(5)?)?;
            if kind == "record"
                && contract(
                    tx,
                    &row.get::<_, String>(2)?,
                    &row.get::<_, String>(3)?,
                    body["schema"].as_str().ok_or_else(invalid)?,
                )?
                .is_some()
            {
                body["custom_schema"] = json!(true);
            }
            let pairs = if kind == "run" {
                pinned_keys(tx, &body, publication)?
            } else {
                keys(kind, &body)
            };
            for (tag, key) in pairs.into_iter().skip(skip) {
                if slots == 0 {
                    break 'pass;
                }
                put.execute(params![
                    building,
                    tag,
                    key,
                    publication,
                    kind,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?
                ])?;
                skip += 1;
                slots -= 1;
            }
            skip = 0;
            rev = r;
            pos = row.get(1)?;
            if remaining == 0 || slots == 0 {
                break 'pass;
            }
        }
        part += 1;
        rev = floor;
        pos = if floor == 0 { -1 } else { i64::MAX };
    }
    if part == PARTS.len() {
        generation = building;
        cutoff = ceiling;
        building = 0;
    }
    tx.execute("UPDATE search_state SET generation=?,cutoff=?,building=?,floor=?,ceiling=?,part=?,rev=?,position=?,skip=?",
                params![generation,cutoff,building,floor,ceiling,part,rev,pos,skip])?;
    Ok(Progress {
        generation,
        cutoff,
        complete: building == 0 && cutoff == now,
    })
}

impl Store {
    /// enable indexing for this host session and its reopened execution owners.
    /// the worker sleeps between publications, never performs recovery and
    /// exits when the last publishing handle goes away. failed slices leave
    /// the previous cutoff intact for an explicit retry or the next wake-up.
    pub fn with_indexer(mut self) -> Result<Self> {
        self.require(super::super::Permission::Maintain)?;
        if self.project.publications.is_some() {
            return Ok(self);
        }
        let (wake, pending) = std::sync::mpsc::sync_channel(1);
        let worker = self.clone();
        std::thread::Builder::new()
            .name("hunin-index".into())
            .spawn(move || {
                while pending.recv().is_ok() {
                    while let Ok(progress) = worker.maintain(false) {
                        if progress.complete {
                            break;
                        }
                        if let Err(std::sync::mpsc::TryRecvError::Disconnected) = pending.try_recv()
                        {
                            return;
                        }
                        std::thread::yield_now();
                    }
                }
            })?;
        let _ = wake.try_send(());
        self.project.publications = Some(wake);
        Ok(self)
    }
}
