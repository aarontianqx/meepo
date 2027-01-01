//! The storage ports, owned by the domain and implemented by the store adapter. Every method is
//! one atomic transaction.

/// Server-selected origin. It never comes from model arguments or HTTP input.
#[derive(Clone)]
pub enum Initiator {
    System,
    Console(String, Option<String>),
    Run(String),
    Webhook(String),
}
mod channel;
mod enrollment;
mod im;
mod members;
mod memory;
mod outbound;
mod question;
mod registry;
mod schedule;
mod session;
mod settings;
mod space;
mod ticket;
mod webhook;
mod worker;

pub use channel::{
    Channel, ChannelCredentials, ChannelInput, ChannelKind, ChannelPatch, ChannelStore,
};
pub use enrollment::{
    EnrollmentStore, IssueEnrollment, MaintenanceAction, MaintenanceChange, PauseScope,
    WorkerViewer,
};
pub use im::{
    CardRecord, ChatMessage, DirectMessage, HistoryEntry, ImStore, InboxEntry, LiveRun, OpenWindow,
    Receipt, ShareCardUpdate, ShareConfirmation, TurnCursor, WindowStop, window_key,
};
pub use members::{ImPerson, MemberStore, MembershipAction, RetrievalChange, RetrievalSettings};
pub use memory::{MemoryStore, MemoryWrite};
pub use outbound::{BotPost, OutboundStore};
pub use question::{Effect, QuestionEffects, QuestionStore, Resolution};
pub use registry::RegistryStore;
pub use schedule::{Fire, Fired, NewSchedule, ScheduleStore};
pub use session::{
    AbortOutcome, ChatTurn, SessionFilter, SessionItem, SessionPage, SessionStore, SpaceOverview,
    Turn,
};
pub use settings::SettingsStore;
pub use space::{Fallout, Interrupted, NewSpace, SessionRef, SpaceStore, SpaceUpdate, SpaceUsage};
pub use ticket::{NewTicket, TicketAttempt, TicketStore, WebhookKey};
pub use webhook::WebhookStore;
pub use worker::{
    ClaimedRun, ExpiredOutcome, ExpiredRun, FrozenIdentity, NewCompaction, PromptOrigin,
    PromptSource, Reconciled, RunContext, StoredCompaction, TicketBrief, TranscriptPage, TurnBrief,
    WorkerGrant, WorkerHealth, WorkerInfo, WorkerStore,
};

/// Everything the console API reads and writes. One store implements all of it.
pub trait Store:
    SpaceStore
    + MemberStore
    + SessionStore
    + EnrollmentStore
    + ChannelStore
    + SettingsStore
    + RegistryStore
    + MemoryStore
    + TicketStore
    + ScheduleStore
    + WebhookStore
    + ImStore
    + OutboundStore
    + QuestionStore
{
}

impl<T> Store for T where
    T: SpaceStore
        + MemberStore
        + SessionStore
        + EnrollmentStore
        + ChannelStore
        + SettingsStore
        + RegistryStore
        + MemoryStore
        + TicketStore
        + ScheduleStore
        + WebhookStore
        + ImStore
        + OutboundStore
        + QuestionStore
{
}

/// A writable control plane can accept work even while a Channel reconnects.
#[async_trait::async_trait]
pub trait Readiness: Send + Sync {
    async fn ready(&self) -> bool;
}
