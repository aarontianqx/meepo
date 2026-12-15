//! The runs this worker holds: acceptance, lookup by the server's notices, and shutdown.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use meepo_protocol::dispatch::{DispatchResult, RejectReason, RunDispatchParams};
use meepo_protocol::handshake::ReconcileRun;
use tokio::sync::Semaphore;
use tokio_util::task::TaskTracker;

use crate::run::{AcceptedRun, RunEnv, RunHandle, accept, execute, journal_path, session_dir};

/// Finished run ids remembered for `run.reconcile`.
const FINISHED_REMEMBERED: usize = 32;

pub struct Registry {
    env: RunEnv,
    max_slots: u32,
    slots: Semaphore,
    runs: Mutex<HashMap<String, Arc<RunHandle>>>,
    finished: Mutex<VecDeque<String>>,
    draining: AtomicBool,
    tasks: TaskTracker,
}

impl Registry {
    pub fn new(env: RunEnv, max_slots: u32) -> Arc<Registry> {
        Arc::new(Registry {
            env,
            max_slots,
            slots: Semaphore::new(max_slots as usize),
            runs: Mutex::new(HashMap::new()),
            finished: Mutex::new(VecDeque::new()),
            draining: AtomicBool::new(false),
            tasks: TaskTracker::new(),
        })
    }

    /// Answers `run.dispatch`: validates, then runs the turn in the background. A repeat of the
    /// dispatch already held is accepted again; a higher epoch replaces the older dispatch.
    pub fn dispatch(self: &Arc<Self>, params: RunDispatchParams) -> DispatchResult {
        if self.draining.load(Ordering::SeqCst) {
            return rejected(
                RejectReason::Draining,
                "the worker is shutting down".to_owned(),
            );
        }
        if let Some(held) = self.lock_runs().get(&params.run_id) {
            if held.epoch == params.dispatch_epoch {
                return DispatchResult::Accepted;
            }
            held.abort();
        }
        match accept(&self.env, params) {
            Ok(run) => {
                self.start(run);
                DispatchResult::Accepted
            }
            Err((reason, message)) => rejected(reason, message),
        }
    }

    fn start(self: &Arc<Self>, run: AcceptedRun) {
        let handle = run.handle.clone();
        self.lock_runs()
            .insert(handle.run_id.clone(), handle.clone());
        let registry = self.clone();
        self.tasks.spawn(async move {
            // A slot is free in normal operation: the server claims no more than the capacity.
            let permit = registry.slots.acquire().await;
            execute(&registry.env, run).await;
            drop(permit);
            registry.finish(&handle);
        });
    }

    fn finish(&self, handle: &RunHandle) {
        let mut runs = self.lock_runs();
        if runs
            .get(&handle.run_id)
            .is_some_and(|held| held.epoch == handle.epoch)
        {
            runs.remove(&handle.run_id);
            let mut finished = self.finished.lock().unwrap_or_else(PoisonError::into_inner);
            finished.push_back(handle.run_id.clone());
            if finished.len() > FINISHED_REMEMBERED {
                finished.pop_front();
            }
        }
    }

    /// The runs held, as `run.reconcile` reports them.
    pub fn active(&self) -> Vec<ReconcileRun> {
        self.lock_runs()
            .values()
            .map(|run| ReconcileRun {
                run_id: run.run_id.clone(),
                dispatch_epoch: run.epoch,
            })
            .collect()
    }

    pub fn recently_finished(&self) -> Vec<String> {
        let finished = self.finished.lock().unwrap_or_else(PoisonError::into_inner);
        finished.iter().cloned().collect()
    }

    /// How many slots are in use.
    pub fn active_slots(&self) -> u32 {
        self.max_slots - u32::try_from(self.slots.available_permits()).unwrap_or(0)
    }

    /// Stops the runs the server declared invalid.
    pub fn abort_runs(&self, run_ids: &[String]) {
        let runs = self.lock_runs();
        for run in run_ids.iter().filter_map(|id| runs.get(id)) {
            run.abort();
        }
    }

    /// `run.steer`: forwards the message to the run when it still holds `epoch`.
    pub fn steer_run(&self, run_id: &str, epoch: u32, text: String) {
        if let Some(run) = self.lock_runs().get(run_id)
            && run.epoch == epoch
        {
            run.steer(text);
        }
    }

    /// `session.close`: stops the session's runs and deletes its conversation and directory.
    pub fn close_session(&self, session_id: &str) {
        for run in self
            .lock_runs()
            .values()
            .filter(|run| run.session_id.as_deref() == Some(session_id))
        {
            run.abort();
        }
        self.env.live.release(session_id);
        let _ = std::fs::remove_file(journal_path(&self.env.data_dir, session_id));
        let _ = std::fs::remove_dir_all(session_dir(&self.env.data_dir, session_id));
    }

    /// Refuses new dispatches and stops the runs; each reports `cancelled` if it still can.
    pub fn begin_drain(&self) {
        self.draining.store(true, Ordering::SeqCst);
        for run in self.lock_runs().values() {
            run.cancel.cancel();
        }
    }

    /// Resolves when no run task is left; call after [`Registry::begin_drain`].
    pub async fn wait_idle(&self) {
        self.tasks.close();
        self.tasks.wait().await;
    }

    pub fn run_ids(&self) -> Vec<String> {
        self.lock_runs().keys().cloned().collect()
    }

    fn lock_runs(&self) -> MutexGuard<'_, HashMap<String, Arc<RunHandle>>> {
        self.runs.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn rejected(reason: RejectReason, message: String) -> DispatchResult {
    DispatchResult::Rejected { reason, message }
}
