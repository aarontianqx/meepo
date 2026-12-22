//! The worker's current connection to the server, shared with every run.

use std::future::pending;
use std::sync::Arc;

use meepo_protocol::jsonrpc::RpcError;
use meepo_protocol::method::Request;
use meepo_rpc::{CallError, Peer};
use tokio::sync::watch;

/// Holds the connection that completed its handshake, if any. Runs outlive connections: a run
/// that loses the link waits here for the next one.
pub struct Link {
    current: watch::Sender<Option<Arc<Peer>>>,
}

impl Link {
    pub fn new() -> Link {
        Link {
            current: watch::Sender::new(None),
        }
    }

    /// Makes `peer` the connection runs use.
    pub fn connect(&self, peer: Arc<Peer>) {
        self.current.send_replace(Some(peer));
    }

    pub fn disconnect(&self) {
        self.current.send_replace(None);
    }

    /// The connection right now, if there is one.
    pub fn peer(&self) -> Option<Arc<Peer>> {
        self.current.borrow().clone()
    }

    pub fn subscribe(&self) -> watch::Receiver<Option<Arc<Peer>>> {
        self.current.subscribe()
    }

    /// Sends `params`, and when the connection drops mid-request waits for the next connection and
    /// sends again. Only for requests the server answers idempotently. Fails only with the
    /// server's own error.
    pub async fn request_durable<R: Request>(
        &self,
        params: &R::Params,
    ) -> Result<R::Result, RpcError> {
        let mut stale: Option<Arc<Peer>> = None;
        loop {
            let peer = self.next_peer(stale.as_ref()).await;
            match peer.request::<R>(params).await {
                Ok(result) => return Ok(result),
                Err(CallError::Rpc(error)) => return Err(error),
                Err(CallError::Decode(error)) => return Err(RpcError::internal(error.to_string())),
                Err(CallError::Timeout) => {
                    // An unresponsive peer is a dead one; the supervisor reconnects.
                    peer.closed.cancel();
                    stale = Some(peer);
                }
                Err(CallError::Closed) => stale = Some(peer),
            }
        }
    }

    /// The current connection, waiting for one that is not `stale`.
    async fn next_peer(&self, stale: Option<&Arc<Peer>>) -> Arc<Peer> {
        let mut changes = self.current.subscribe();
        loop {
            let candidate = changes.borrow_and_update().clone();
            if let Some(peer) = candidate
                && stale.is_none_or(|stale| !Arc::ptr_eq(stale, &peer))
            {
                return peer;
            }
            if changes.changed().await.is_err() {
                pending::<()>().await; // the link is gone with its worker
            }
        }
    }
}
