//! Control-plane domain: the rules that decide who may append events to a run and when, the
//! ports the adapters implement, and the services the transports call.
//!
//! This crate depends on neither a web framework nor a database; `Cargo.toml` is the enforcement.

pub mod access;
mod auth;
mod chat_context;
mod console;
mod cron;
mod dispatch;
pub use dispatch::build_dispatch;
pub mod events;
pub mod extensions;
mod housekeeping;
mod im;
mod im_send;
mod limits;
mod link;
mod media;
mod memory;
mod memory_refs;
mod memory_search;
pub use memory_refs::{REFERENCE_BYTES, memory_paths, resolve_memories};
pub use memory_search::MemoryQuery;
mod memory_tools;
mod orchestration;
mod platform;
mod ports;
mod prompt;
mod questions;
mod registry;
mod rules;
mod schedule_rules;
mod scheduler;
mod server_tools;
mod ticket_rules;
mod webhook;
pub mod windows;
mod worker_api;

pub use auth::{
    Authenticator, Credentials, Identity, WEBHOOK_TOKEN_PREFIX, generate_token,
    generate_webhook_token, hash_token,
};
pub use chat_context::{
    ContextKind, HistoryMessage, MAIN_STREAM_MESSAGES, MAIN_STREAM_WINDOW_MS, MESSAGE_CHARS,
    MainStreamContext, MainStreamMessage, PENDING_CONTEXT_MESSAGES, StoredHistory,
    after_last_reset, bot_author_name, compose_prompt, history_message, history_note,
    main_stream_note, render_context, select_main_stream_context, shorten,
};
pub use console::{ConsoleApi, IssuedEnrollment, Me, PostedTurn, SpaceView};
pub use housekeeping::Housekeeping;
pub use im::{
    ChatType, Decision, Dispatch, GROUP_MAIN_SUB_ID, ImService, InboundMessage, Placement, Routing,
    ThreadRef, decide,
};
pub use im_send::ImSend;
pub use limits::SlidingLimit;
pub use link::{LiveBus, LiveDelta, WorkerLink};
pub use media::{MediaRequest, MediaService};
pub use memory::{MemoryService, MemoryWindow, MemoryWriteInput, ReadWindow};
pub use orchestration::{Orchestration, orchestration_tools};
pub use platform::{
    ChatPlatform, MEDIA_MAX_BYTES, Media, Platforms, PostTarget, PostedCard, Upload,
};
pub use ports::{
    AbortOutcome, BotPost, CardRecord, Channel, ChannelCredentials, ChannelInput, ChannelKind,
    ChannelPatch, ChannelStore, ChatMessage, ChatTurn, ClaimedRun, DirectMessage, Effect,
    EnrollmentStore, ExpiredOutcome, ExpiredRun, Fallout, Fire, Fired, FrozenIdentity,
    HistoryEntry, ImPerson, ImStore, InboxEntry, Initiator, Interrupted, IssueEnrollment, LiveRun,
    MaintenanceAction, MaintenanceChange, MemberStore, MembershipAction, MemoryStore, MemoryWrite,
    NewCompaction, NewSchedule, NewSpace, NewTicket, OpenWindow, OutboundStore, PauseScope,
    PromptOrigin, PromptSource, QuestionEffects, QuestionStore, Readiness, Receipt, Reconciled,
    RegistryStore, Resolution, RetrievalChange, RetrievalSettings, RunContext, ScheduleStore,
    SessionFilter, SessionItem, SessionPage, SessionRef, SessionStore, SettingsStore,
    ShareCardUpdate, ShareConfirmation, SpaceOverview, SpaceStore, SpaceUpdate, SpaceUsage, Store,
    StoredCompaction, TicketAttempt, TicketBrief, TicketStore, TranscriptPage, Turn, TurnBrief,
    TurnCursor, WebhookKey, WebhookStore, WindowStop, WorkerGrant, WorkerHealth, WorkerInfo,
    WorkerStore, WorkerViewer, window_key,
};
pub use prompt::{Window, render_base};
pub use questions::{
    AnswerInput, AnswerOutcome, AskUserQuestion, MAX_OTHER_CHARS, QuestionService, Rejection,
    Selection,
};
pub use registry::{
    Capabilities, ModelChoice, ModelInput, ModelOption, ProviderInput, ProviderKeyInput,
    ProviderView, merge_capabilities, suggest_capabilities, validate_model_ids, validate_provider,
};
pub use rules::{
    AppendPlan, check_owner, normalize_channel, normalize_channel_patch, normalize_name,
    normalize_new_space, normalize_space_update, normalize_tags, plan_append,
    validate_message_text,
};
pub use schedule_rules::{
    due_fire, next_fire_at, normalize_action, normalize_timing, schedule_fire_text,
};
pub use scheduler::{ScheduleService, TickReport};
pub use server_tools::{ServerTool, ServerTools};
pub use ticket_rules::{
    Retry, derived_title, is_read_only_ticket_tool, is_reported, normalize_new_ticket,
    receipt_text, retry_decision, validate_idempotency_key, webhook_fingerprint,
};
pub use webhook::{WebhookAuth, WebhookService, WebhookTicket};
pub use worker_api::WorkerApi;
