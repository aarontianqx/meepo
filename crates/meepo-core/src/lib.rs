//! Domain entities, identifiers, the clock and domain errors. No I/O, no async runtime.

mod clock;
mod entity;
mod error;
mod id;
mod member;
mod memory;
mod plan;
pub use plan::{StepStatus, TaskPlan};
mod question;
mod run_view;
mod schedule;
mod session;
mod speaker;
mod ticket;
mod time;
mod transcript;
mod worker;

pub use clock::{Clock, SystemClock};
pub use entity::{Run, RunStatus, Space, SpaceModel, StoredEvent};
pub use error::{DomainError, Refusal};
pub use id::new_id;
pub use member::{SpaceMember, SpaceRole};
pub use memory::{MemoryActor, MemoryEntry, MemoryMetadata, MemorySearchHit, MemorySnippet};
pub use question::{Question, QuestionAnswer, QuestionOption, QuestionStatus};
pub use run_view::{RunUsage, RunView, RunWork, TurnRef};
pub use schedule::{
    BusyPolicy, MAX_SCHEDULES_PER_SESSION, Notification, Schedule, ScheduleAction, ScheduleChange,
    ScheduleItem, SchedulePolicy, ScheduleStatus, ScheduleTiming,
};
pub use session::{Session, SessionEvent, SessionKind, SessionStatus};
pub use speaker::{QuotedMessage, format_quoted_message};
pub use ticket::{MAX_TICKET_ATTEMPTS, TICKET_UNCLAIMED_MS, Ticket, TicketResult, TicketStatus};
pub use time::{format_time, parse_instant, validate_timezone};
pub use transcript::{
    MessageClock, platform_message_id, render_chat_turn, render_history_entry, render_queued_chat,
    render_user_turn,
};
pub use worker::{
    EnrollmentRecord, Maintenance, WorkerNode, WorkerPhase, WorkerProcess, WorkerStatus, WorkerTask,
};
