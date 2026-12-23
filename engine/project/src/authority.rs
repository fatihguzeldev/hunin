//! Execution is local to the initialized store. An independently committed
//! fence prevents replay after a rollback of project.sqlite. The dispatch
//! journal is never part of an exported recording.
use super::*;
use std::path::PathBuf;

pub(super) struct Authority {
    path: PathBuf,
    journal: Connection,
    journal_binding: String,
    pub(super) split_locks: bool,
}

fn binding(path: &Path, identity: &str) -> Result<String> {
    let file = path.symlink_metadata()?;
    ensure!(file.is_file(), "project replaced");
    #[cfg(unix)]
    let physical = {
        use std::os::unix::fs::MetadataExt;
        (file.dev(), file.ino())
    };
    #[cfg(not(unix))]
    let physical = file.created()?;
    Ok(digest(&serde_json::to_vec(&(path, physical, identity))?))
}

impl Authority {
    pub(super) fn open(
        path: &Path,
        project: &str,
        initialize: bool,
        split_locks: bool,
    ) -> Result<Self> {
        let guard = path.with_file_name("dispatch.sqlite");
        if initialize {
            let mut opts = fs::OpenOptions::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            opts.create_new(true).write(true).open(&guard)?;
        }
        let journal_binding = binding(&guard, project).context("missing dispatch journal")?;
        let journal = Connection::open_with_flags(
            guard,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        journal.busy_timeout(Duration::from_secs(5))?;
        journal.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA synchronous=FULL;")?;
        if initialize {
            journal.execute_batch("CREATE TABLE origin(binding TEXT NOT NULL); CREATE TABLE dispatch(request TEXT PRIMARY KEY, revision TEXT NOT NULL UNIQUE);")?;
            let store = binding(path, project)?;
            journal.execute(
                "INSERT INTO origin VALUES(?)",
                [format!("v2:{store}:{journal_binding}")],
            )?;
        }
        let authority = Self {
            path: path.to_owned(),
            journal,
            journal_binding,
            split_locks,
        };
        authority.check(project)?;
        Ok(authority)
    }

    pub(super) fn verify_live_reader(path: &Path, project: &str) -> Result<()> {
        let guard = path.with_file_name("dispatch.sqlite");
        let journal_binding = binding(&guard, project)?;
        let journal = Connection::open_with_flags(
            guard,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        journal.execute_batch("PRAGMA trusted_schema=OFF;")?;
        Self {
            path: path.into(),
            journal,
            journal_binding,
            split_locks: false,
        }
        .check(project)
    }

    pub(super) fn check(&self, project: &str) -> Result<()> {
        // A live SQLite connection can still read a journal after a rename.
        // A matching row in that detached file cannot authorize this writer.
        ensure!(
            self.journal_binding == binding(&self.path.with_file_name("dispatch.sqlite"), project)?,
            "dispatch journal replaced, live authority unavailable"
        );
        let original: String = self
            .journal
            .query_row("SELECT binding FROM origin", [], |r| r.get(0))?;
        let store = binding(&self.path, project)?;
        // Older stores have only the project binding. Never rewrite an
        // existing journal based on a path supplied by a new reader.
        ensure!(
            original == store || original == format!("v2:{store}:{}", self.journal_binding),
            "project copy or replacement, live authority unavailable"
        );
        Ok(())
    }

    // Request keys are stored as hex digests. Trial keys live in a separate
    // namespace, independent of any fresh request used to resume an owner.
    pub(super) fn check_position(&self, owner: &str, position: usize) -> Result<()> {
        let key = format!("trial/{owner}/{position}");
        let seen: bool = self.journal.query_row(
            "SELECT EXISTS(SELECT 1 FROM dispatch WHERE request=?)",
            [key],
            |row| row.get(0),
        )?;
        ensure!(
            !seen,
            "experiment position {position} may already have run outside this view, reconciliation required"
        );
        Ok(())
    }

    pub(super) fn fence_position(
        &self,
        owner: &str,
        position: usize,
        revision: &str,
    ) -> Result<()> {
        self.journal
            .execute(
                "INSERT INTO dispatch VALUES(?,?)",
                params![format!("trial/{owner}/{position}"), revision],
            )
            .context(
                "experiment position may already have run outside this view, dispatch blocked",
            )?;
        Ok(())
    }

    // This write precedes the project commit. A crash in between leaves a
    // blocked request, never permission to dispatch it a second time.
    pub(super) fn fence(&self, request: &str, revision: &str) -> Result<()> {
        self.journal
            .execute(
                "INSERT INTO dispatch VALUES(?,?)",
                params![digest(request.as_bytes()), revision],
            )
            .context("dispatch may have occurred outside this view, retry blocked")?;
        Ok(())
    }
}

#[test]
fn prior_project_only_binding_stays_readable_and_unchanged() -> Result<()> {
    let root = tempfile::tempdir()?;
    let db = Project::init(root.path(), None)?;
    let path = root.path().canonicalize()?.join("project.sqlite");
    let old = binding(&path, &db.identity)?;
    drop(db);
    let journal = Connection::open(path.with_file_name("dispatch.sqlite"))?;
    journal.execute("UPDATE origin SET binding=?", [&old])?;
    let mut db = Project::open(root.path(), true)?;
    db.change(|c| c.put(json!({"id":"preserved"})))?;
    let after: String = journal.query_row("SELECT binding FROM origin", [], |r| r.get(0))?;
    assert_eq!(old, after);
    Ok(())
}
