//! The event plane of one run: numbers events, keeps them until the server acknowledges them and
//! resends across reconnects.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use meepo_protocol::delta::{DeltaChannel, RunDelta};
use meepo_protocol::error::ErrorReason;
use meepo_protocol::events::{AppendParams, CanonicalEvent, SequencedEvent};
use meepo_protocol::jsonrpc::RpcError;
use meepo_protocol::limits::EVENTS_BATCH_MAX;
use meepo_protocol::method::{Delta, EventsAppend};
use tokio::sync::Mutex;

/// Pause before resending after a transient server error.
const RETRY_DELAY: Duration = Duration::from_millis(200);

use crate::link::Link;
use meepo_protocol::{
    method::{HistoryResolve, ToolCall},
    tool::{HistoryResolveParams, HistoryTarget, ToolCallParams},
};

/// Why events could not be made durable.
#[derive(Debug, PartialEq, Eq)]
pub enum AppendFailure {
    /// The server no longer accepts events from this run; it must stop.
    Fenced,
    /// The server refused the events as invalid; resending cannot help.
    Rejected(String),
}

struct Queue {
    next_seq: u64,
    unacked: VecDeque<SequencedEvent>,
}

/// Sends one run's events in order and tells when each is durable.
pub struct RunChannel {
    lease: tokio::sync::watch::Sender<Option<tokio::time::Instant>>,
    deadline: tokio::sync::watch::Sender<Option<tokio::time::Instant>>,
    pub fenced: tokio_util::sync::CancellationToken,
    run_id: String,
    epoch: u32,
    link: Arc<Link>,
    queue: Mutex<Queue>,
    /// Set once the server fenced the run or refused its events; nothing more is sent.
    failed: AtomicBool,
}

#[async_trait::async_trait]
impl meepo_agent::ExecutionGate for RunChannel {
    async fn wait(&self) -> bool {
        let mut link = self.link.subscribe();
        let mut lease = self.lease.subscribe();
        loop {
            // An append holds this lock until even a lost acknowledgement has been resolved.
            let queue = self.queue.lock().await;
            let live = link
                .borrow_and_update()
                .as_ref()
                .is_some_and(|p| !p.closed.is_cancelled());
            let valid = lease
                .borrow_and_update()
                .is_some_and(|end| end > tokio::time::Instant::now());
            if self.fenced.is_cancelled() || self.has_failed() {
                return false;
            }
            if live && valid {
                if queue.unacked.is_empty() {
                    return true;
                }
                // A cancelled child can leave its append in the shared queue.
                drop(queue);
                if self.append(Vec::new()).await.is_err() {
                    return false;
                }
                continue;
            }
            drop(queue);
            tokio::select! { _=link.changed()=>{}, _=lease.changed()=>{} }
        }
    }
}

impl RunChannel {
    pub fn renew(&self, sent: tokio::time::Instant, ms: u64) {
        let end = sent.checked_add(Duration::from_millis(ms));
        self.lease.send_if_modified(|old| {
            if end > *old {
                *old = end;
                true
            } else {
                false
            }
        });
    }

    pub async fn resolve_history(
        &self,
        reference: Option<String>,
    ) -> Result<Option<HistoryTarget>, String> {
        self.link
            .request_durable::<HistoryResolve>(&HistoryResolveParams {
                run_id: self.run_id.clone(),
                dispatch_epoch: self.epoch,
                session_ref: reference,
            })
            .await
            .map_err(|e| e.message)
    }

    pub async fn recorded_history(
        &self,
        name: &str,
        args: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        self.link
            .request_durable::<ToolCall>(&ToolCallParams {
                run_id: self.run_id.clone(),
                dispatch_epoch: self.epoch,
                name: name.into(),
                args,
                binding_id: None,
                idempotency_key: uuid::Uuid::new_v4().to_string(),
            })
            .await
            .map(|r| r.result)
            .map_err(|e| e.message)
    }

    pub async fn input_pending(&self) -> bool {
        // A stale hint is worthless. Leave reconnects and retries to the next probe.
        let Some(peer) = self.link.peer() else {
            return false;
        };
        peer.request::<meepo_protocol::method::InputPending>(
            &meepo_protocol::notice::InputPendingParams {
                run_id: self.run_id.clone(),
                dispatch_epoch: self.epoch,
            },
        )
        .await
        .unwrap_or(false)
    }

    pub async fn take_input(&self, finishing: bool) -> Result<Vec<String>, RpcError> {
        self.link
            .request_durable::<meepo_protocol::method::TakeInput>(
                &meepo_protocol::notice::TakeInputParams {
                    run_id: self.run_id.clone(),
                    dispatch_epoch: self.epoch,
                    finishing,
                    batch_id: uuid::Uuid::new_v4().to_string(),
                },
            )
            .await
    }

    pub fn tighten(&self, sent: tokio::time::Instant, ms: u64) {
        let Some(end) = sent.checked_add(Duration::from_millis(ms)) else {
            return;
        };
        self.deadline.send_if_modified(|current| {
            if current.is_some_and(|old| old <= end) {
                return false;
            }
            *current = Some(end);
            true
        });
    }

    pub async fn expired(&self) {
        let mut rx = self.deadline.subscribe();
        loop {
            let end = *rx.borrow_and_update();
            tokio::select! {
                _=rx.changed()=>{},
                ()=async {if let Some(end)=end{tokio::time::sleep_until(end).await}else{std::future::pending().await}}=>return,
            }
        }
    }

    pub fn new(run_id: String, epoch: u32, link: Arc<Link>) -> RunChannel {
        RunChannel {
            run_id,
            epoch,
            link,
            lease: tokio::sync::watch::channel(None).0,
            deadline: tokio::sync::watch::channel(None).0,
            fenced: tokio_util::sync::CancellationToken::new(),
            queue: Mutex::new(Queue {
                next_seq: 1,
                unacked: VecDeque::new(),
            }),
            failed: AtomicBool::new(false),
        }
    }

    /// Whether the server fenced the run or refused its events. The run's fate is then the
    /// server's to decide, so the worker reports nothing further.
    pub fn has_failed(&self) -> bool {
        self.failed.load(Ordering::SeqCst)
    }

    /// Appends `events` and returns once the server holds all of them, however many reconnects
    /// that takes. This wait is the barrier: the caller starts no further step before it ends.
    pub async fn append(&self, events: Vec<CanonicalEvent>) -> Result<(), AppendFailure> {
        if self.has_failed() {
            return Err(AppendFailure::Rejected(
                "an earlier append failed".to_owned(),
            ));
        }
        let mut queue = self.queue.lock().await;
        for event in events {
            let seq = queue.next_seq;
            queue.next_seq += 1;
            queue.unacked.push_back(SequencedEvent { seq, event });
        }
        let result = tokio::select! {
            biased;
            ()=self.fenced.cancelled()=>Err(AppendFailure::Fenced),
            result=self.flush(&mut queue)=>result,
        };
        if result.is_err() {
            self.failed.store(true, Ordering::SeqCst);
        }
        result
    }

    /// Sends a streamed fragment on a best-effort basis.
    pub fn delta(&self, channel: DeltaChannel) {
        if let Some(peer) = self.link.peer() {
            let params = RunDelta {
                run_id: self.run_id.clone(),
                channel,
            };
            peer.notify::<Delta>(&params);
        }
    }

    async fn flush(&self, queue: &mut Queue) -> Result<(), AppendFailure> {
        while !queue.unacked.is_empty() {
            let batch: Vec<SequencedEvent> = queue
                .unacked
                .iter()
                .take(EVENTS_BATCH_MAX)
                .cloned()
                .collect();
            let params = AppendParams {
                run_id: self.run_id.clone(),
                dispatch_epoch: self.epoch,
                events: batch,
            };
            let sent = tokio::time::Instant::now();
            match self.link.request_durable::<EventsAppend>(&params).await {
                Ok(result) => {
                    if let Some(ms) = result.lease_ms {
                        self.renew(sent, ms);
                    }
                    if let Some(ms) = result.remaining_ms {
                        self.tighten(sent, ms);
                    }
                    drop_acked(queue, result.acked_through);
                }
                Err(error) => match error.reason() {
                    Some(ErrorReason::Fenced) => return Err(AppendFailure::Fenced),
                    Some(ErrorReason::SequenceGap) => {
                        let acked = acked_through_of(&error);
                        let first = queue.unacked.front().map_or(0, |event| event.seq);
                        if acked + 1 < first {
                            return Err(AppendFailure::Rejected(
                                "the server holds fewer events than were acknowledged".to_owned(),
                            ));
                        }
                        drop_acked(queue, acked);
                    }
                    Some(ErrorReason::Unavailable | ErrorReason::RateLimited) => {
                        tokio::time::sleep(RETRY_DELAY).await;
                    }
                    _ => return Err(AppendFailure::Rejected(error.message)),
                },
            }
        }
        Ok(())
    }
}

fn drop_acked(queue: &mut Queue, acked_through: u64) {
    while queue
        .unacked
        .front()
        .is_some_and(|event| event.seq <= acked_through)
    {
        queue.unacked.pop_front();
    }
}

fn acked_through_of(error: &RpcError) -> u64 {
    error
        .data
        .as_ref()
        .and_then(|data| data.detail.as_ref())
        .and_then(|detail| detail.get("ackedThrough"))
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0)
}

#[async_trait::async_trait]
impl meepo_tools::processes::Pending for RunChannel {
    async fn pending(&self) -> bool {
        self.input_pending().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test(start_paused = true)]
    async fn reconnect_only_shortens_a_deadline_and_accounts_for_transit() {
        let channel = RunChannel::new("run".into(), 1, Arc::new(Link::new()));
        let start = tokio::time::Instant::now();
        channel.tighten(start, 7200000);
        tokio::time::advance(Duration::from_secs(2)).await;
        channel.tighten(start, 5000);
        channel.tighten(tokio::time::Instant::now(), 7200000);
        channel.expired().await;
        assert_eq!(start.elapsed(), Duration::from_secs(5));
    }
}

#[cfg(test)]
mod admission {
    use super::*;
    use meepo_agent::ExecutionGate;
    use tokio::time::{Instant, advance, timeout};
    use tokio_util::sync::CancellationToken;

    #[tokio::test(start_paused = true)]
    async fn admission_is_local_and_requires_both_connection_and_live_lease() {
        let link = Arc::new(Link::new());
        let channel = RunChannel::new("run".into(), 1, link.clone());
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        let peer = Arc::new(meepo_rpc::Peer::new(tx, CancellationToken::new()));
        link.connect(peer.clone());
        let tick = Duration::from_millis(1);
        assert!(timeout(tick, channel.wait()).await.is_err());
        channel.renew(Instant::now(), 45_000);
        for _ in 0..20 {
            assert_eq!(timeout(tick, channel.wait()).await, Ok(true));
        }
        assert!(rx.try_recv().is_err());
        link.disconnect();
        assert!(timeout(tick, channel.wait()).await.is_err());
        advance(Duration::from_secs(45)).await;
        link.connect(peer.clone());
        assert!(timeout(tick, channel.wait()).await.is_err());
        channel.renew(Instant::now(), 45_000);
        assert_eq!(timeout(tick, channel.wait()).await, Ok(true));
        peer.closed.cancel();
        assert!(timeout(tick, channel.wait()).await.is_err());
    }
}

impl RunChannel {
    pub(crate) fn id(&self) -> &str {
        &self.run_id
    }
    pub(crate) async fn access(
        &self,
        mut request: meepo_protocol::tool::AccessRequest,
    ) -> Result<meepo_protocol::tool::AccessReply, String> {
        request.run_id.clone_from(&self.run_id);
        request.dispatch_epoch = self.epoch;
        let peer = self.link.peer().ok_or("Identity broker offline")?;
        peer.request::<meepo_protocol::method::AccessResolve>(&request)
            .await
            .map_err(|_| "Identity request failed. Check the current grant.".into())
    }
}
