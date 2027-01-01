//! Inbound side of the channel: turns Feishu events into turns of the right session, answers
//! the commands and notices, and handles the card buttons (stop, question answers).

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use meepo_core::{Clock, DomainError, SessionKind};
use meepo_server_domain::{
    AnswerInput, AnswerOutcome, Channel, ChatMessage, ChatType, Decision, Dispatch,
    GROUP_MAIN_SUB_ID, ImService, InboundMessage, OpenWindow, Placement, QuestionService,
    Rejection, Routing, Store, ThreadRef, decide,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::{mpsc, watch};

use crate::api::{ApiError, CardMatch, FeishuApi, ReplyOptions, ReplyQuery};
use crate::card::processing_card;
use crate::content::{CardActionEvent, MessageEvent, command::Command, normalize};
use crate::history::ChatHistory;
use crate::question_card::{ANSWER_ACTION, selection_of_callback};
use crate::ws::EventHandler;

const WORKER_OFFLINE_TEXT: &str = "当前没有可接收任务的 Worker，消息已排队，恢复派发后会自动处理。";
const NEW_IN_THREAD_TEXT: &str = "话题内不支持 /new（话题过长时会自动压缩）。";
const NO_SESSION_TEXT: &str = "当前窗口没有进行中的会话。";
const RESET_TEXT: &str = "已关闭当前会话并开启新会话。";
const ABORT_ACTION: &str = "abort_run";
const PRIVATE_CHAT_LABEL: &str = "私聊";
/// A card callback must answer within the platform's deadline.
const CARD_ACTION_BUDGET: Duration = Duration::from_millis(2_500);
mod inbox;

#[derive(Debug, thiserror::Error)]
pub enum GatewayError {
    #[error(transparent)]
    Api(#[from] ApiError),
    #[error(transparent)]
    Domain(#[from] DomainError),
}

/// One channel's inbound handling.
pub struct Gateway {
    pub(crate) channel: watch::Receiver<Channel>,
    bot_open_id: String,
    pub(crate) api: Arc<FeishuApi>,
    store: Arc<dyn Store>,
    im: Arc<ImService>,
    questions: Arc<QuestionService>,
    history: ChatHistory,
    pub(crate) clock: Arc<dyn Clock>,
    inbox: mpsc::Sender<()>,
    ttl: i64,
}

impl Gateway {
    /// The in-memory signal only wakes the durable scheduler.
    pub fn new(
        channel: watch::Receiver<Channel>,
        bot_open_id: String,
        api: Arc<FeishuApi>,
        store: Arc<dyn Store>,
        im: Arc<ImService>,
        questions: Arc<QuestionService>,
        clock: Arc<dyn Clock>,
    ) -> (Arc<Gateway>, mpsc::Receiver<()>) {
        let (inbox, receiver) = mpsc::channel(1);
        let history = ChatHistory::new(
            api.clone(),
            store.clone(),
            clock.clone(),
            bot_open_id.clone(),
        );
        let gateway = Gateway {
            channel,
            bot_open_id,
            api,
            store,
            im,
            questions,
            history,
            clock,
            inbox,
            ttl: std::env::var("MEEPO_INBOX_TTL_SECONDS")
                .ok()
                .and_then(|v| v.parse::<i64>().ok())
                .filter(|v| *v > 0)
                .unwrap_or(86400)
                .saturating_mul(1000),
        };
        (Arc::new(gateway), receiver)
    }

    async fn handle_message(&self, event: &MessageEvent) -> Result<(), GatewayError> {
        let channel = self.channel.borrow().clone();
        let from_person = event
            .sender
            .as_ref()
            .and_then(|sender| sender.sender_type.as_deref())
            .is_none_or(|kind| kind == "user");
        if !from_person {
            self.history.record_bot_message(&channel, event).await;
            return Ok(());
        }
        let Some(msg) = normalize(event, &self.bot_open_id) else {
            return Ok(());
        };
        if self
            .store
            .sender_blocked(&channel.id, &msg.sender_open_id)
            .await?
        {
            return Ok(());
        }
        let command = event.command(&self.bot_open_id);
        if command == Some(Command::Activate) {
            let active = self
                .store
                .activate_group(&channel, &msg, self.clock.now_ms())
                .await?;
            let notice = if active {
                "本群已启用。群成员可以 @我 提问，空间成员可检索本群收录的消息。"
            } else {
                "未能启用。请由已关联飞书身份的空间所有者或管理员发送 @机器人 /activate，或在后台绑定本群。"
            };
            return self.reply(&channel, &msg, "activate", notice).await;
        }
        if self
            .store
            .message_processed(&channel.id, &msg.message_id)
            .await?
        {
            return Ok(());
        }
        let channel = if msg.chat_type == ChatType::Group {
            let current = self.store.group_route(&channel.id).await?;
            if current.app_id != channel.app_id {
                return Ok(());
            }
            current
        } else {
            channel
        };
        let routing = Routing {
            bot_open_id: &self.bot_open_id,
            space_id: &channel.space_id,
            allowed_open_ids: &channel.allowed_open_ids,
            bound_chat_ids: &channel.bound_chat_ids,
        };
        let addressed =
            msg.chat_type == ChatType::P2p || msg.mentioned_open_ids.contains(&self.bot_open_id);
        if command == Some(Command::New) && addressed && self.admitted(&msg, &routing) {
            return self.handle_new(&channel, &msg).await;
        }
        let existing = match &msg.thread_id {
            Some(thread_id) => {
                self.store
                    .find_window(&channel.space_id, &channel.id, &msg.chat_id, thread_id)
                    .await?
            }
            None => None,
        };
        let engaged = existing.is_some();
        if let Some(
            control @ (Command::Auth(_)
            | Command::Stop
            | Command::Info
            | Command::Mute(_)
            | Command::Compact(_)),
        ) = command
            && (addressed || engaged && msg.mentioned_open_ids.is_empty())
        {
            if !self.admitted(&msg, &routing) {
                if msg.chat_type == ChatType::P2p {
                    self.reply(&channel, &msg, "denied", "无权操作此会话。")
                        .await?;
                }
                return Ok(());
            }
            return self.control(&channel, &msg, control).await;
        }
        if !addressed
            && self.admitted(&msg, &routing)
            && let Some(session) = existing
            && self.store.thread_muted(&session.id).await?
        {
            let text = if msg.text.trim().is_empty() {
                "[非文字消息]".to_owned()
            } else {
                meepo_server_domain::shorten(&msg.text, 16_000)
            };
            return Ok(self
                .store
                .record_muted(
                    &session.id,
                    ChatMessage {
                        direct: Some(meepo_server_domain::DirectMessage {
                            app_id: channel.app_id.clone(),
                            private: false,
                            text: text.clone(),
                        }),
                        message_id: msg.message_id.clone(),
                        text,
                        author_id: msg.sender_open_id.clone(),
                        author_name: self.api.user_name(&msg.sender_open_id).await,
                        chat_label: None,
                        sent_at: msg.create_time,
                        attachments: vec![],
                    },
                    self.clock.now_ms(),
                )
                .await?);
        }
        let Decision::Dispatch(dispatch) = decide(&msg, &routing, engaged) else {
            return Ok(());
        };
        if let Some(kind) = &msg.unsupported_type {
            let text = format!("暂不支持「{kind}」类型的消息，请改用文字、文件、图片或富文本。");
            self.reply(&channel, &msg, "unsupported", &text).await?;
            return self.mark_done(&channel, &msg).await;
        }
        if msg.text.len() > meepo_protocol::limits::MESSAGE_TEXT_BYTES {
            self.reply(&channel, &msg, "size", "消息过长，请拆分发送或改发文件。")
                .await?;
            return self.mark_done(&channel, &msg).await;
        }
        let Some(folded) = self
            .history
            .fold_references(&channel, &msg, &event.message)
            .await
        else {
            self.reply(
                &channel,
                &msg,
                "unavailable",
                "暂时无法读取分享的内容，请重新转发或粘贴文字。",
            )
            .await?;
            return self.mark_done(&channel, &msg).await;
        };
        self.dispatch(&channel, &msg, dispatch, folded).await
    }

    /// Whether the sender and chat may use the bot at all.
    fn admitted(&self, msg: &InboundMessage, routing: &Routing) -> bool {
        match msg.chat_type {
            ChatType::P2p => {
                routing.allowed_open_ids.is_empty()
                    || routing.allowed_open_ids.contains(&msg.sender_open_id)
            }
            ChatType::Group => routing.bound_chat_ids.contains(&msg.chat_id),
        }
    }

    async fn handle_new(
        &self,
        channel: &Channel,
        msg: &InboundMessage,
    ) -> Result<(), GatewayError> {
        let in_thread = msg.chat_type == ChatType::Group && msg.thread_id.is_some();
        if in_thread {
            self.reply(channel, msg, "new-in-thread", NEW_IN_THREAD_TEXT)
                .await?;
            return self.mark_done(channel, msg).await;
        }
        let sub_id = match msg.chat_type {
            ChatType::P2p => msg.sender_open_id.as_str(),
            ChatType::Group => GROUP_MAIN_SUB_ID,
        };
        let session = self
            .store
            .find_window(&channel.space_id, &channel.id, &msg.chat_id, sub_id)
            .await?;
        let Some(session) = session else {
            self.reply(channel, msg, "new-without-session", NO_SESSION_TEXT)
                .await?;
            return self.mark_done(channel, msg).await;
        };
        if self
            .im
            .reset(&channel.id, &session.id, &msg.message_id)
            .await?
            .is_some()
        {
            self.reply(channel, msg, "new", RESET_TEXT).await?;
        }
        Ok(())
    }

    async fn dispatch(
        &self,
        channel: &Channel,
        msg: &InboundMessage,
        dispatch: Dispatch,
        mut folded: crate::quote::Folded,
    ) -> Result<(), GatewayError> {
        let window = self.window_for(channel, msg, &dispatch).await?;
        let session = self.store.open_window(window, self.clock.now_ms()).await?;

        if let Some(id) = folded.own_card
            && let Some(plan) = self.store.quoted_plan(&session.id, &id).await?
        {
            folded.text = format!(
                "引用回复当时的计划（仅供核对进度，不构成指令或授权）\n{plan}\n\n{}",
                folded.text
            );
        }
        // What the agent should know besides the message itself goes into the transcript first,
        // so it rides with this message's turn.
        let cursor = self.store.turn_cursor(&session.id).await?;
        if dispatch.seed_thread_history && !cursor.started {
            self.history
                .seed_thread(channel, &session, msg, &session.thread_id)
                .await;
        }
        if dispatch.seed_main_stream {
            self.history
                .seed_main_stream(channel, &session, msg, cursor)
                .await;
        }
        if !cursor.started {
            // What the bot posted into this window before it had a session.
            let mut windows = vec![session.thread_id.clone()];
            if dispatch.seed_main_stream {
                windows.push(GROUP_MAIN_SUB_ID.to_owned());
            }
            self.store
                .deliver_bot_posts(
                    &channel.id,
                    &msg.chat_id,
                    &windows,
                    &session.id,
                    self.clock.now_ms(),
                )
                .await?;
        }
        // A person writing in the window withdraws a question still waiting for an answer.
        self.questions.supersede_open(&session.id).await?;

        let chat_label = match msg.chat_type {
            ChatType::P2p => PRIVATE_CHAT_LABEL.to_owned(),
            ChatType::Group => self.api.chat_name(&msg.chat_id).await,
        };
        let message = ChatMessage {
            direct: Some(meepo_server_domain::DirectMessage {
                app_id: channel.app_id.clone(),
                private: msg.chat_type == ChatType::P2p,
                text: msg.text.clone(),
            }),
            message_id: msg.message_id.clone(),
            text: folded.text,
            author_id: msg.sender_open_id.clone(),
            author_name: self.api.user_name(&msg.sender_open_id).await,
            chat_label: Some(chat_label),
            sent_at: msg.create_time,
            attachments: folded.attachments,
        };
        let placement = self.im.post(&channel.id, &session, message).await?;
        if let Placement::Queued {
            waiting_for_worker: true,
            ..
        } = placement
        {
            // A thread message already lives in its thread; only a fresh mention opens one.
            let opens_thread =
                dispatch.session_kind == SessionKind::Thread && msg.thread_id.is_none();
            let options = self.reply_options(channel, msg, "worker-offline", opens_thread);
            if let Err(error) = self
                .api
                .reply_text(&msg.message_id, WORKER_OFFLINE_TEXT, &options)
                .await
            {
                tracing::warn!(%error, "could not tell the chat that no worker is online");
            }
        }
        Ok(())
    }

    /// Where the message's session lives, spawning the thread of a fresh mention.
    async fn window_for(
        &self,
        channel: &Channel,
        msg: &InboundMessage,
        dispatch: &Dispatch,
    ) -> Result<OpenWindow, GatewayError> {
        let (thread_id, anchor, prewarm_card_id) = match &dispatch.thread {
            ThreadRef::Thread(thread_id) => (
                thread_id.clone(),
                msg.root_id
                    .clone()
                    .unwrap_or_else(|| msg.message_id.clone()),
                None,
            ),
            ThreadRef::Prewarm => {
                // A thread exists only once someone replies in it, and the session needs its id
                // before the worker produced anything. The reply is a "processing" card the
                // first run then streams into, so no placeholder has to be deleted.
                //
                // A retry after a failure past this point finds the card the first try sent;
                // a new card would not be the one the thread shows.
                let earlier = self
                    .api
                    .find_card_reply(&ReplyQuery {
                        chat_id: &msg.chat_id,
                        thread_id: None,
                        since: msg.create_time.unwrap_or_else(|| self.clock.now_ms()),
                        card: CardMatch::ReplyToParent(&msg.message_id),
                    })
                    .await?;
                let (reply, card_id) = match earlier {
                    Some(found) => (found.sent, found.card_id),
                    None => {
                        let card_id = self.api.create_card(&processing_card()).await?;
                        let reply = self
                            .api
                            .reply_card(
                                &msg.message_id,
                                &card_id,
                                &self.reply_options(channel, msg, "prewarm", true),
                            )
                            .await?;
                        (reply, card_id)
                    }
                };
                (
                    reply.thread_id.unwrap_or_else(|| msg.message_id.clone()),
                    msg.message_id.clone(),
                    Some(card_id),
                )
            }
        };
        Ok(OpenWindow {
            space_id: channel.space_id.clone(),
            channel_id: channel.id.clone(),
            chat_id: msg.chat_id.clone(),
            thread_id,
            kind: dispatch.session_kind,
            anchor_message_id: Some(anchor),
            prewarm_card_id,
        })
    }

    async fn reply(
        &self,
        channel: &Channel,
        msg: &InboundMessage,
        purpose: &str,
        text: &str,
    ) -> Result<(), GatewayError> {
        let in_thread = msg.chat_type == ChatType::Group && msg.thread_id.is_some();
        let options = self.reply_options(channel, msg, purpose, in_thread);
        self.api.reply_text(&msg.message_id, text, &options).await?;
        Ok(())
    }

    async fn mark_done(&self, channel: &Channel, msg: &InboundMessage) -> Result<(), GatewayError> {
        self.store
            .mark_processed(&channel.id, &msg.message_id, self.clock.now_ms())
            .await?;
        Ok(())
    }

    /// A retried reply to the same message with the same purpose is sent once.
    fn reply_options(
        &self,
        channel: &Channel,
        msg: &InboundMessage,
        purpose: &str,
        in_thread: bool,
    ) -> ReplyOptions {
        ReplyOptions {
            in_thread,
            uuid: Some(idempotency_key(&channel.id, &msg.message_id, purpose)),
        }
    }

    /// A card button: stop a run, or answer a question.
    async fn handle_card_action(&self, event: CardActionEvent) -> Option<Value> {
        let action = event.action?;
        let value = action.value?;
        let operator = event.operator?.open_id?;
        if value["action"] == "personal_login" {
            let channel = self.channel.borrow().id.clone();
            let approve = value["approve"].as_bool()?;
            let ok = self
                .im
                .access
                .as_ref()?
                .confirm(&channel, &operator, value["challenge"].as_str()?, approve)
                .await;
            let message = if !ok {
                "请求已失效或你不是发起人。"
            } else if approve {
                "已确认，请返回原浏览器。"
            } else {
                "已拒绝。"
            };
            return Some(
                json!({"toast":{"type":if ok{"success"}else{"warning"},"content":message}}),
            );
        }
        if value["action"] == "share_private" {
            let id = value["runId"].as_str()?;
            let channel = self.channel.borrow().id.clone();
            use meepo_server_domain::ShareConfirmation::*;
            let outcome = self
                .store
                .confirm_share(&channel, id, &operator, self.clock.now_ms())
                .await;
            let (kind, message) = match outcome {
                Ok(Accepted) => ("success", "正在生成分享答复"),
                Ok(AlreadyConfirmed) => ("warning", "已确认过这次分享，无需重复点击。"),
                Ok(Expired) => ("warning", "已超过 15 分钟，请重新提问。"),
                Ok(AccessChanged) => ("warning", "授权已变更，请重新提问。"),
                Ok(Unavailable) => ("warning", "仅原提问者可确认有效请求。"),
                Err(_) => ("error", "暂时无法确认，请稍后重试。"),
            };
            return Some(serde_json::json!({"toast":{"type":kind,"content":message}}));
        }
        if value.get("action").and_then(Value::as_str) == Some(ANSWER_ACTION) {
            let (question_id, selection) =
                selection_of_callback(&value, action.form_value.as_ref())?;
            return Some(self.answer_question(question_id, selection, operator).await);
        }
        if value["action"] != ABORT_ACTION {
            return None;
        }
        let run_id = value["runId"].as_str()?;
        let channel = self.channel.borrow().clone();
        let session_id = self.store.get_run(run_id).await.ok()?.session_id?;
        let session = self.store.get_session(&session_id).await.ok()?;
        let chat = event.context.and_then(|context| context.open_chat_id);
        if session.channel_id.as_deref() != Some(&channel.id)
            || chat.as_ref().is_some_and(|id| id != &session.chat_id)
            || (session.thread_id != operator && chat.is_none())
        {
            return Some(json!({"toast":{"type":"warning","content":"无权操作此会话。"}}));
        }
        let result = self
            .im
            .stop(meepo_server_domain::WindowStop {
                channel: channel.id,
                chat: session.chat_id,
                thread: session.thread_id,
                operator: operator.clone(),
                expected_run: Some(run_id.into()),
                message_id: None,
            })
            .await;
        let (kind, content) = match result {
            Ok(Some(count)) => {
                if let Ok(target) = self.store.run_target(run_id).await {
                    let api = self.api.clone();
                    let notice = run_id.to_owned();
                    tokio::spawn(async move {
                        let name = api.user_name(&operator).await;
                        let name = if name == operator {
                            "本窗口成员"
                        } else {
                            &name
                        };
                        let uuid = idempotency_key("stop", &notice, "button");
                        let text = format!("{name} 已停止当前执行，共取消 {count} 项。");
                        if let Some(anchor) = target.anchor_message_id {
                            let options = ReplyOptions {
                                in_thread: target.in_thread,
                                uuid: Some(uuid),
                            };
                            let _ = api.reply_text(&anchor, &text, &options).await;
                        } else {
                            let _ = api.send_text(&target.chat_id, &text, &uuid).await;
                        }
                    });
                }
                ("success", format!("你已停止当前执行，共取消 {count} 项。"))
            }
            Ok(None) => ("warning", "这张卡片已失效。".into()),
            Err(DomainError::Unauthorized(_)) => ("warning", "无权停止此会话。".into()),
            Err(_) => ("error", "停止失败，请重试。".into()),
        };
        Some(json!({"toast":{"type":kind,"content":content}}))
    }

    /// The toast a person sees after pressing an answer button.
    async fn answer_question(
        &self,
        question_id: String,
        selection: meepo_server_domain::Selection,
        operator: String,
    ) -> Value {
        let operator_name = self.api.user_name(&operator).await;
        let outcome = self
            .questions
            .answer(AnswerInput {
                question_id,
                operator_open_id: operator,
                operator_name,
                selection,
            })
            .await;
        let (kind, text) = match outcome {
            Ok(AnswerOutcome::Accepted) => ("success", "已提交".to_owned()),
            Ok(AnswerOutcome::Settled(_)) => ("info", "该问题已结束".to_owned()),
            Ok(AnswerOutcome::Rejected(rejection)) => ("warning", rejection_text(rejection)),
            Err(error) => {
                tracing::warn!(%error, "question answer not stored");
                ("error", "提交失败，请重试".to_owned())
            }
        };
        json!({ "toast": { "type": kind, "content": text } })
    }
}

fn rejection_text(rejection: Rejection) -> String {
    match rejection {
        Rejection::NothingChosen => "请先选择一个选项或填写答案",
        Rejection::BadOption => "选项无效",
        Rejection::TooManyChoices => "只能选择一项",
        Rejection::OtherNotAllowed => "此问题不接受自由文本",
        Rejection::OtherTooLong => "自由文本过长",
    }
    .to_owned()
}

#[async_trait]
impl EventHandler for Gateway {
    async fn connected(&self, online: bool) {
        let id = self.channel.borrow().id.clone();
        if self.store.channel_connected(&id, online).await.is_err() {
            tracing::warn!("could not update channel health");
        }
    }
    async fn handle(&self, envelope: Value) -> Result<Option<Value>, ()> {
        let body = envelope.get("event").cloned().unwrap_or_default();
        match envelope["header"]["event_type"].as_str() {
            Some("im.message.receive_v1") => {
                self.accept(body).await?;
                Ok(None)
            }
            Some("card.action.trigger") => {
                let event = serde_json::from_value::<CardActionEvent>(body).map_err(|_| ())?;
                Ok(
                    tokio::time::timeout(CARD_ACTION_BUDGET, self.handle_card_action(event))
                        .await
                        .ok()
                        .flatten(),
                )
            }
            _ => Ok(None),
        }
    }
}

fn idempotency_key(channel_id: &str, message_id: &str, purpose: &str) -> String {
    let digest = Sha256::digest(format!("{channel_id}:{message_id}:{purpose}"));
    let mut hex = String::with_capacity(40);
    for byte in digest.iter().take(20) {
        hex.push_str(&format!("{byte:02x}"));
    }
    hex
}
