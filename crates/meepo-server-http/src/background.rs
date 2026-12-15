//! The loops that hand queued runs to workers, end expired leases, fire schedules and keep
//! tickets and webhook keys tidy.

use std::sync::Arc;
use std::time::Duration;

use meepo_protocol::dispatch::{DispatchResult, RunDispatchParams};
use meepo_protocol::method::{RunAbort, RunDispatch};
use meepo_protocol::notice::RunAbortParams;
use meepo_server_domain::{ExpiredOutcome, ExpiredRun};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::hub::Connection;
use crate::state::AppState;

const TICK: Duration = Duration::from_secs(1);
const MAINTENANCE_TICK: Duration = Duration::from_secs(60);

/// Starts the dispatch and lease-sweep loops; they stop when `shutdown` is cancelled.
pub fn spawn_background(state: Arc<AppState>, shutdown: CancellationToken) -> Vec<JoinHandle<()>> {
    vec![
        tokio::spawn(dispatch_loop(state.clone(), shutdown.clone())),
        tokio::spawn(sweep_loop(state.clone(), shutdown.clone())),
        tokio::spawn(schedule_loop(state.clone(), shutdown.clone())),
        tokio::spawn(maintenance_loop(state, shutdown)),
    ]
}

async fn dispatch_loop(state: Arc<AppState>, shutdown: CancellationToken) {
    loop {
        tokio::select! {
            () = shutdown.cancelled() => return,
            () = state.wake.notified() => {}
            () = tokio::time::sleep(TICK) => {}
        }
        for connection in state.hub.ready_connections() {
            dispatch_to(&state, connection).await;
        }
    }
}

/// Claims what the worker can take and sends each run; a lost send is recovered by the lease.
async fn dispatch_to(state: &Arc<AppState>, connection: Arc<Connection>) {
    let dispatches = match state.worker_api.claim(&connection.worker_id).await {
        Ok(dispatches) => dispatches,
        Err(error) => {
            tracing::error!(%error, worker = %connection.worker_id, "claiming runs failed");
            return;
        }
    };
    for dispatch in dispatches {
        tokio::spawn(send_dispatch(state.clone(), connection.clone(), dispatch));
    }
}

async fn send_dispatch(
    state: Arc<AppState>,
    connection: Arc<Connection>,
    dispatch: RunDispatchParams,
) {
    let (run_id, epoch) = (dispatch.run_id.clone(), dispatch.dispatch_epoch);
    match connection.peer.request::<RunDispatch>(&dispatch).await {
        Ok(DispatchResult::Accepted) => {}
        Ok(DispatchResult::Rejected { reason, message }) => {
            tracing::warn!(%run_id, ?reason, %message, "dispatch rejected");
            if let Err(error) = state
                .worker_api
                .dispatch_rejected(&connection.worker_id, &run_id, epoch, reason)
                .await
            {
                tracing::error!(%error, %run_id, "releasing a rejected dispatch failed");
            }
            state.wake.notify_one();
        }
        // No answer: the run stays dispatched and returns to the queue when its lease ends.
        Err(error) => tracing::warn!(%run_id, %error, "dispatch got no answer"),
    }
}

async fn sweep_loop(state: Arc<AppState>, shutdown: CancellationToken) {
    loop {
        tokio::select! {
            () = shutdown.cancelled() => return,
            () = tokio::time::sleep(TICK) => {}
        }
        match state.worker_api.sweep_leases().await {
            Ok(expired) => {
                if !expired.is_empty() {
                    state.wake.notify_one();
                }
                for run in expired {
                    abort_on_worker(&state, &run).await;
                }
            }
            Err(error) => tracing::error!(%error, "sweeping leases failed"),
        }
    }
}

/// Best effort: the run is already fenced on the server, the notice only saves the worker work.
async fn abort_on_worker(state: &AppState, run: &ExpiredRun) {
    let reason = match run.outcome {
        ExpiredOutcome::Requeued => "dispatch_expired",
        ExpiredOutcome::Failed => "lease_lost",
    };
    if let Some(connection) = state.hub.get(&run.worker_id) {
        let params = RunAbortParams {
            run_id: run.run_id.clone(),
            reason: Some(reason.to_owned()),
        };
        connection.peer.notify::<RunAbort>(&params);
    }
}

async fn schedule_loop(state: Arc<AppState>, shutdown: CancellationToken) {
    loop {
        tokio::select! {
            () = shutdown.cancelled() => return,
            () = tokio::time::sleep(TICK) => {}
        }
        match state.schedules.tick().await {
            Ok(report) => {
                for failure in &report.failures {
                    tracing::error!(%failure, "firing a schedule failed");
                }
                if report.produced_work() {
                    state.wake.notify_one();
                }
            }
            Err(error) => tracing::error!(%error, "ticking schedules failed"),
        }
    }
}

async fn maintenance_loop(state: Arc<AppState>, shutdown: CancellationToken) {
    loop {
        tokio::select! {
            () = shutdown.cancelled() => return,
            () = tokio::time::sleep(MAINTENANCE_TICK) => {}
        }
        match state.housekeeping.expire_unclaimed_tickets().await {
            Ok(0) => {}
            Ok(expired) => tracing::info!(expired, "unclaimed tickets failed"),
            Err(error) => tracing::error!(%error, "sweeping tickets failed"),
        }
        if let Err(error) = state.housekeeping.forget_old_webhook_keys().await {
            tracing::error!(%error, "forgetting webhook keys failed");
        }
    }
}
