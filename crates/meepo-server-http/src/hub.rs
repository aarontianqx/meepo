//! The registry of connected workers.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use meepo_rpc::Peer;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// One authenticated worker socket.
pub struct Connection {
    pub worker_id: String,
    generation: u64,
    /// Requests and notifications to the worker.
    pub peer: Peer,
    /// Set by `worker.ready`; dispatch to the worker starts only after.
    ready: AtomicBool,
}

impl Connection {
    pub fn mark_ready(&self) {
        self.ready.store(true, Ordering::SeqCst);
    }

    pub fn is_ready(&self) -> bool {
        self.ready.load(Ordering::SeqCst)
    }
}

/// The connected workers, at most one socket per worker id.
#[derive(Default)]
pub struct Hub {
    connections: Mutex<HashMap<String, Arc<Connection>>>,
    generation: AtomicU64,
}

impl Hub {
    /// Registers a new socket for `worker_id`, closing and replacing any older one. Cancelling
    /// `closed` ends the socket.
    pub fn attach(
        &self,
        worker_id: &str,
        out: mpsc::Sender<String>,
        closed: CancellationToken,
    ) -> Arc<Connection> {
        let generation = self.generation.fetch_add(1, Ordering::SeqCst);
        let connection = Arc::new(Connection {
            worker_id: worker_id.to_owned(),
            generation,
            peer: Peer::new(out, closed),
            ready: AtomicBool::new(false),
        });
        let previous = self.lock().insert(worker_id.to_owned(), connection.clone());
        if let Some(previous) = previous {
            previous.peer.closed.cancel();
        }
        connection
    }

    /// Whether `connection` is still the registered socket of its worker.
    pub fn is_current(&self, connection: &Connection) -> bool {
        self.lock()
            .get(&connection.worker_id)
            .is_some_and(|current| current.generation == connection.generation)
    }

    /// Forgets `connection` unless a newer socket already replaced it.
    pub fn detach(&self, connection: &Connection) {
        let mut connections = self.lock();
        if connections
            .get(&connection.worker_id)
            .is_some_and(|c| c.generation == connection.generation)
        {
            connections.remove(&connection.worker_id);
        }
    }

    /// The workers that finished their handshake and may receive dispatches.
    pub fn ready_connections(&self) -> Vec<Arc<Connection>> {
        self.lock()
            .values()
            .filter(|c| c.is_ready())
            .cloned()
            .collect()
    }

    pub fn get(&self, worker_id: &str) -> Option<Arc<Connection>> {
        self.lock().get(worker_id).cloned()
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, Arc<Connection>>> {
        self.connections
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}
