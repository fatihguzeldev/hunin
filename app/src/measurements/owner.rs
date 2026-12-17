//! The host retains one route per live launch. Waiters may disappear without
//! cancelling their work. A route never keeps a dead worker's project lock alive.
use super::{Host, Invocation};
use crate::Error;
use hunin_core::{
    control::{Controller, RequestOutcome, RunIntent, RunRequest, Submission},
    knowledge::Store,
    project::{Error as CoreError, Project, ProjectBinding},
};
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, Error>;

/// A control may have fenced the launch during finalization. Only the owner
/// can confirm cleanup, and late evidence cannot complete a fenced run.
pub(crate) fn finish_launch(
    controller: &Controller,
    launch: &RequestOutcome,
    success: bool,
    report: Value,
) -> Result<RequestOutcome> {
    let key = &launch.request;
    let clean = report["cleanup_pending"] == false;
    if !clean {
        controller.interrupted(key)?;
    }
    let outcome = controller
        .complete(key, launch.generation, success, report.clone())
        .inspect_err(|_| {
            let _ = controller.interrupted(key);
        })?;
    if outcome.state == "uncertain" && clean {
        return Ok(controller.reconcile(key, report, true)?);
    }
    Ok(outcome)
}

struct Route {
    controller: Controller,
    stop: Arc<AtomicBool>,
    finished: Mutex<mpsc::Receiver<()>>,
}

pub(super) struct Background {
    project: ProjectBinding,
    route: Arc<Route>,
    accepted: mpsc::Sender<Result<Worker>>,
}

impl Background {
    pub fn accept(&self, launch: &RequestOutcome) -> Arc<AtomicBool> {
        let _ = self.accepted.send(Ok(Worker {
            project: self.project.clone(),
            launch: launch.clone(),
            route: Arc::downgrade(&self.route),
        }));
        self.route.stop.clone()
    }
}

#[derive(Clone)]
pub struct Worker {
    project: ProjectBinding,
    launch: RequestOutcome,
    route: Weak<Route>,
}

#[derive(Debug)]
pub enum Cancellation {
    Unconfirmed,
    Pending,
    Recorded(Box<RequestOutcome>),
}

impl Host<'_> {
    /// The embedding host must outlive its clients and keep this grant valid until
    /// finalization. Stop requests stay pending through uninterruptible calls.
    pub fn background(&self, root: &Path, id: String, request: Invocation) -> Result<Worker> {
        self.store.project().check_binding(self.project)?;
        let project = self.project.clone();
        let selected = self.store.clone();
        let root = root.to_owned();
        let name = self.name.to_owned();
        let execute = self.execute;
        let bindings = self.bindings.to_vec();
        let artifact = self.artifact.cloned();
        let (tx, rx) = mpsc::channel();
        thread::Builder::new()
            .name("hunin-capture".into())
            .spawn(move || {
                let outcome = (|| -> Result<Worker> {
                    let store = selected.reopen(Project::open_bound(root, &project)?)?;
                    let (finish, finished) = mpsc::channel();
                    let owner = Background {
                        project: project.clone(),
                        accepted: tx.clone(),
                        route: Arc::new(Route {
                            controller: Controller::new(store.project().clone()),
                            stop: Arc::new(AtomicBool::new(false)),
                            finished: Mutex::new(finished),
                        }),
                    };
                    let host = Host {
                        store: &store,
                        project: &project,
                        name: &name,
                        execute,
                        artifact: artifact.as_ref(),
                        bindings: &bindings,
                    };
                    let result = host.run(&id, &request, Some(&owner));
                    drop(finish);
                    // A replay returns the durable status and never becomes another owner.
                    let launch = result?;
                    store.authorize(&json!({"kind":"run","id":launch.run.id}))?;
                    Ok(Worker {
                        project,
                        launch,
                        route: Weak::new(),
                    })
                })();
                let _ = tx.send(outcome);
            })?;
        rx.recv()
            .map_err(|_| Error::Invalid("unconfirmed capture acceptance"))?
    }
}

impl Worker {
    /// The calling owner retains the live route until it has finished cleanup.
    pub(crate) fn scoped<T>(
        project: &Project,
        launch: &RequestOutcome,
        work: impl FnOnce(&Self, Arc<AtomicBool>) -> T,
    ) -> T {
        let (finish, finished) = mpsc::channel::<()>();
        let live = Arc::new(Route {
            controller: Controller::new(project.clone()),
            stop: Arc::new(AtomicBool::new(false)),
            finished: Mutex::new(finished),
        });
        let worker = Self {
            project: project.binding(),
            launch: launch.clone(),
            route: Arc::downgrade(&live),
        };
        let result = work(&worker, live.stop.clone());
        drop(finish);
        result
    }

    pub fn launch(&self) -> &RequestOutcome {
        &self.launch
    }

    /// Give this route only to an authorized controller of this exact launch.
    /// Abandoning an acknowledgment never abandons an accepted cancellation.
    pub fn cancel(&self, store: &Store, id: String, wait: Duration) -> Result<Cancellation> {
        let until = Instant::now() + wait.min(Duration::from_secs(2));
        if store.project().binding() != self.project {
            return Err(CoreError::ForeignProject.into());
        }
        let launch = self.launch.clone();
        let route = self.route.upgrade();
        let selected = store.clone();
        let project = store.project().clone();
        let (tx, rx) = mpsc::channel();
        thread::Builder::new()
            .name("hunin-cancel".into())
            .spawn(move || {
                let result = (|| -> Result<Cancellation> {
                    selected.authorize(&json!({"kind":"run","id":launch.run.id}))?;
                    selected.authorize(&json!({"kind":"request","id":launch.request.id}))?;
                    selected.authorize(&json!({"kind":"request","id":id}))?;
                    let controller = match &route {
                        Some(r) => r.controller.clone(),
                        None => {
                            let c = Controller::new(project.clone());
                            match c.lookup_request(&id) {
                                Ok(_) => c,
                                Err(CoreError::NotFound(_)) => {
                                    return Ok(Cancellation::Unconfirmed);
                                }
                                Err(e) => return Err(e.into()),
                            }
                        }
                    };
                    let submission = controller.submit(RunRequest {
                        project: project.binding(),
                        request_id: Some(id),
                        intent: RunIntent::Cancel {
                            run: launch.run,
                            launch: launch.request.clone(),
                        },
                    })?;
                    let Submission::Accepted(accepted) = submission else {
                        unreachable!("request supplied")
                    };
                    if !accepted.newly_accepted {
                        return Ok(Cancellation::Recorded(Box::new(accepted.outcome)));
                    }
                    let _ = tx.send(Ok(Cancellation::Pending));
                    let control = controller.dispatch(&accepted.outcome.request)?;
                    let live = route.ok_or(Error::Invalid("owner unavailable"))?;
                    live.stop.store(true, Ordering::Release);
                    // Only the worker may touch the process and collectors.
                    let _ = live
                        .finished
                        .lock()
                        .map_err(|_| Error::Invalid("worker unavailable"))?
                        .recv();
                    let state = controller.lookup(&launch.request)?;
                    let clean = matches!(state.state.as_str(), "cancelled" | "reconciled")
                        && state
                            .result
                            .as_ref()
                            .is_some_and(|r| r["cleanup_pending"] == false);
                    if !clean {
                        controller.interrupted(&control.request)?;
                    }
                    let outcome = controller.complete(
                        &control.request,
                        control.generation,
                        clean,
                        json!({"cancelled":clean,"cleanup_pending":!clean}),
                    )?;
                    Ok(Cancellation::Recorded(Box::new(outcome)))
                })();
                let _ = tx.send(result);
            })?;
        let mut status = Cancellation::Unconfirmed;
        while let Ok(update) = rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
            status = update?;
            if !matches!(status, Cancellation::Pending) {
                break;
            }
        }
        Ok(status)
    }
}
