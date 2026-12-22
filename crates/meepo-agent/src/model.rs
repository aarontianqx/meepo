//! The contract between the loop and a model provider.

use std::ops::AddAssign;

use std::time::Duration;

use serde_json::Value;
use tokio::sync::mpsc;

use crate::message::Message;

/// A tool as the model sees it.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    /// JSON Schema of the arguments.
    pub parameters: Value,
}

/// How hard a reasoning model is asked to think; each adapter maps it onto its provider's knob.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effort {
    Low,
    High,
    Max,
}

/// What one model request asks for.
#[derive(Clone, Debug, PartialEq)]
pub struct ModelRequest {
    pub system: String,
    pub messages: Vec<Message>,
    pub tools: Vec<ToolSpec>,
    pub effort: Option<Effort>,
    /// Upper bound on generated tokens, reasoning included; none leaves the size to the provider
    /// (a summary must not run out of tokens inside its own thinking).
    pub max_output: Option<u32>,
}

/// Token accounting of one response, normalized across providers.
///
/// The counters are disjoint where providers disagree: `input` excludes cached tokens, and
/// `output` includes `reasoning`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    pub input: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub output: u64,
    pub reasoning: u64,
}

impl AddAssign for Usage {
    fn add_assign(&mut self, other: Usage) {
        self.input += other.input;
        self.cache_read += other.cache_read;
        self.cache_write += other.cache_write;
        self.output += other.output;
        self.reasoning += other.reasoning;
    }
}

/// Why the model stopped generating.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    /// The response is complete, with or without tool calls.
    End,
    /// The response was cut at `max_output`; its last part may be incomplete.
    MaxTokens,
}

/// Why a model request failed.
#[derive(Clone, Debug, PartialEq)]
pub enum ModelError {
    /// Rate limit, overload or a transient network fault; `after` is the provider's hint.
    Retryable {
        reason: String,
        after: Option<Duration>,
    },
    /// The stream ended without a terminal event; retrying is safe.
    Truncated,
    ContextOverflow,
    /// The request cannot succeed as sent.
    Fatal(String),
}

/// One event of a streaming response.
#[derive(Clone, Debug, PartialEq)]
pub enum ModelEvent {
    /// A non-text chunk (such as streamed tool arguments) made progress.
    Progress,
    TextDelta(String),
    ReasoningDelta(String),
    /// The complete assistant message, assembled by the provider adapter.
    Done {
        message: Message,
        usage: Usage,
        stop: Stop,
    },
    Failed(ModelError),
}

/// A streaming model. Dropping the receiver cancels the request.
pub trait ModelClient: Send + Sync {
    /// Local permission to start the next external action, shared with the tool loop.
    fn gate(&self) -> Option<&dyn ExecutionGate> {
        None
    }

    /// Non-secret identity for validating usage estimates across turns.
    fn identity(&self) -> String {
        std::any::type_name::<Self>().into()
    }

    /// A shared limit for model streams, never held between requests.
    fn permits(&self) -> Option<(crate::Pool, String)> {
        None
    }

    fn stream(&self, request: ModelRequest) -> mpsc::Receiver<ModelEvent>;
}

/// Implemented by hosts that can temporarily suspend a running agent.
#[async_trait::async_trait]
pub trait ExecutionGate: Send + Sync {
    /// False if the host can no longer admit actions for this run.
    async fn wait(&self) -> bool;
}

pub(crate) async fn admitted(
    gate: Option<&dyn ExecutionGate>,
    cancel: &tokio_util::sync::CancellationToken,
) -> bool {
    let Some(gate) = gate else {
        return !cancel.is_cancelled();
    };
    tokio::select! {
        biased;
        () = cancel.cancelled() => false,
        allowed = gate.wait() => allowed && !cancel.is_cancelled(),
    }
}
