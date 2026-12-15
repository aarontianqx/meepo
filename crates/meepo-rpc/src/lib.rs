//! One end of a JSON-RPC socket: sends typed requests and notifications and matches responses to
//! the callers waiting for them. Both the server and the worker use it, because the channel is
//! symmetric.

use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use meepo_protocol::jsonrpc::{RequestId, RpcError, encode_notification, encode_request};
use meepo_protocol::limits::REQUEST_TIMEOUT_SECONDS;
use meepo_protocol::method::{Notification, Request};
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

type Pending = oneshot::Sender<Result<Value, RpcError>>;

/// Why a request did not produce a result.
#[derive(Debug, thiserror::Error)]
pub enum CallError {
    #[error("the connection is closed")]
    Closed,
    #[error("no response within the request timeout")]
    Timeout,
    #[error("the peer answered with an error: {0:?}")]
    Rpc(RpcError),
    #[error("the response does not match the method: {0}")]
    Decode(serde_json::Error),
}

/// The sending half of a socket plus the table of requests awaiting a response.
pub struct Peer {
    out: mpsc::Sender<String>,
    pending: Mutex<HashMap<RequestId, Pending>>,
    next_id: AtomicI64,
    /// Cancelled when the socket must close; cancelling it also fails every waiting request.
    pub closed: CancellationToken,
}

impl Peer {
    /// A peer that writes frames to `out` and is closed through `closed`.
    pub fn new(out: mpsc::Sender<String>, closed: CancellationToken) -> Peer {
        Peer {
            out,
            pending: Mutex::new(HashMap::new()),
            next_id: AtomicI64::new(1),
            closed,
        }
    }

    /// Queues a raw frame for the socket writer.
    pub async fn send_text(&self, text: String) -> Result<(), CallError> {
        self.out.send(text).await.map_err(|_| CallError::Closed)
    }

    /// Sends a request and waits for its response.
    pub async fn request<R: Request>(&self, params: &R::Params) -> Result<R::Result, CallError> {
        let id = RequestId::Number(self.next_id.fetch_add(1, Ordering::SeqCst));
        let (reply, response) = oneshot::channel();
        self.lock_pending().insert(id.clone(), reply);
        if let Err(error) = self.send_text(encode_request::<R>(&id, params)).await {
            self.lock_pending().remove(&id);
            return Err(error);
        }
        let outcome = tokio::select! {
            () = self.closed.cancelled() => Err(CallError::Closed),
            outcome = tokio::time::timeout(Duration::from_secs(REQUEST_TIMEOUT_SECONDS), response) => {
                match outcome {
                    Err(_) => Err(CallError::Timeout),
                    Ok(Err(_)) => Err(CallError::Closed),
                    Ok(Ok(result)) => result.map_err(CallError::Rpc),
                }
            }
        };
        if outcome.is_err() {
            self.lock_pending().remove(&id);
        }
        serde_json::from_value(outcome?).map_err(CallError::Decode)
    }

    /// Sends a notification without waiting; one that does not fit the queue is dropped, which
    /// the protocol allows for every notification.
    pub fn notify<N: Notification>(&self, params: &N::Params) {
        let _ = self.out.try_send(encode_notification::<N>(params));
    }

    /// Hands a response to the task waiting for it.
    pub fn resolve(&self, id: &RequestId, outcome: Result<Value, RpcError>) {
        if let Some(reply) = self.lock_pending().remove(id) {
            let _ = reply.send(outcome);
        }
    }

    fn lock_pending(&self) -> MutexGuard<'_, HashMap<RequestId, Pending>> {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
