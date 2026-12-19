//! one coalesced wake-up per project. only pending work holds a project lease.
use super::Store;
use crate::project::{Error, Project, ProjectBinding, Result};
use rusqlite::ErrorCode;
use std::{
    path::Path,
    sync::{
        Arc, Mutex, OnceLock,
        mpsc::{self, SyncSender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

/// a trusted host can reuse this handle across writes to the same binding.
/// the last handle closes the queue and allows a bounded drain.
#[derive(Clone)]
pub struct Indexer(Arc<Worker>);

struct Worker {
    binding: ProjectBinding,
    sender: Option<SyncSender<()>>,
    thread: Option<JoinHandle<()>>,
    state: Arc<State>,
}

#[derive(Default)]
struct State {
    closing: OnceLock<Instant>,
    failure: Mutex<Option<&'static str>>,
}

fn busy(error: &Error) -> bool {
    match error {
        Error::Sqlite(e) => matches!(
            e.sqlite_error_code(),
            Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
        ),
        Error::Conflict(detail) => detail == "project is in use",
        _ => false,
    }
}

impl State {
    fn retry<T>(&self, deadline: Instant, mut action: impl FnMut() -> Result<T>) -> Result<T> {
        let mut backoff = Duration::from_millis(25);
        loop {
            if self.closing.get().is_some_and(|end| Instant::now() >= *end) {
                return Err(Error::Interrupted("index drain expired".into()));
            }
            match action() {
                Err(e) if busy(&e) && Instant::now() < deadline => {
                    thread::sleep(backoff);
                    backoff = (backoff * 2).min(Duration::from_millis(200));
                }
                outcome => return outcome,
            }
        }
    }

    fn catch_up(&self, directory: &Path, binding: &ProjectBinding) -> Result<()> {
        // snapshot after dequeue so a full queue covers coalesced commits.
        // keep the target across lock failures, even between bounded slices.
        let deadline = Instant::now() + Duration::from_secs(4);
        let project = self.retry(deadline, || Project::open_for_index(directory, binding))?;
        let target = self.retry(deadline, || project.revision())?;
        let store = Store::new(project);
        while self.retry(deadline, || store.maintain(false))?.cutoff < target {
            thread::sleep(Duration::from_millis(1));
        }
        Ok(())
    }
}

impl Indexer {
    pub fn new(project: &Project) -> Result<Self> {
        let directory = project.directory().to_owned();
        let binding = project.binding();
        let (sender, pending) = mpsc::sync_channel(1);
        let state = Arc::new(State::default());
        let worker = state.clone();
        let thread = thread::Builder::new()
            .name("hunin-index".into())
            .spawn(move || {
                while pending.recv().is_ok() {
                    let failure = match worker.catch_up(&directory, &binding) {
                        Ok(()) => None,
                        Err(e) if busy(&e) => Some("index writer busy"),
                        Err(_) => Some("index maintenance failed"),
                    };
                    *worker.failure.lock().unwrap() = failure;
                }
            })?;
        Ok(Self(Arc::new(Worker {
            binding: project.binding(),
            sender: Some(sender),
            thread: Some(thread),
            state,
        })))
    }

    pub fn binding(&self) -> &ProjectBinding {
        &self.0.binding
    }

    /// last failed pass for this host. never expose database paths or payloads.
    pub fn failure(&self) -> Option<&'static str> {
        *self.0.state.failure.lock().unwrap()
    }

    pub fn attach(&self, mut project: Project) -> Result<Store> {
        if project.binding() != self.0.binding {
            return Err(Error::ForeignProject);
        }
        project.publications = Some(self.clone());
        Store::new(project).with_indexer()
    }

    pub(crate) fn publish(&self) {
        if let Some(sender) = &self.0.sender {
            let _ = sender.try_send(());
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(3);
        let _ = self.state.closing.set(deadline);
        drop(self.sender.take());
        if let Some(thread) = self.thread.take() {
            // a filesystem stall must not turn shutdown into an unbounded join.
            while !thread.is_finished() {
                if Instant::now() >= deadline + Duration::from_millis(500) {
                    return;
                }
                thread::sleep(Duration::from_millis(2));
            }
            let _ = thread.join();
        }
    }
}

impl Store {
    /// a fresh writer can resume durable work even if the previous host stopped
    /// or the next request is a replay that publishes no new revision.
    pub fn with_indexer(mut self) -> Result<Self> {
        if self.project.publications.is_none() {
            self.project.publications = Some(Indexer::new(&self.project)?);
        }
        if self.index_behind()? {
            self.project.publications.as_ref().unwrap().publish();
        }
        Ok(self)
    }
}
