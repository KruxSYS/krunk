//! Background jobs: run slow work (Argon2 key derivation) on a worker
//! thread and continue on the UI thread with the result.

use super::Browser;
use crate::log::warning;
use std::any::Any;
use std::sync::mpsc;

/// `WM_APP` code: a background job finished.
pub(super) const APP_JOB: usize = 3;

pub(super) type JobResult = (u64, Box<dyn Any + Send>);
pub(super) type JobDone = Box<dyn FnOnce(&Browser, Box<dyn Any + Send>)>;

/// Work for a worker thread.
type Task = Box<dyn FnOnce() + Send>;

struct Job {
    id: u64,
    run: Task,
}

/// One long-lived worker thread that runs boxed jobs in order (started at the first job). A job
/// that panics is logged and skipped; the thread goes on.
pub(super) struct Worker {
    name: &'static str,
    tx: std::cell::RefCell<Option<mpsc::Sender<Task>>>,
}

impl Worker {
    pub fn new(name: &'static str) -> Worker {
        Worker { name, tx: Default::default() }
    }

    fn run(&self, job: Task) -> bool {
        let mut tx = self.tx.borrow_mut();
        let job = match tx.as_ref() {
            Some(t) => match t.send(job) {
                Ok(()) => return true,
                // The thread is gone: a new one.
                Err(mpsc::SendError(job)) => job,
            },
            None => job,
        };
        let (t, rx) = mpsc::channel::<Task>();
        let name = self.name;
        let spawned = std::thread::Builder::new().name(name.to_string()).spawn(move || {
            for job in rx {
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(job)).is_err() {
                    warning!("a {name} job panicked");
                }
            }
        });
        if spawned.is_err() {
            return false;
        }
        let ok = t.send(job).is_ok();
        *tx = Some(t);
        ok
    }
}

pub(super) struct Jobs {
    next: std::cell::Cell<u64>,
    pending: std::cell::RefCell<std::collections::HashMap<u64, JobDone>>,
    tx: mpsc::Sender<JobResult>,
    rx: mpsc::Receiver<JobResult>,
}

impl Jobs {
    pub fn new() -> Jobs {
        let (tx, rx) = mpsc::channel();
        Jobs { next: std::cell::Cell::new(1), pending: Default::default(), tx, rx }
    }
}

impl Browser {
    /// Runs `work` on a new thread; `done` runs on the UI thread afterwards.
    pub(super) fn spawn_job<R: Send + 'static>(
        &self,
        name: &str,
        work: impl FnOnce() -> R + Send + 'static,
        done: impl FnOnce(&Browser, R) + 'static,
    ) {
        let Some(Job { id, run }) = self.job(work, done) else { return };
        let spawned = std::thread::Builder::new().name(name.to_string()).spawn(run);
        if spawned.is_err() {
            warning!("could not start background job {name}");
            self.jobs.pending.borrow_mut().remove(&id);
        }
    }

    /// Runs `work` on `worker` (one long-lived thread, one job at a time, in order); `done` runs
    /// on the UI thread afterwards (0.38.0: sync's jobs, no thread per job).
    pub(super) fn serial_job<R: Send + 'static>(
        &self,
        worker: &Worker,
        work: impl FnOnce() -> R + Send + 'static,
        done: impl FnOnce(&Browser, R) + 'static,
    ) {
        let Some(Job { id, run }) = self.job(work, done) else { return };
        if !worker.run(run) {
            warning!("could not start the {} worker", worker.name);
            self.jobs.pending.borrow_mut().remove(&id);
        }
    }

    fn job<R: Send + 'static>(
        &self,
        work: impl FnOnce() -> R + Send + 'static,
        done: impl FnOnce(&Browser, R) + 'static,
    ) -> Option<Job> {
        let window = self.app()?;
        let id = self.jobs.next.get();
        self.jobs.next.set(id + 1);
        self.jobs.pending.borrow_mut().insert(
            id,
            Box::new(move |b, any| {
                if let Ok(r) = any.downcast::<R>() {
                    done(b, *r);
                }
            }),
        );
        let tx = self.jobs.tx.clone();
        let notifier = window.notifier();
        Some(Job {
            id,
            run: Box::new(move || {
                let r = work();
                let _ = tx.send((id, Box::new(r)));
                notifier.notify(APP_JOB);
            }),
        })
    }

    /// `WM_APP(APP_JOB)`: finish every completed job.
    pub(super) fn jobs_ready(&self) {
        while let Ok((id, result)) = self.jobs.rx.try_recv() {
            let done = self.jobs.pending.borrow_mut().remove(&id);
            if let Some(done) = done {
                done(self, result);
            }
        }
    }
}
