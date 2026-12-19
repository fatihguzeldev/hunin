//! one coalesced wake-up per project. only pending work holds a project lease.
use super::{Permission, Store, grant::Grant};
use crate::project::{Error, Project, ProjectBinding, Result};
use std::{
    sync::{
        Arc,
        mpsc::{self, SyncSender},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

/// a trusted host can reuse this handle across writes to the same binding.
/// the last handle closes the queue and waits for already published work.
#[derive(Clone)]
pub struct Indexer(Arc<Worker>);

struct Worker {
    binding: ProjectBinding,
    sender: Option<SyncSender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Indexer {
    pub fn new(project: &Project) -> Result<Self> {
        Self::start(project, None)
    }

    fn start(project: &Project, grant: Option<Grant>) -> Result<Self> {
        let directory = project.directory().to_owned();
        let binding = project.binding();
        let (sender, pending) = mpsc::sync_channel(1);
        let thread = thread::Builder::new()
            .name("hunin-index".into())
            .spawn(move || {
                while pending.recv().is_ok() {
                    let Ok(project) = Project::open_for_index(&directory, &binding) else {
                        continue;
                    };
                    let store = Store {
                        project,
                        grant: grant.clone(),
                    };
                    // a full queue coalesces commits. snapshot after dequeue so
                    // each pass covers those commits without chasing other writers.
                    let Ok(target) = store.project.revision() else {
                        continue;
                    };
                    while let Ok(progress) = store.maintain(false) {
                        if progress.cutoff >= target {
                            break;
                        }
                        // give foreground writers a turn between bounded slices.
                        thread::sleep(Duration::from_millis(1));
                    }
                }
            })?;
        Ok(Self(Arc::new(Worker {
            binding: project.binding(),
            sender: Some(sender),
            thread: Some(thread),
        })))
    }

    pub fn binding(&self) -> &ProjectBinding {
        &self.0.binding
    }

    pub fn attach(&self, mut project: Project) -> Result<Store> {
        if project.binding() != self.0.binding {
            return Err(Error::ForeignProject);
        }
        project.publications = Some(self.clone());
        Ok(Store::new(project))
    }

    pub(crate) fn publish(&self) {
        if let Some(sender) = &self.0.sender {
            let _ = sender.try_send(());
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        drop(self.sender.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Store {
    /// wake only after a publication by this host or a reopened execution owner.
    /// failed slices keep the previous cutoff for a retry on the next wake-up.
    pub fn with_indexer(mut self) -> Result<Self> {
        self.require(Permission::Maintain)?;
        if self.project.publications.is_none() {
            self.project.publications = Some(Indexer::start(&self.project, self.grant.clone())?);
        }
        Ok(self)
    }
}
