//! IM windows: sessions addressed by chat, processed-message bookkeeping and the cards that
//! show runs. The platform adapters build on this; nothing here knows Feishu.

use async_trait::async_trait;
use meepo_core::{DomainError, Run, Session, SessionEvent, SessionKind, StoredEvent};
use meepo_protocol::dispatch::Attachment;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::space::Fallout;

#[derive(Debug, Clone, PartialEq)]
pub struct InboxEntry {
    pub id: String,
    pub window: String,
    pub urgent: bool,
    pub body: Value,
    pub received_at: i64,
    pub sent_at: i64,
    pub expires_at: i64,
    pub attempts: u32,
}

#[derive(Clone)]
pub enum Receipt {
    Handled,
    Retry(&'static str, i64),
    Failed(&'static str),
}

#[derive(Clone)]
pub struct WindowStop {
    pub channel: String,
    pub chat: String,
    pub thread: String,
    pub operator: String,
    pub expected_run: Option<String>,
    pub message_id: Option<String>,
}

pub fn window_key(chat: &str, thread: &str) -> String {
    serde_json::json!([chat, thread]).to_string()
}

/// The window a session is addressed by: `{channel}:{chat}:{thread}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenWindow {
    pub space_id: String,
    pub channel_id: String,
    pub chat_id: String,
    pub thread_id: String,
    pub kind: SessionKind,
    pub anchor_message_id: Option<String>,
    pub prewarm_card_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectMessage {
    pub app_id: String,
    pub private: bool,
    pub text: String,
}
/// One chat message that becomes a turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatMessage {
    /// Verified inbound text before quoted history or attachment notes were folded in.
    pub direct: Option<DirectMessage>,
    /// The platform's id: the dedup key and the turn's external id.
    pub message_id: String,
    pub text: String,
    pub author_id: String,
    pub author_name: String,
    /// The chat's display name, or `私聊` for a private chat; absent when the message did not
    /// come from a chat window (a question's answer).
    pub chat_label: Option<String>,
    /// The platform's creation time of the message.
    pub sent_at: Option<i64>,
    pub attachments: Vec<Attachment>,
}

/// A run the card streamer should follow, with the session it belongs to.
#[derive(Debug, Clone, PartialEq)]
pub struct LiveRun {
    pub final_only: bool,
    pub mail: bool,
    pub manual_compact: bool,
    pub card_model: Option<String>,
    pub user_initiated: bool,
    pub offer_share: bool,
    pub run: Run,
    pub session: Session,
}

/// Where a session stands, for importing what happened in the chat since its last turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TurnCursor {
    /// The session ran a turn.
    pub started: bool,
    /// The platform time of the message behind the latest turn; absent when that turn did not
    /// come from a chat message.
    pub last_sent_at: Option<i64>,
}

/// What the streamer remembers about the card of one run, opaque to the domain.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CardRecord {
    pub run_id: String,
    pub channel_id: String,
    /// Streaming is complete. A confirmation control can still be retired in place.
    pub settled: bool,
    pub state: Value,
}

/// A transcript entry added without a turn: imported history, another bot's message, an
/// outbound post. `external_id` makes a repeated import a no-op. The model reads it in the
/// prompt of the session's next turn.
#[derive(Debug, Clone, PartialEq)]
pub struct HistoryEntry {
    pub external_id: String,
    pub kind: String,
    pub payload: Value,
}

/// A delivered offer whose button no longer authorizes an action.
#[derive(Debug, Clone, PartialEq)]
pub struct ShareCardUpdate {
    pub card: CardRecord,
    pub confirmed: bool,
}

/// Only the original sender receives details about a confirmation's state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShareConfirmation {
    Accepted,
    Unavailable,
    Expired,
    AlreadyConfirmed,
    AccessChanged,
}

#[async_trait]
pub trait ImStore: Send + Sync {
    async fn sender_blocked(&self, channel: &str, sender: &str) -> Result<bool, DomainError>;
    /// Read group admission from the registry even before the connection's next rescan.
    async fn group_route(&self, channel: &str) -> Result<crate::Channel, DomainError>;

    /// Consume a directed group command and authorize its sender in the same transaction
    /// that adds this group. On retry only report whether it is still active for the manager.
    async fn activate_group(
        &self,
        route: &crate::Channel,
        message: &crate::InboundMessage,
        now: i64,
    ) -> Result<bool, DomainError>;

    async fn thread_muted(&self, session: &str) -> Result<bool, DomainError>;
    async fn set_muted(
        &self,
        session: &str,
        message: &str,
        muted: bool,
        now: i64,
    ) -> Result<bool, DomainError>;
    async fn record_muted(
        &self,
        session: &str,
        message: ChatMessage,
        now: i64,
    ) -> Result<(), DomainError>;
    async fn queue_compaction(
        &self,
        session: &str,
        message: &str,
        focus: &str,
        now: i64,
    ) -> Result<(), DomainError>;
    async fn confirm_share(
        &self,
        channel: &str,
        run: &str,
        sender: &str,
        now: i64,
    ) -> Result<ShareConfirmation, DomainError>;
    /// Whether the channel already turned `message_id` into work or answered it.
    async fn message_processed(
        &self,
        channel_id: &str,
        message_id: &str,
    ) -> Result<bool, DomainError>;

    /// Records a message as handled without a turn (a command, a notice).
    async fn mark_processed(
        &self,
        channel_id: &str,
        message_id: &str,
        now: i64,
    ) -> Result<(), DomainError>;

    async fn inbox_put(&self, channel: &str, event: InboxEntry) -> Result<(), DomainError>;
    async fn inbox_pending(&self, channel: &str, now: i64) -> Result<Vec<InboxEntry>, DomainError>;
    async fn inbox_done(&self, channel: &str, id: &str, result: Receipt)
    -> Result<(), DomainError>;
    async fn stop_window(
        &self,
        request: WindowStop,
        now: i64,
    ) -> Result<Option<(usize, Fallout)>, DomainError>;

    /// The open session of the window, if any.
    async fn find_window(
        &self,
        space_id: &str,
        channel_id: &str,
        chat_id: &str,
        thread_id: &str,
    ) -> Result<Option<Session>, DomainError>;

    /// The open session of the window; opened on first touch. A session without an anchor gets
    /// the given one.
    async fn open_window(&self, window: OpenWindow, now: i64) -> Result<Session, DomainError>;

    /// Hands the card that spawned a thread to the first run that streams into it, once.
    async fn claim_prewarm_card(&self, session_id: &str) -> Result<Option<String>, DomainError>;

    /// Records the message as processed, appends it to the transcript and queues its run, in
    /// one transaction. `None` when the message was handled before.
    async fn post_chat_turn(
        &self,
        channel_id: &str,
        session_id: &str,
        message: ChatMessage,
        now: i64,
    ) -> Result<Option<Run>, DomainError>;

    /// `/new`: closes the window's session and opens a fresh one anchored at the message. `None`
    /// when the message already did this.
    async fn reset_window(
        &self,
        channel_id: &str,
        session_id: &str,
        message_id: &str,
        now: i64,
    ) -> Result<Option<(Session, Fallout)>, DomainError>;

    /// The workers that could run the session's next turn.
    async fn eligible_workers(
        &self,
        session_id: &str,
        now: i64,
    ) -> Result<Vec<String>, DomainError>;

    /// Records a machine turn (a question's timeout) in the transcript and queues its run, once
    /// per `key`. `None` when the key was handled before.
    async fn post_system_turn(
        &self,
        channel_id: &str,
        session_id: &str,
        key: &str,
        text: &str,
        now: i64,
    ) -> Result<Option<Run>, DomainError>;

    /// Where the session stands with its turns.
    async fn turn_cursor(&self, session_id: &str) -> Result<TurnCursor, DomainError>;

    /// Adds history entries to the transcript; those whose external id is already there are
    /// skipped. Returns the entries actually added.
    async fn append_history(
        &self,
        session_id: &str,
        entries: Vec<HistoryEntry>,
        now: i64,
    ) -> Result<Vec<SessionEvent>, DomainError>;

    /// Forgets processed-message records older than `before`.
    async fn forget_processed_before(&self, before: i64) -> Result<u64, DomainError>;

    /// The runs of the channel's sessions a card may still have to show: unfinished ones and
    /// finished ones whose delivery has yet to settle.
    async fn live_runs(&self, channel_id: &str) -> Result<Vec<LiveRun>, DomainError>;

    /// A local or final-answer-only turn cannot post intermediate questions.
    async fn allows_question(&self, run: &str) -> Result<bool, DomainError>;

    /// Resolve the original turn's destination even after newer inputs arrive.
    async fn run_target(&self, run: &str) -> Result<crate::PostTarget, DomainError>;

    /// A run's events with `seq > after_seq`, oldest first.
    async fn run_events_after(
        &self,
        run_id: &str,
        after_seq: u64,
    ) -> Result<Vec<StoredEvent>, DomainError>;

    /// A bounded batch of settled cards, independent of streaming and answer dispatch.
    async fn share_card_updates(
        &self,
        channel_id: &str,
        now: i64,
    ) -> Result<Vec<ShareCardUpdate>, DomainError>;

    async fn quoted_plan(&self, session: &str, card: &str) -> Result<Option<String>, DomainError>;
    async fn load_card(&self, run_id: &str) -> Result<Option<CardRecord>, DomainError>;
    async fn save_card(&self, record: CardRecord, now: i64) -> Result<(), DomainError>;
}
