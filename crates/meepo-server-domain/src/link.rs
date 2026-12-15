//! What the chat adapters need from the worker transport, and the live stream of text deltas.

use tokio::sync::broadcast;

use crate::Fallout;

/// The worker transport as the chat adapters see it.
pub trait WorkerLink: Send + Sync {
    /// Tells the dispatch loop that work may have become dispatchable.
    fn wake(&self);
    /// Tells workers about the runs and sessions the server ended on its own. Best effort.
    fn tell_fallout(&self, fallout: &Fallout, reason: &str);
    /// Tells the worker holding `run_id` to stop it. Best effort.
    fn abort_run(&self, worker_id: &str, run_id: &str, reason: &str);
    /// The workers connected and ready to take runs.
    fn online_workers(&self) -> Vec<String>;
}

/// What a streamed fragment is part of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveKind {
    Text,
    Thinking,
}

/// A fragment of a run's output that is not yet a durable event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveDelta {
    pub run_id: String,
    pub kind: LiveKind,
    pub text: String,
}

const LIVE_BACKLOG: usize = 1024;

/// Streaming deltas on their way to the chat cards. Lossy by design: a card that misses a delta
/// shows the durable text at the next event.
#[derive(Clone)]
pub struct LiveBus {
    sender: broadcast::Sender<LiveDelta>,
}

impl Default for LiveBus {
    fn default() -> Self {
        LiveBus {
            sender: broadcast::channel(LIVE_BACKLOG).0,
        }
    }
}

impl LiveBus {
    /// Publishes a delta; nobody listening is fine.
    pub fn publish(&self, delta: LiveDelta) {
        let _ = self.sender.send(delta);
    }

    pub fn subscribe(&self) -> broadcast::Receiver<LiveDelta> {
        self.sender.subscribe()
    }
}
