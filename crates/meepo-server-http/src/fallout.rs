//! Telling workers about what the server ended on its own.

use meepo_protocol::method::{RunAbort, SessionClose};
use meepo_protocol::notice::{RunAbortParams, SessionCloseParams};
use meepo_server_domain::{Fallout, WorkerLink};

use crate::state::AppState;

/// Best effort: the runs are already fenced on the server, the notices only save workers work.
pub fn tell_workers(state: &AppState, fallout: &Fallout, reason: &str) {
    for ended in &fallout.interrupted {
        abort_on_worker(state, &ended.worker_id, &ended.run_id, reason);
    }
    for closed in &fallout.closed_sessions {
        let Some(connection) = closed.worker_id.as_deref().and_then(|id| state.hub.get(id)) else {
            continue;
        };
        let params = SessionCloseParams {
            session_id: closed.session_id.clone(),
        };
        connection.peer.notify::<SessionClose>(&params);
    }
    state.wake.notify_one();
}

/// Tells the worker holding `run_id` to stop it.
pub fn abort_on_worker(state: &AppState, worker_id: &str, run_id: &str, reason: &str) {
    if let Some(connection) = state.hub.get(worker_id) {
        let params = RunAbortParams {
            run_id: run_id.to_owned(),
            reason: Some(reason.to_owned()),
        };
        connection.peer.notify::<RunAbort>(&params);
    }
}

impl WorkerLink for AppState {
    fn wake(&self) {
        self.wake.notify_one();
    }

    fn tell_fallout(&self, fallout: &Fallout, reason: &str) {
        tell_workers(self, fallout, reason);
    }

    fn abort_run(&self, worker_id: &str, run_id: &str, reason: &str) {
        abort_on_worker(self, worker_id, run_id, reason);
    }

    fn online_workers(&self) -> Vec<String> {
        self.hub
            .ready_connections()
            .iter()
            .map(|connection| connection.worker_id.clone())
            .collect()
    }
}
