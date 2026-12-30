//! A command continues independently of the per-turn agent only after promotion.
mod execution;
mod tools;
use crate::{
    bash,
    call::Outcome,
    output_tail::OutputTail,
    shell_process::{self, Finished, Invocation},
};
use meepo_protocol::process::{Process, Report, Status, Verdict};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, VecDeque},
    path::Path,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio_util::sync::CancellationToken;

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct Limits {
    pub foreground_seconds: u64,
    pub timeout_seconds: u64,
    pub per_session: usize,
    pub per_worker: usize,
    pub output_bytes: usize,
    pub page_bytes: usize,
    pub retention_seconds: u64,
    pub history: usize,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            foreground_seconds: 60,
            timeout_seconds: 86400,
            per_session: 10,
            per_worker: 64,
            output_bytes: 1048576,
            page_bytes: 32768,
            retention_seconds: 86400,
            history: 128,
        }
    }
}
impl Limits {
    pub fn valid(&self) -> bool {
        (1..=86400).contains(&self.foreground_seconds)
            && (1..=31536000).contains(&self.timeout_seconds)
            && (1..=256).contains(&self.per_session)
            && (1..=256).contains(&self.per_worker)
            && (4..=16777216).contains(&self.output_bytes)
            && (4..=32768).contains(&self.page_bytes)
            && (1..=31536000).contains(&self.retention_seconds)
            && (1..=512).contains(&self.history)
    }
}

#[async_trait::async_trait]
pub trait Pending: Send + Sync {
    async fn pending(&self) -> bool;
}

#[derive(Clone)]
pub struct Scope {
    pub manager: Arc<Manager>,
    pub space: String,
    pub session: Option<String>,
    pub generation: u64,
    pub run: String,
    pub pending: Option<Arc<dyn Pending>>,
    pub allow_notify: bool,
}
pub struct Manager {
    pub recheck: tokio::sync::Notify,
    limits: Limits,
    commands: Mutex<BTreeMap<String, std::sync::Weak<Job>>>,
    entries: Mutex<BTreeMap<String, Arc<Job>>>,
    tasks: tokio_util::task::TaskTracker,
    shutdown: CancellationToken,
}
struct Job {
    data: Mutex<Data>,
    stop: CancellationToken,
    grants: Mutex<Vec<String>>,
    done: CancellationToken,
}
struct Data {
    meta: Process,
    log: VecDeque<u8>,
    total: u64,
    notify: bool,
    sending: bool,
}
fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(i64::MAX)
}
impl Job {
    fn lock(&self) -> MutexGuard<'_, Data> {
        self.data.lock().unwrap_or_else(PoisonError::into_inner)
    }
    fn stop(&self) {
        let mut d = self.lock();
        d.notify = false;
        if d.meta.status.live() {
            d.meta.status = Status::Stopping;
            self.stop.cancel();
        }
    }
}
impl Data {
    fn append(&mut self, data: &[u8], limit: usize) {
        self.total += data.len() as u64;
        let data = &data[data.len().saturating_sub(limit)..];
        self.log
            .drain(..(self.log.len() + data.len()).saturating_sub(limit));
        self.log.extend(data);
    }
    fn finish(&mut self, finish: &Result<Finished, String>) {
        self.meta.ended_at = Some(now());
        self.meta.status = match finish {
            Ok(Finished::Exited(code)) => {
                self.meta.exit_code = Some(*code);
                if *code == 0 {
                    Status::Completed
                } else {
                    Status::Failed
                }
            }
            Ok(Finished::Aborted) => Status::Stopped,
            Ok(Finished::TimedOut { .. }) => Status::TimedOut,
            Err(_) => Status::Failed,
        };
    }
}
impl Manager {
    pub fn new(limits: Limits) -> Arc<Self> {
        Arc::new(Self {
            recheck: Default::default(),
            limits,
            commands: Mutex::default(),
            entries: Mutex::default(),
            tasks: tokio_util::task::TaskTracker::new(),
            shutdown: CancellationToken::new(),
        })
    }
    fn entries(&self) -> MutexGuard<'_, BTreeMap<String, Arc<Job>>> {
        let mut jobs = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        let cutoff = now().saturating_sub((self.limits.retention_seconds * 1000) as i64);
        let mut ended = Vec::new();
        jobs.retain(|id, j| {
            if let Some(t) = j.lock().meta.ended_at {
                if t < cutoff {
                    return false;
                }
                ended.push((t, id.clone()));
            }
            true
        });
        ended.sort();
        let remove = ended.len().saturating_sub(self.limits.history);
        for (_, id) in ended.into_iter().take(remove) {
            jobs.remove(&id);
        }
        jobs
    }
    fn insert(&self, job: Arc<Job>, scope: &Scope) -> Result<(), String> {
        let mut jobs = self.entries();
        let mut count = 0;
        let mut owned = 0;
        for j in jobs.values() {
            let d = j.lock();
            if d.meta.status.live() {
                count += 1;
                if scope.owns(&d.meta) {
                    owned += 1;
                }
            }
        }
        if self.shutdown.is_cancelled()
            || count >= self.limits.per_worker
            || owned >= self.limits.per_session
        {
            return Err("Background process capacity unavailable. Stop a process or wait.".into());
        }
        let id = job.lock().meta.process_id.clone();
        jobs.insert(id, job);
        self.recheck.notify_one();
        Ok(())
    }
    pub fn active(&self) -> u32 {
        self.entries()
            .values()
            .filter(|j| j.lock().meta.status.live())
            .count() as u32
    }
    pub fn stop(&self, id: &str, run: &str) -> bool {
        if let Some(j) = self.entries().get(id)
            && j.lock().meta.run_id == run
        {
            j.stop();
            true
        } else {
            false
        }
    }
    pub async fn settle(&self, run: &str) {
        let jobs = self
            .entries()
            .values()
            .filter(|j| j.lock().meta.run_id == run)
            .cloned()
            .collect::<Vec<_>>();
        for job in &jobs {
            job.stop();
        }
        for job in jobs {
            job.done.cancelled().await;
        }
        self.retire(|p| p.run_id == run);
    }
    pub fn retire(&self, filter: impl Fn(&Process) -> bool) {
        self.entries().retain(|_, j| {
            let remove = filter(&j.lock().meta);
            if remove {
                j.stop();
            }
            !remove
        });
    }
    pub fn shutdown(&self) {
        self.shutdown.cancel();
        self.retire(|_| true);
        self.tasks.close();
    }
    pub async fn drained(&self) {
        self.tasks.wait().await
    }
    pub fn report(&self, active: &[String]) -> Report {
        let mut report = Report {
            processes: vec![],
            notify: vec![],
        };
        for j in self.entries().values() {
            let mut d = j.lock();
            if d.notify
                && d.meta.ended_at.is_some_and(|at| now() - at >= 750)
                && d.meta
                    .session_id
                    .as_ref()
                    .is_some_and(|s| !active.contains(s))
            {
                d.sending = true;
                report.notify.push(d.meta.process_id.clone());
            }
            report.processes.push(d.meta.clone());
        }
        report
    }
    pub fn apply(&self, verdict: Verdict) {
        let mut jobs = self.entries();
        for id in verdict.acknowledged {
            if let Some(j) = jobs.get(&id) {
                j.lock().notify = false;
            }
        }
        for id in verdict.retire {
            if let Some(j) = jobs.remove(&id) {
                j.stop();
            }
        }
    }
}
impl Scope {
    fn owns(&self, p: &Process) -> bool {
        p.space_id == self.space
            && p.session_id == self.session
            && p.workspace_epoch == self.generation
            && (self.session.is_some() || p.run_id == self.run)
    }
    pub fn take_notices(&self) -> Vec<String> {
        let mut notes = vec![];
        for j in self.manager.entries().values() {
            let mut d = j.lock();
            if d.notify && !d.sending && self.owns(&d.meta) && !d.meta.status.live() {
                notes.push(serde_json::json!({"processId":d.meta.process_id,"status":d.meta.status,"exitCode":d.meta.exit_code}));
                d.notify = false;
            }
        }
        if notes.is_empty() {
            vec![]
        } else {
            vec![format!(
                "<process-update>Background command results: {}. Check process_output when relevant. No new user request.</process-update>",
                serde_json::Value::Array(notes)
            )]
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests;

impl Manager {
    /// Commands may become background jobs after their original shell budget.
    /// Track authorization from launch rather than waiting for promotion.
    pub fn attach_grant(&self, id: &str, run: &str, grant: &str) -> bool {
        let Some(job) = self
            .commands
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(id)
            .and_then(std::sync::Weak::upgrade)
        else {
            return false;
        };
        if job.lock().meta.run_id != run || job.stop.is_cancelled() {
            return false;
        }
        let mut grants = job.grants.lock().unwrap_or_else(PoisonError::into_inner);
        if !grants.iter().any(|g| g == grant) {
            grants.push(grant.to_owned())
        }
        true
    }
    pub fn reconcile_grants(&self, revoked: &[String]) -> Vec<String> {
        let mut live = std::collections::BTreeSet::new();
        for job in self
            .commands
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .filter_map(std::sync::Weak::upgrade)
        {
            if job.done.is_cancelled() {
                continue;
            }
            let grants = job.grants.lock().unwrap_or_else(PoisonError::into_inner);
            if grants.iter().any(|g| revoked.contains(g)) {
                job.stop()
            } else {
                live.extend(grants.iter().cloned())
            }
        }
        live.into_iter().collect()
    }
}
