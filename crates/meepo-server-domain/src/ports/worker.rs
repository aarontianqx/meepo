//! What the worker channel reads and writes: authentication, reconcile, heartbeat, events, tools,
//! prompts and dispatch.

use std::collections::BTreeMap;

use async_trait::async_trait;
use meepo_core::{DomainError, Run, SessionEvent, SessionKind, Space};
use meepo_protocol::dispatch::{Attachment, DispatchSource, ModelConfig, RejectReason};
use meepo_protocol::events::SequencedEvent;
use meepo_protocol::handshake::ReconcileRun;
use serde_json::Value;

/// What a session froze at its first prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrozenIdentity {
    pub base: String,
    pub timezone: String,
}

/// A page of a session's transcript for a worker rebuilding its context.
#[derive(Debug, Clone, PartialEq)]
pub struct TranscriptPage {
    pub summary: Option<StoredCompaction>,
    pub events: Vec<SessionEvent>,
}

/// A kept summary of a transcript prefix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredCompaction {
    pub covers_through_seq: u64,
    pub summary: String,
}

/// A summary a worker made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewCompaction {
    pub covers_through_seq: u64,
    pub summary: String,
    pub degraded: bool,
}

/// Whose prompt is being rendered.
#[derive(Debug, Clone, PartialEq)]
pub enum PromptOrigin {
    Session {
        created_at: i64,
        /// Present once an earlier prompt of the session froze it.
        identity: Option<FrozenIdentity>,
    },
    /// A ticket attempt: nothing is frozen, every attempt renders afresh.
    Ticket,
}

/// What `prompt.prepare` renders from.
#[derive(Debug, Clone, PartialEq)]
pub struct PromptSource {
    pub window: Option<meepo_protocol::prompt::ChatWindow>,
    pub conditional: bool,
    pub skill: Option<String>,
    pub space: Space,
    /// The administrators' instructions for every space, when set.
    pub links: Vec<String>,
    pub global_instructions: Option<String>,
    pub origin: PromptOrigin,
}

/// Who a run acts for, as server-hosted tools see it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunContext {
    pub run_id: String,
    pub space_id: String,
    /// Set on a turn.
    pub session_id: Option<String>,
    /// Set on a ticket attempt.
    pub ticket_id: Option<String>,
    /// The user whose message started the run; absent on machine turns and tickets.
    pub author_id: Option<String>,
    /// The model's id of the tool call being served: the retry key of a write.
    pub call_key: String,
}

impl RunContext {
    /// The name memory entries are attributed to: the session, or `ticket:<id>`.
    pub fn actor_ref(&self) -> String {
        match (&self.session_id, &self.ticket_id) {
            (Some(session), _) => session.clone(),
            (None, Some(ticket)) => format!("ticket:{ticket}"),
            (None, None) => self.run_id.clone(),
        }
    }
}

/// What a ticket attempt is asked to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TicketBrief {
    pub ticket_id: String,
    pub objective: String,
    pub context_summary: Option<String>,
}

#[derive(Default)]
pub struct WorkerHealth {
    pub active_processes: u32,
    pub cleanup_warnings: u32,
    pub failures: std::collections::BTreeMap<String, String>,
}

/// A worker's self-description from `worker.hello`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerInfo {
    pub worker_id: String,
    pub hostname: String,
    pub os: String,
    pub arch: String,
    pub tags: Vec<String>,
    pub max_slots: u32,
    pub version: String,
}

/// What an enrollment token authorizes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerGrant {
    pub space_ids: Vec<String>,
}

/// The server's verdict on a worker's reconcile report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reconciled {
    pub leases_ms: BTreeMap<String, u64>,
    pub retired_sessions: Vec<String>,
    pub remaining_ms: BTreeMap<String, u64>,
    pub valid: Vec<String>,
    pub invalid: Vec<String>,
    pub acked_through: BTreeMap<String, u64>,
}

/// A queued run just handed to a worker, with everything its dispatch needs.
#[derive(Debug, Clone, PartialEq)]
pub struct ClaimedRun {
    /// Ordered allowed scopes. Omission of scope selects the first entry.
    pub retrieval: Vec<&'static str>,
    pub private_share: Option<meepo_protocol::dispatch::PrivateShare>,
    pub timeout_seconds: Option<u32>,
    pub run: Run,
    pub model: ModelConfig,
    /// Set when the run is a ticket attempt.
    pub ticket: Option<TicketBrief>,
    /// Set when the run is the turn of a session.
    pub turn: Option<TurnBrief>,
}

/// What a turn's dispatch carries beyond the run itself.
#[derive(Debug, Clone, PartialEq)]
pub struct TurnBrief {
    pub session_kind: SessionKind,
    pub source: DispatchSource,
    pub attachments: Vec<Attachment>,
    /// Where each message of the turn came from: its platform message id, else the id of the run
    /// that carried it. The turn's own message comes first, then the merged ones in order.
    pub merged_source_ids: Vec<String>,
    /// The session's last started run executed on another worker, so the target's local
    /// conversation is stale.
    pub workspace_epoch: u64,
}

/// What happened to a run whose lease ran out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExpiredOutcome {
    /// It never started: back in the queue for another dispatch.
    Requeued,
    /// It had started: failed as `lease_lost`.
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpiredRun {
    pub run_id: String,
    pub worker_id: String,
    pub outcome: ExpiredOutcome,
}

/// What the worker channel reads and writes.
#[async_trait]
pub trait WorkerStore: Send + Sync {
    async fn finalize_dispatch(
        &self,
        dispatch: meepo_protocol::dispatch::RunDispatchParams,
        now: i64,
    ) -> Result<Option<meepo_protocol::dispatch::RunDispatchParams>, DomainError>;
    async fn input_pending(
        &self,
        worker: &str,
        request: meepo_protocol::notice::InputPendingParams,
        now: i64,
    ) -> Result<bool, DomainError>;
    async fn take_input(
        &self,
        worker: &str,
        request: meepo_protocol::notice::TakeInputParams,
        now: i64,
    ) -> Result<Vec<String>, DomainError>;

    async fn history_target(
        &self,
        worker: &str,
        params: meepo_protocol::tool::HistoryResolveParams,
        now: i64,
    ) -> Result<Option<meepo_protocol::tool::HistoryTarget>, DomainError>;

    async fn session_lookup(
        &self,
        worker: &str,
        params: meepo_protocol::tool::ToolCallParams,
        clock: std::sync::Arc<dyn meepo_core::Clock>,
    ) -> Result<Value, DomainError>;
    /// Verifies the enrollment, binds it to `info.worker_id` on first use and records the worker.
    async fn authenticate_worker(
        &self,
        token_hash: &str,
        info: &WorkerInfo,
        now: i64,
    ) -> Result<WorkerGrant, DomainError>;

    /// Whether the token is still valid and bound to `worker_id`; checked on every request.
    async fn token_is_valid(
        &self,
        token_hash: &str,
        worker_id: &str,
        now: i64,
    ) -> Result<bool, DomainError>;

    async fn sync_processes(
        &self,
        worker: &str,
        report: meepo_protocol::process::Report,
        now: i64,
    ) -> Result<meepo_protocol::process::Verdict, DomainError>;

    async fn reconcile(
        &self,
        worker_id: &str,
        active: &[ReconcileRun],
        recently_finished: &[String],
        local_sessions: &[String],
        now: i64,
    ) -> Result<Reconciled, DomainError>;

    /// Records liveness and renews the leases of `run_ids` that `worker_id` holds.
    async fn heartbeat(
        &self,
        worker_id: &str,
        active_slots: u32,
        health: WorkerHealth,
        run_ids: &[String],
        lease_ms: i64,
        now: i64,
    ) -> Result<BTreeMap<String, u64>, DomainError>;

    /// Applies an `events.append` batch; returns the highest durable sequence.
    async fn append_events(
        &self,
        worker_id: &str,
        run_id: &str,
        epoch: u32,
        events: Vec<SequencedEvent>,
        now: i64,
    ) -> Result<meepo_protocol::events::AppendResult, DomainError>;

    /// Fails with `Fenced` unless `worker_id` holds a running `run_id` at `epoch`.
    async fn run_gate(
        &self,
        worker_id: &str,
        run_id: &str,
        epoch: u32,
        now: i64,
    ) -> Result<(), DomainError>;

    /// List only the resources the same run can download.
    async fn list_attachments(
        &self,
        run_id: &str,
        message_id: Option<String>,
        offset: u32,
    ) -> Result<meepo_protocol::dispatch::AttachmentPage, DomainError>;

    /// Resolve only resources explicitly received by this session.
    async fn run_attachment(
        &self,
        run_id: &str,
        reference: &str,
    ) -> Result<Option<(String, Attachment)>, DomainError>;

    /// The space and session or ticket behind a run, and its author.
    async fn run_context(&self, run_id: &str) -> Result<RunContext, DomainError>;

    /// The space and, for a session, its frozen identity behind a run.
    async fn prompt_source(&self, run_id: &str) -> Result<PromptSource, DomainError>;

    /// Freezes `identity` as the run's session identity unless one is already frozen; returns
    /// the identity that stands, so concurrent first prompts agree.
    async fn freeze_identity(
        &self,
        run_id: &str,
        identity: FrozenIdentity,
    ) -> Result<FrozenIdentity, DomainError>;

    /// The transcript entries a turn's worker rebuilds its context from, oldest first: those of
    /// the run's session that precede the run's own input and were not handed to it inside its
    /// prompt. Entries recorded after the run's input (turns queued behind it) are not part of
    /// its past.
    ///
    /// Starting at the beginning (`after_seq` 0), the page also carries the latest usable
    /// summary of the transcript below the run's input, and its entries follow the summary's.
    async fn session_snapshot(
        &self,
        run_id: &str,
        after_seq: u64,
        limit: u32,
    ) -> Result<TranscriptPage, DomainError>;

    /// Keeps a summary of the run's session transcript through `covers_through_seq`. Refused
    /// unless it lies within the transcript, below the run's input and below the imported
    /// history the run's prompt carries. A degraded one never replaces what is there.
    async fn save_compaction(
        &self,
        run_id: &str,
        compaction: NewCompaction,
        now: i64,
    ) -> Result<(), DomainError>;

    async fn tool_receipt(&self, run_id: &str, key: &str) -> Result<Option<Value>, DomainError>;

    /// Stores the result under the key unless one exists; returns the stored (first) result.
    async fn save_tool_receipt(
        &self,
        run_id: &str,
        key: &str,
        result: &Value,
    ) -> Result<Value, DomainError>;

    /// Hands the oldest eligible queued runs, and the pending tickets the worker may take, to
    /// `worker_id` up to its free slots.
    async fn claim_runs(
        &self,
        worker_id: &str,
        lease_ms: i64,
        now: i64,
    ) -> Result<Vec<ClaimedRun>, DomainError>;

    /// The worker refused a dispatch. `Draining` requeues; the others fail the run.
    async fn release_rejected(
        &self,
        worker_id: &str,
        run_id: &str,
        epoch: u32,
        reason: RejectReason,
        now: i64,
    ) -> Result<(), DomainError>;

    /// Requeues or fails every held run whose lease ended at or before `now`, and settles the
    /// tickets of the attempts it fails.
    async fn expire_leases(&self, now: i64) -> Result<Vec<ExpiredRun>, DomainError>;
}
