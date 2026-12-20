//! link an immutable, framed export to one source before publishing its first batch.
use super::{Digest, Sha256, Spool};
use crate::{
    project::{Error, Project, Result},
    records::SourceHandle,
};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
};

#[derive(Serialize, Deserialize, Debug)]
pub struct Seal {
    id: String,
    pub rows: usize,
    pub bytes: u64,
    pub sha256: String,
    encoding: String,
}

impl Seal {
    fn path(&self, project: &Project) -> Result<PathBuf> {
        let tmp = project.directory().join("tmp");
        if !fs::symlink_metadata(&tmp)?.is_dir()
            || self.id.len() != 32
            || !self.id.bytes().all(|c| c.is_ascii_hexdigit())
        {
            return Err(Error::ForeignProject);
        }
        Ok(tmp.join(format!("sealed-{}", self.id)))
    }
    pub fn attempt(&self) -> String {
        format!("replay-{}", self.id)
    }
    pub fn available(&self, project: &Project) -> Result<bool> {
        let path = self.path(project)?;
        Ok(fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && m.len() == self.bytes))
    }
    pub fn remove(&self, project: &Project) -> Result<()> {
        match fs::remove_file(self.path(project)?) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            r => Ok(r?),
        }
    }
    /// only while holding the exclusive project lease and after matching inventory.
    pub(crate) fn discard_imported(db: &rusqlite::Connection, path: &Path) -> Result<()> {
        let id = path
            .file_name()
            .and_then(|s| s.to_str())
            .and_then(|s| s.strip_prefix("sealed-"))
            .ok_or_else(|| Error::Conflict("unknown or changed capture area".into()))?;
        let body: Option<String> = db
            .query_row(include_str!("imported_seal.sql"), [id], |row| row.get(0))
            .optional()?;
        let body =
            body.ok_or_else(|| Error::Conflict("no completed import for this seal".into()))?;
        let seal: Self = serde_json::from_str(&body)?;
        let changed = || Error::Conflict("sealed recording changed".into());
        let metadata = fs::symlink_metadata(path)?;
        if !metadata.is_file() || metadata.len() != seal.bytes {
            return Err(changed());
        }
        let mut digest = Sha256::new();
        let size = std::io::copy(
            &mut fs::File::open(path)?.take(seal.bytes.saturating_add(1)),
            &mut digest,
        )?;
        if size != seal.bytes || format!("{:x}", digest.finalize()) != seal.sha256 {
            return Err(changed());
        }
        Ok(fs::remove_file(path)?)
    }
    /// make a private snapshot before accepting any rows, even when another
    /// process could modify the retained file between verification and replay.
    pub fn reopen(
        &self,
        project: &Project,
        check: fn(&Path) -> std::io::Result<()>,
    ) -> Result<Spool> {
        if self.encoding != "le32-json" || !self.available(project)? {
            return Err(Error::Invalid("unavailable sealed input".into()));
        }
        let path = self.path(project)?;
        let mut file = fs::File::open(&path)?;
        if !file.metadata()?.is_file() {
            return Err(Error::Invalid("invalid sealed file".into()));
        }
        let mut copy = Spool::checked(&project.directory().join("tmp"), check)?;
        let mut bytes = 0;
        let mut block = vec![0; 128 * 1024];
        loop {
            let n = file.read(&mut block)?;
            if n == 0 {
                break;
            }
            if (bytes + n as u64) / (64 << 20) != bytes / (64 << 20) {
                check(project.directory())?;
            }
            bytes += n as u64;
            if bytes > self.bytes {
                break;
            }
            copy.digest.update(&block[..n]);
            copy.out.write_all(&block[..n])?;
        }
        if bytes != self.bytes || format!("{:x}", copy.digest.clone().finalize()) != self.sha256 {
            return Err(Error::Invalid("sealed recording changed".into()));
        }
        copy.count = self.rows;
        Ok(copy)
    }
}

impl Spool {
    pub fn seal(&mut self, source: &SourceHandle) -> Result<Seal> {
        self.out.flush()?;
        self.out.get_ref().sync_data()?;
        let seal = Seal {
            id: Project::new_id()?,
            rows: self.count,
            bytes: self.out.get_ref().metadata()?.len(),
            sha256: format!("{:x}", self.digest.clone().finalize()),
            encoding: "le32-json".into(),
        };
        let destination = seal.path(source.project())?;
        let path = self
            .path
            .take()
            .ok_or_else(|| Error::Invalid("input already sealed".into()))?;
        path.persist_noclobber(&destination).map_err(|e| e.error)?;
        if let Err(e) = source.event("seal", "profile", serde_json::to_value(&seal)?) {
            let _ = seal.remove(source.project());
            return Err(e);
        }
        Ok(seal)
    }
}

impl SourceHandle {
    pub fn sealed_input(&self, view: u64) -> Result<Option<Seal>> {
        self.project.with_connection(|db| {
            let body: Option<String> = db
                .query_row(
                    "select body from source_events where run=? and source=? and kind='seal'
                 and id='profile' and revision<=?",
                    params![self.run, self.id, view],
                    |r| r.get(0),
                )
                .optional()?;
            Ok(body.map(|s| serde_json::from_str(&s)).transpose()?)
        })
    }
    pub fn published_profile_rows(&self, view: u64) -> Result<u64> {
        self.project.with_connection(|db| Ok(db.query_row(
            "select coalesce(sum(record_count),0) from delivery_batches where run=? and source=?
             and (id glob 'extraction-*' or id glob 'native-*' or id glob 'replay-*') and revision<=?",
            params![self.run,self.id,view],|r|r.get(0))?))
    }
}

impl SourceHandle {
    /// default profile summaries select a completed import instead of its
    /// original prefix. explicit source reads retain both histories.
    pub fn selected_import(&self, view: u64) -> Result<bool> {
        self.project.with_connection(|db| {
            Ok(!db.query_row(
                include_str!("superseded_import.sql"),
                params![self.run, self.id, view],
                |r| r.get::<_, bool>(0),
            )?)
        })
    }
}
