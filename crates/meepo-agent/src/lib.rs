//! The agent loop and the contracts it runs on.
//!
//! The loop is wire-agnostic: it talks to a [`ModelClient`] and a set of [`Tool`]s, records every
//! message in a [`Journal`] before announcing it as an [`AgentEvent`], and never learns about
//! WebSockets or the control plane. The worker maps its events onto protocol events.

mod agent;
mod context;
pub use context::{Boundary, ContextProvider, ContextUpdate};
mod fair;
pub use fair::{Permit, Pool};
mod discovery;
pub use discovery::Discovery;
mod journal;
mod message;
mod model;
mod plan;
mod tool;
pub use plan::UpdatePlan;

pub use agent::{
    Agent, AgentEvent, AgentSettings, EventSink, Outcome, SummaryError, conversation_text,
    summarize_chunk,
};
pub use journal::{Journal, JournalError};
pub use message::{Image, Message, Opaque, Part};
pub use model::{
    Effort, ExecutionGate, ModelClient, ModelError, ModelEvent, ModelRequest, Stop, ToolSpec, Usage,
};
pub use tool::{Tool, ToolImage, ToolOutput};
