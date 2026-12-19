//! The runs this worker holds: acceptance, lookup by the server's notices, and shutdown.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use meepo_protocol::dispatch::{DispatchResult, RejectReason, RunDispatchParams};
use meepo_protocol::handshake::ReconcileRun;
use tokio::sync::Semaphore;
use tokio_util::task::TaskTracker;

use crate::run::{AcceptedRun, RunEnv, RunHandle, accept, execute, journal_path, session_dir};

/// Finished run ids remembered for `run.reconcile`.
const FINISHED_REMEMBERED: usize = 32;

pub struct Registry {
    warnings: Arc<AtomicU32>,
    env: RunEnv,
    max_slots: u32,
    slots: Semaphore,
    runs: Mutex<HashMap<String, Arc<RunHandle>>>,
    finished: Mutex<VecDeque<String>>,
    draining: AtomicBool,
    tasks: TaskTracker,
    tails: Mutex<HashMap<String, tokio::sync::oneshot::Receiver<()>>>,
}

impl Registry {
    pub fn new(env: RunEnv, max_slots: u32) -> Arc<Registry> {
        Arc::new(Registry {
            warnings: Default::default(),
            env,
            max_slots,
            slots: Semaphore::new(max_slots as usize),
            runs: Mutex::new(HashMap::new()),
            finished: Mutex::new(VecDeque::new()),
            draining: AtomicBool::new(false),
            tasks: TaskTracker::new(),
            tails: Mutex::default(),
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

    pub fn warnings(&self) -> u32 {
        self.warnings.load(Ordering::Relaxed)
    }

    pub fn local_sessions(&self) -> Vec<String> {
        // Keep the initial handshake bounded, even on a machine with years of history.
        std::fs::read_dir(self.env.data_dir.join("sessions"))
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|id| id.len() <= 80 && crate::run::check_id(id, "session").is_ok())
            .take(4096)
            .collect()
    }
    pub fn tighten(
        &self,
        sent: tokio::time::Instant,
        limits: std::collections::BTreeMap<String, u64>,
    ) {
        let runs = self.lock_runs();
        for (id, ms) in limits {
            if let Some(run) = runs.get(&id) {
                run.channel.tighten(sent, ms);
            }
        }
    }

    // Reserve in control-message order, before spawning. Dropping the sender releases exactly
    // the next generation, even if tasks are first polled in the opposite order.
    fn reserve(
        &self,
        id: &str,
    ) -> impl std::future::Future<Output = tokio::sync::oneshot::Sender<()>> + Send + use<> {
        let warnings = self.warnings.clone();
        let (done, rx) = tokio::sync::oneshot::channel();
        let prev = {
            let mut tails = self.tails.lock().unwrap_or_else(PoisonError::into_inner);
            tails.retain(|_, rx| {
                matches!(
                    rx.try_recv(),
                    Err(tokio::sync::oneshot::error::TryRecvError::Empty)
                )
            });
            tails.insert(id.to_owned(), rx)
        };
        async move {
            if let Some(mut prev) = prev
                && tokio::time::timeout(std::time::Duration::from_secs(5), &mut prev)
                    .await
                    .is_err()
            {
                warnings.fetch_add(1, Ordering::Relaxed);
                tracing::warn!(
                    "Session directory still in use after grace period, keeping it reserved"
                );
                let _ = prev.await;
            }
            done
        }
    }

    fn start(self: &Arc<Self>, run: AcceptedRun) {
        let handle = run.handle.clone();
        self.lock_runs()
            .insert(handle.run_id.clone(), handle.clone());
        let gate = handle.session_id.as_ref().map(|id| self.reserve(id));
        let registry = self.clone();
        self.tasks.spawn(async move {
            let _generation = match gate {
                Some(ready) => Some(ready.await),
                None => None,
            };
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
        if crate::run::check_id(session_id, "session").is_err() {
            return;
        }
        let warnings = self.warnings.clone();
        for run in self
            .lock_runs()
            .values()
            .filter(|run| run.session_id.as_deref() == Some(session_id))
        {
            run.abort();
        }
        self.env.live.release(session_id);
        let gate = self.reserve(session_id);
        let root = self.env.data_dir.clone();
        let id = session_id.to_owned();
        self.tasks.spawn(async move {
            let generation = gate.await;
            let _ = tokio::task::spawn_blocking(move || {
                let _generation = generation;
                for result in [
                    std::fs::remove_file(journal_path(&root, &id)),
                    std::fs::remove_dir_all(journal_path(&root, &id).with_extension("agents")),
                    std::fs::remove_dir_all(session_dir(&root, &id)),
                ] {
                    if let Err(error) = result
                        && error.kind() != std::io::ErrorKind::NotFound
                    {
                        warnings.fetch_add(1, Ordering::Relaxed);
                        tracing::warn!(%error,"session cleanup left residual files");
                    }
                }
            })
            .await;
        });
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
