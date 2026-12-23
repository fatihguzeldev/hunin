//! Execution is local to the initialized store. An independently committed
//! fence prevents replay after a rollback of project.sqlite. The dispatch
//! journal is never part of an exported recording.
use super::*;
use std::path::PathBuf;

pub(super) struct Authority {
    path: PathBuf,
    journal: Connection,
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
    pub(super) fn open(path: &Path, project: &str, initialize: bool) -> Result<Self> {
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
        ensure!(
            guard.symlink_metadata()?.is_file(),
            "missing dispatch journal"
        );
        let journal = Connection::open_with_flags(
            guard,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        journal.busy_timeout(Duration::from_secs(5))?;
        journal.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA synchronous=FULL;")?;
        if initialize {
            journal.execute_batch("CREATE TABLE origin(binding TEXT NOT NULL); CREATE TABLE dispatch(request TEXT PRIMARY KEY, revision TEXT NOT NULL UNIQUE);")?;
            journal.execute("INSERT INTO origin VALUES(?)", [binding(path, project)?])?;
        }
        let authority = Self {
            path: path.to_owned(),
            journal,
        };
        authority.check(project)?;
        Ok(authority)
    }

    pub(super) fn verify_live_reader(path: &Path, project: &str) -> Result<()> {
        let journal = Connection::open_with_flags(
            path.with_file_name("dispatch.sqlite"),
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        journal.execute_batch("PRAGMA trusted_schema=OFF;")?;
        Self {
            path: path.into(),
            journal,
        }
        .check(project)
    }

    pub(super) fn check(&self, project: &str) -> Result<()> {
        let original: String = self
            .journal
            .query_row("SELECT binding FROM origin", [], |r| r.get(0))?;
        ensure!(
            original == binding(&self.path, project)?,
            "project copy or replacement, live authority unavailable"
        );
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
