//! The runs this worker holds: acceptance, lookup by the server's notices, and shutdown.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use meepo_protocol::dispatch::{DispatchResult, RejectReason, RunDispatchParams};
use meepo_protocol::handshake::ReconcileRun;
use tokio::sync::Semaphore;
use tokio_util::task::TaskTracker;

use crate::run::{AcceptedRun, RunEnv, RunHandle, accept, execute};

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
            if held.epoch > params.dispatch_epoch {
                return rejected(RejectReason::Invalid, "stale dispatch epoch".into());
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

    pub fn processes(&self) -> &Arc<meepo_tools::processes::Manager> {
        &self.env.processes
    }

    pub fn cli(&self) -> &Arc<crate::cli::Broker> {
        &self.env.cli
    }
    pub fn report(&self) -> meepo_protocol::process::Report {
        let active = self
            .lock_runs()
            .values()
            .filter_map(|r| r.session_id.clone())
            .collect::<Vec<_>>();
        self.processes().report(&active)
    }
    pub fn warnings(&self) -> u32 {
        self.warnings.load(Ordering::Relaxed)
    }

    pub fn local_sessions(&self) -> Vec<String> {
        self.env.live.pinned_sessions()
    }
    pub fn renew(
        &self,
        sent: tokio::time::Instant,
        leases: std::collections::BTreeMap<String, u64>,
    ) {
        let runs = self.lock_runs();
        for (id, ms) in leases {
            if let Some(run) = runs.get(&id) {
                run.channel.renew(sent, ms);
            }
        }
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

    pub fn is_executing(&self, id: &str) -> bool {
        self.lock_runs()
            .get(id)
            .is_some_and(|run| !run.cancel.is_cancelled())
    }

    /// Stops the runs the server declared invalid.
    pub fn abort_runs(&self, run_ids: &[String]) {
        let runs = self.lock_runs();
        self.processes().recheck.notify_one();
        for run in run_ids.iter().filter_map(|id| runs.get(id)) {
            run.abort();
        }
    }

    /// Run-specific aborts fence writers. A delayed close must never abort a new owner.
    pub fn close_session(&self, session_id: &str) {
        self.env.live.release(session_id);
        self.processes().recheck.notify_one();
    }

    /// Refuses new dispatches and stops the runs; each reports `cancelled` if it still can.
    pub fn begin_drain(&self) {
        self.processes().shutdown();
        self.draining.store(true, Ordering::SeqCst);
        for run in self.lock_runs().values() {
            run.cancel.cancel();
        }
    }

    /// Resolves when no run task is left; call after [`Registry::begin_drain`].
    pub async fn wait_idle(&self) {
        self.tasks.close();
        self.tasks.wait().await;
        self.processes().drained().await;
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
