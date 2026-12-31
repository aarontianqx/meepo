//! `im_send`: the agent posts a message on its own initiative. The server performs the post,
//! so channel credentials never reach a worker, and keeps the transcript of the window the
//! message lands in complete: people will reply to it, and the agent answering must have seen it.

use std::sync::Arc;

use async_trait::async_trait;
use meepo_core::{Clock, DomainError, Session, SessionKind};
use meepo_protocol::tool::{ServerToolSpec, ToolAvailability, ToolEffect};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::chat_context::bot_author_name;
use crate::im::GROUP_MAIN_SUB_ID;
use crate::limits::SlidingLimit;
use crate::platform::{Platforms, PostTarget};
use crate::ports::{BotPost, Channel, RunContext, Store};
use crate::server_tools::ServerTool;

/// What one session or ticket may post per hour, so a looping agent cannot flood a chat.
const POSTS_PER_HOUR: usize = 20;
const HOUR_MS: i64 = 60 * 60 * 1000;
/// The longest message the tool posts, in characters.
const MAX_TEXT_CHARS: usize = 30_000;

/// The `im_send` tool over the platforms that are online.
pub struct ImSend {
    store: Arc<dyn Store>,
    platforms: Arc<Platforms>,
    clock: Arc<dyn Clock>,
    limit: SlidingLimit,
}

impl ImSend {
    pub fn new(store: Arc<dyn Store>, platforms: Arc<Platforms>, clock: Arc<dyn Clock>) -> ImSend {
        ImSend {
            store,
            platforms,
            clock,
            limit: SlidingLimit::new(POSTS_PER_HOUR, HOUR_MS),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SendArgs {
    text: String,
    target_chat_id: Option<String>,
}

/// Where a post goes and whose window that is.
struct Resolved {
    channel: Channel,
    chat_id: String,
    /// The session id that addresses the window: a thread id, `_group` or a user's open id.
    sub_id: String,
    post: PostTarget,
    /// The session or ticket making the call; the key of its rate limit.
    caller: String,
    /// The calling session, which already knows what it sent.
    caller_session: Option<String>,
}

#[async_trait]
impl ServerTool for ImSend {
    fn spec(&self) -> ServerToolSpec {
        ServerToolSpec {
            binding: None,
            upload: true,
            name: "im_send".to_owned(),
            description: "Send either a text notification or one file (1 byte to 10 MiB). \
                Use filePath to deliver an attachment and set asImage=true for a native picture. \
                Your final text answer already reaches the current conversation automatically. \
                Omit targetChatId to stay in this conversation, including its thread, even for mentions. Only on explicit request address another \
                bound group or IM Window (win_ ID) by targetChatId. At most 20 posts per hour."
                .to_owned(),
            parameters: json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "filePath":{"type":"string","description":"Relative path of one regular file in this task directory. Omit text."},
                    "asImage":{"type":"boolean","description":"Only with filePath. Defaults to false."},
                    "text": {"type": "string", "description": "Message text. For Feishu mentions, use verified IDs in <at user_id=\"...\">name</at>."},
                    "targetChatId": {"type": "string", "description": "IM Window ID or bound group ID; omit for the current conversation"},
                },
            }),
            effect: ToolEffect::Write,
            availability: ToolAvailability::SessionAndTicket,
        }
    }

    async fn call(&self, ctx: &RunContext, args: Value) -> Result<Value, DomainError> {
        let args: SendArgs = serde_json::from_value(args)
            .map_err(|e| DomainError::Validation(format!("invalid arguments: {e}")))?;
        let text = args.text.trim();
        if text.is_empty() {
            return Err(DomainError::Validation(
                "Message text cannot be empty".to_owned(),
            ));
        }
        if text.chars().count() > MAX_TEXT_CHARS {
            return Err(DomainError::Validation(format!(
                "Message text is limited to {MAX_TEXT_CHARS} characters"
            )));
        }
        self.post(ctx, args.target_chat_id.as_deref(), text, None)
            .await
    }
    async fn send_upload(
        &self,
        ctx: &RunContext,
        target: Option<&str>,
        upload: crate::Upload,
    ) -> Result<Value, DomainError> {
        let name = &upload.file_name;
        if name.trim().is_empty()
            || name.len() > 255
            || matches!(name.as_str(), "." | "..")
            || name.contains(['/', '\\'])
            || name.contains(char::is_control)
            || upload.bytes.is_empty()
            || upload.bytes.len() > crate::MEDIA_MAX_BYTES
        {
            return Err(DomainError::Validation(
                "Invalid attachment name or size".into(),
            ));
        }
        let label = format!("[{}: {name}]", upload.kind.as_str());
        self.post(ctx, target, &label, Some(upload)).await
    }
}
impl ImSend {
    async fn post(
        &self,
        ctx: &RunContext,
        target_chat: Option<&str>,
        text: &str,
        upload: Option<crate::Upload>,
    ) -> Result<Value, DomainError> {
        if ctx.call_key.is_empty() {
            return Err(DomainError::Validation(
                "idempotencyKey is required".to_owned(),
            ));
        }
        // The model's call id is only unique within a run.
        let key = format!("{}:{}", ctx.run_id, ctx.call_key);
        if let Some(prior) = self.store.bot_post(&key).await? {
            return Ok(json!({"messageId": prior.external_message_id, "chatId": prior.chat_id}));
        }

        let target = self.resolve(ctx, target_chat).await?;
        if !self.limit.try_hit(&target.caller, self.clock.now_ms()) {
            return Err(DomainError::Validation(format!(
                "im_send limit reached: at most {POSTS_PER_HOUR} posts per hour"
            )));
        }
        // Post first and record after: a refused post leaves no phantom message in any
        // transcript. The platform drops a repeat of the same uuid, so a crash in between does
        // not post twice.
        let platform = self.platforms.get(&target.channel.id)?;
        let uuid = platform_uuid(&key);
        let message_id = match upload {
            Some(upload) => platform.send_media(&target.post, upload, &uuid).await?,
            None => platform.send_text(&target.post, text, &uuid).await?,
        };

        let window = self
            .store
            .find_window(
                &target.channel.space_id,
                &target.channel.id,
                &target.chat_id,
                &target.sub_id,
            )
            .await?;
        let deliver_to = window
            .as_ref()
            .map(|session| session.id.as_str())
            .filter(|id| Some(*id) != target.caller_session.as_deref());
        self.store
            .record_bot_post(
                BotPost {
                    idempotency_key: key,
                    channel_id: target.channel.id.clone(),
                    chat_id: target.chat_id.clone(),
                    sub_id: target.sub_id,
                    external_message_id: message_id.clone(),
                    author: bot_author_name(&target.channel.name),
                    text: text.to_owned(),
                    created_at: self.clock.now_ms(),
                },
                deliver_to,
            )
            .await?;
        Ok(json!({"messageId": message_id, "chatId": target.chat_id}))
    }

    async fn resolve(
        &self,
        ctx: &RunContext,
        target_chat: Option<&str>,
    ) -> Result<Resolved, DomainError> {
        if let Some(session_id) = &ctx.session_id {
            if let Some(id) = target_chat.filter(|v| v.starts_with("win_")) {
                let destination = self.store.im_destination(ctx, id).await?;
                let mut resolved = own_window(
                    self.channel_of(&destination).await?,
                    &destination,
                    Some(session_id.clone()),
                )?;
                resolved.caller = session_id.clone();
                return Ok(resolved);
            }
            let session = self.store.get_session(session_id).await?;
            let channel = self.channel_of(&session).await?;
            if let Some(chat) = target_chat.filter(|chat| *chat != session.chat_id) {
                if !channel.bound_chat_ids.iter().any(|bound| bound == chat) {
                    return Err(DomainError::Validation(format!(
                        "Target chat is not permitted: {chat}"
                    )));
                }
                return Ok(Resolved {
                    chat_id: chat.to_owned(),
                    sub_id: GROUP_MAIN_SUB_ID.to_owned(),
                    post: PostTarget {
                        chat_id: chat.to_owned(),
                        anchor_message_id: None,
                        in_thread: false,
                    },
                    channel,
                    caller: session.id.clone(),
                    caller_session: Some(session.id),
                });
            }
            return own_window(channel, &session, Some(session.id.clone()));
        }
        if let Some(ticket_id) = &ctx.ticket_id {
            // A ticket reports back to the window it came from, nowhere else.
            let ticket = self.store.get_ticket(ticket_id).await?;
            let origin_id = ticket.origin_session_id.ok_or_else(|| {
                DomainError::Validation("Ticket has no origin window to post to".to_owned())
            })?;
            if target_chat.is_some() {
                return Err(DomainError::Validation(
                    "Ticket runs can only post to their origin window".to_owned(),
                ));
            }
            let origin = self.store.get_session(&origin_id).await?;
            let channel = self.channel_of(&origin).await?;
            let mut resolved = own_window(channel, &origin, None)?;
            resolved.caller = ticket.id;
            return Ok(resolved);
        }
        Err(DomainError::Validation(
            "Either a session or a ticket is required".to_owned(),
        ))
    }

    async fn channel_of(&self, session: &Session) -> Result<Channel, DomainError> {
        let channel_id = session.channel_id.as_deref().ok_or_else(|| {
            DomainError::Validation("The session does not belong to an IM channel".to_owned())
        })?;
        self.store
            .list_channels()
            .await?
            .into_iter()
            .find(|channel| channel.id == channel_id && channel.space_id == session.space_id)
            .ok_or_else(|| DomainError::NotFound(format!("channel {channel_id}")))
    }
}

/// The session's own window: under its anchor for a thread, into the chat otherwise.
fn own_window(
    channel: Channel,
    session: &Session,
    caller_session: Option<String>,
) -> Result<Resolved, DomainError> {
    let thread = session.kind == SessionKind::Thread;
    if thread && session.anchor_message_id.is_none() {
        return Err(DomainError::Validation(
            "The thread session has no message to reply under".to_owned(),
        ));
    }
    Ok(Resolved {
        chat_id: session.chat_id.clone(),
        sub_id: session.thread_id.clone(),
        post: PostTarget {
            chat_id: session.chat_id.clone(),
            anchor_message_id: session.anchor_message_id.clone().filter(|_| thread),
            in_thread: thread,
        },
        channel,
        caller: session.id.clone(),
        caller_session,
    })
}

/// The platform's dedup id of a post: the retry key, hashed to the length the platform takes.
fn platform_uuid(key: &str) -> String {
    let digest = Sha256::digest(key.as_bytes());
    let mut hex = String::with_capacity(36);
    for byte in digest.iter().take(18) {
        hex.push_str(&format!("{byte:02x}"));
    }
    hex
}
