//! What a session's agent learns about its chat beyond the messages addressed to it: the
//! earlier messages of a thread it joins, the main-stream messages around its trigger, and what
//! other bots say. Everything lands in the transcript as history-only entries that ride with the
//! session's next turn; none of it starts a turn. All of it is best effort: a failed read leaves
//! the agent with less context, never with a failed turn.

use std::sync::Arc;

use meepo_core::{Clock, Session};
use meepo_server_domain::{
    Channel, ContextKind, GROUP_MAIN_SUB_ID, HistoryEntry, HistoryMessage, InboundMessage,
    MAIN_STREAM_WINDOW_MS, MESSAGE_CHARS, MainStreamMessage, SlidingLimit, Store, TurnCursor,
    after_last_reset, bot_author_name, history_message, history_note, main_stream_note,
    select_main_stream_context, shorten,
};

use crate::api::{Container, FeishuApi, ListQuery};
use crate::content::{MessageEvent, history_text, is_new_command, mention_refs};
use crate::listing::{ListedMessage, ListedSender};

/// Thread messages read for a thread session's first turn.
const THREAD_MESSAGES: usize = 50;
/// The longest imported thread message.
const THREAD_MESSAGE_CHARS: usize = 4_000;
/// Messages listed from the main stream; the selection then keeps the newest that fit.
const MAIN_STREAM_LISTED: usize = 50;
/// Other bots' messages recorded per session and hour.
const BOT_MESSAGES_PER_HOUR: usize = 30;
const HOUR_MS: i64 = 3_600_000;

/// Reads chat history for one channel.
pub struct ChatHistory {
    pub(crate) api: Arc<FeishuApi>,
    store: Arc<dyn Store>,
    clock: Arc<dyn Clock>,
    bot_open_id: String,
    bot_messages: SlidingLimit,
}

/// Whose words an imported message is.
pub(crate) struct Author {
    pub name: String,
    pub open_id: Option<String>,
    /// This channel's own bot: its messages are the agent's own earlier answers.
    pub own: bool,
}

impl ChatHistory {
    pub fn new(
        api: Arc<FeishuApi>,
        store: Arc<dyn Store>,
        clock: Arc<dyn Clock>,
        bot_open_id: String,
    ) -> ChatHistory {
        ChatHistory {
            api,
            store,
            clock,
            bot_open_id,
            bot_messages: SlidingLimit::new(BOT_MESSAGES_PER_HOUR, HOUR_MS),
        }
    }

    /// A thread session's first turn: the thread's earlier messages, the agent's own as
    /// assistant messages.
    pub async fn seed_thread(
        &self,
        channel: &Channel,
        session: &Session,
        trigger: &InboundMessage,
        thread_id: &str,
    ) {
        let query = ListQuery {
            container: Container::Thread(thread_id),
            start_ms: None,
            end_ms: None,
            newest_first: true,
            limit: THREAD_MESSAGES,
        };
        let listing = match self.api.list_messages(&query).await {
            Ok(listing) => listing,
            Err(error) => {
                tracing::warn!(%error, thread_id, "thread history not read");
                return;
            }
        };
        let mut entries = Vec::new();
        for message in &listing.messages {
            let earlier = trigger
                .create_time
                .is_none_or(|time| message.created_at <= time);
            if message.deleted || message.message_id == trigger.message_id || !earlier {
                continue;
            }
            let Some(author) = self.author(channel, &message.sender).await else {
                continue;
            };
            let (content, _) = message.read();
            if content.trim().is_empty() {
                continue;
            }
            let content = shorten(content.trim(), THREAD_MESSAGE_CHARS);
            entries.push(history_message(&HistoryMessage {
                message_id: &message.message_id,
                role: if author.own { "assistant" } else { "user" },
                author: &author.name,
                author_open_id: author.open_id.as_deref(),
                content: &content,
                sent_at: message.created_at,
            }));
        }
        self.append(session, entries).await;
    }

    /// The main-stream messages around the trigger. A new session reads the window before it; a
    /// running group session reads what came after its latest turn, and nothing when it has no
    /// cursor to start from.
    pub async fn seed_main_stream(
        &self,
        channel: &Channel,
        session: &Session,
        trigger: &InboundMessage,
        cursor: TurnCursor,
    ) {
        let trigger_time = trigger.create_time.unwrap_or_else(|| self.clock.now_ms());
        let (kind, start) = match (cursor.started, cursor.last_sent_at) {
            (false, _) => (
                ContextKind::NewSession,
                trigger_time - MAIN_STREAM_WINDOW_MS,
            ),
            (true, Some(last)) => (ContextKind::SinceLastTurn, last + 1),
            (true, None) => return,
        };
        let query = ListQuery {
            container: Container::Chat(&trigger.chat_id),
            start_ms: Some(start),
            end_ms: Some(trigger_time),
            newest_first: true,
            limit: MAIN_STREAM_LISTED,
        };
        let listing = match self.api.list_messages(&query).await {
            Ok(listing) => listing,
            Err(error) => {
                tracing::warn!(%error, chat_id = %trigger.chat_id, "main-stream context not read");
                return;
            }
        };
        let mut messages = Vec::new();
        for message in &listing.messages {
            if message.deleted
                || message.is_thread_reply()
                || message.message_id == trigger.message_id
                || message.created_at >= trigger_time
            {
                continue;
            }
            let Some(author) = self.author(channel, &message.sender).await else {
                continue;
            };
            if author.own {
                continue;
            }
            let (content, _) = message.read();
            if content.trim().is_empty() {
                continue;
            }
            messages.push(MainStreamMessage {
                message_id: message.message_id.clone(),
                author_name: author.name,
                author_open_id: author.open_id.unwrap_or_default(),
                content: content.trim().to_owned(),
                timestamp: message.created_at,
                has_thread: message.thread_id.is_some(),
                mentioned_open_ids: message
                    .mentions
                    .iter()
                    .filter_map(|mention| mention.open_id.clone())
                    .collect(),
            });
        }
        // `@bot /new` starts the conversation over: what came before it is not context.
        let (messages, reset_found) = after_last_reset(messages, |message| {
            is_new_command(&message.content)
                && message.mentioned_open_ids.contains(&self.bot_open_id)
        });
        let context = select_main_stream_context(messages, listing.more && !reset_found, start);
        if context.messages.is_empty() {
            return;
        }
        let mut entries = vec![history_note(
            &format!("main-stream-note:{}", trigger.message_id),
            &main_stream_note(kind, context.omitted),
        )];
        for message in &context.messages {
            entries.push(history_message(&HistoryMessage {
                message_id: &message.message_id,
                role: "user",
                author: &message.author_name,
                author_open_id: Some(message.author_open_id.as_str()).filter(|id| !id.is_empty()),
                content: &message.content,
                sent_at: message.timestamp,
            }));
        }
        self.append(session, entries).await;
    }

    /// Another bot spoke in a bound group: the session of that window, if there is one, reads
    /// it with its next turn.
    pub async fn record_bot_message(&self, channel: &Channel, event: &MessageEvent) {
        let message = &event.message;
        let sender_open_id = event
            .sender
            .as_ref()
            .and_then(|sender| sender.sender_id.as_ref())
            .and_then(|id| id.open_id.clone());
        if message.chat_type != "group"
            || !channel.bound_chat_ids.contains(&message.chat_id)
            || sender_open_id.is_none()
            || sender_open_id.as_deref() == Some(self.bot_open_id.as_str())
        {
            return;
        }
        let sub_id = message
            .thread_id
            .clone()
            .filter(|id| !id.is_empty())
            .unwrap_or_else(|| GROUP_MAIN_SUB_ID.to_owned());
        let session = match self
            .store
            .find_window(&channel.space_id, &channel.id, &message.chat_id, &sub_id)
            .await
        {
            Ok(Some(session)) => session,
            Ok(None) => return,
            Err(error) => {
                tracing::warn!(%error, "bot message not recorded");
                return;
            }
        };
        let now = self.clock.now_ms();
        if !self.bot_messages.try_hit(&session.id, now) {
            return;
        }
        let (content, _) = history_text(
            &message.message_id,
            &message.message_type,
            &message.content,
            &mention_refs(&message.mentions),
        );
        let author = bot_author_name(
            &self
                .api
                .user_name(sender_open_id.as_deref().unwrap_or_default())
                .await,
        );
        let sent_at = message
            .create_time
            .as_deref()
            .and_then(|time| time.parse().ok())
            .unwrap_or(now);
        let content = shorten(content.trim(), MESSAGE_CHARS);
        self.append(
            &session,
            vec![history_message(&HistoryMessage {
                message_id: &message.message_id,
                role: "user",
                author: &author,
                author_open_id: sender_open_id.as_deref(),
                content: &content,
                sent_at,
            })],
        )
        .await;
    }

    pub(crate) async fn author(&self, channel: &Channel, sender: &ListedSender) -> Option<Author> {
        match sender {
            ListedSender::User { open_id } => Some(Author {
                name: self.api.user_name(open_id).await,
                open_id: Some(open_id.clone()),
                own: false,
            }),
            ListedSender::App { app_id } if *app_id == channel.app_id => Some(Author {
                name: bot_author_name(&channel.name),
                open_id: None,
                own: true,
            }),
            ListedSender::App { app_id } => Some(Author {
                name: bot_author_name(app_id),
                open_id: None,
                own: false,
            }),
            ListedSender::Other => None,
        }
    }

    async fn append(&self, session: &Session, entries: Vec<HistoryEntry>) {
        if entries.is_empty() {
            return;
        }
        if let Err(error) = self
            .store
            .append_history(&session.id, entries, self.clock.now_ms())
            .await
        {
            tracing::warn!(%error, session = %session.id, "history not recorded");
        }
    }
}

/// Whether the listed message is one of the agent's own earlier answers.
pub fn is_own(channel: &Channel, message: &ListedMessage) -> bool {
    matches!(&message.sender, ListedSender::App { app_id } if *app_id == channel.app_id)
}
