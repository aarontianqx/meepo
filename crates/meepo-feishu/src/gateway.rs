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
use crate::content::{CardActionEvent, MessageEvent, is_new_command, normalize};
use crate::history::ChatHistory;
use crate::question_card::{ANSWER_ACTION, selection_of_callback};
use crate::ws::EventHandler;

const WORKER_OFFLINE_TEXT: &str = "当前没有在线的 worker，消息已排队，worker 恢复后会自动处理。";
const NEW_IN_THREAD_TEXT: &str = "话题内不支持 /new（话题过长时会自动压缩）。";
const NO_SESSION_TEXT: &str = "当前窗口没有进行中的会话。";
const RESET_TEXT: &str = "已关闭当前会话并开启新会话。";
const ABORT_ACTION: &str = "abort_run";
const PRIVATE_CHAT_LABEL: &str = "私聊";
/// A card callback must answer within the platform's deadline.
const CARD_ACTION_BUDGET: Duration = Duration::from_millis(2_500);
const INBOX_CAPACITY: usize = 256;
/// A stored event older than this is not replayed: the platform's catch-up window is a day.
const REPLAY_WINDOW_MS: i64 = 24 * 60 * 60 * 1000;
/// A message whose handling failed (the platform or the store hiccuped) is tried this often,
/// waiting `RETRY_DELAY` times the attempt number in between, before it is given up for this run
/// of the server. It stays in the stored inbox, which the next start replays.
const HANDLING_ATTEMPTS: u32 = 3;
const RETRY_DELAY: Duration = Duration::from_secs(2);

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
    pub(crate) inbox: mpsc::Sender<MessageEvent>,
}

impl Gateway {
    /// The gateway and the receiver of the messages it accepts; [`Gateway::process_inbox`]
    /// drains it, one message at a time so a window sees its messages in order.
    pub fn new(
        channel: watch::Receiver<Channel>,
        bot_open_id: String,
        api: Arc<FeishuApi>,
        store: Arc<dyn Store>,
        im: Arc<ImService>,
        questions: Arc<QuestionService>,
        clock: Arc<dyn Clock>,
    ) -> (Arc<Gateway>, mpsc::Receiver<MessageEvent>) {
        let (inbox, receiver) = mpsc::channel(INBOX_CAPACITY);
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
        };
        (Arc::new(gateway), receiver)
    }

    /// Handles accepted messages until the gateway is dropped.
    pub async fn process_inbox(self: Arc<Self>, mut inbox: mpsc::Receiver<MessageEvent>) {
        while let Some(event) = inbox.recv().await {
            for attempt in 1..=HANDLING_ATTEMPTS {
                let Err(error) = self.handle_message(&event).await else {
                    self.forget(&event.message.message_id).await;
                    break;
                };
                tracing::warn!(%error, attempt, message_id = %event.message.message_id, "feishu message not handled");
                if attempt < HANDLING_ATTEMPTS {
                    tokio::time::sleep(RETRY_DELAY * attempt).await;
                }
            }
        }
    }

    /// Keeps the event of a live message until it is handled, so that a crash between the
    /// platform's acknowledgement and the handling does not lose it, then queues it.
    async fn accept(&self, body: Value) {
        let event = match serde_json::from_value::<MessageEvent>(body.clone()) {
            Ok(event) => event,
            Err(error) => {
                tracing::warn!(%error, "unreadable feishu message event");
                return;
            }
        };
        let channel_id = self.channel.borrow().id.clone();
        if let Err(error) = self
            .store
            .inbox_put(
                &channel_id,
                &event.message.message_id,
                &body,
                self.clock.now_ms(),
            )
            .await
        {
            tracing::warn!(%error, "feishu message not kept; a crash now would lose it");
        }
        let _ = self.inbox.send(event).await;
    }

    async fn forget(&self, message_id: &str) {
        let channel_id = self.channel.borrow().id.clone();
        if let Err(error) = self.store.inbox_done(&channel_id, message_id).await {
            tracing::warn!(%error, %message_id, "handled feishu message stays in the inbox");
        }
    }

    /// Queues the events a previous run accepted and did not finish, oldest first.
    pub async fn replay(&self) {
        let channel_id = self.channel.borrow().id.clone();
        let not_before = self.clock.now_ms() - REPLAY_WINDOW_MS;
        let pending = match self.store.inbox_pending(&channel_id, not_before).await {
            Ok(pending) => pending,
            Err(error) => {
                tracing::warn!(%error, "feishu inbox not read");
                return;
            }
        };
        for (message_id, body) in pending {
            let Ok(event) = serde_json::from_value::<MessageEvent>(body) else {
                tracing::warn!(%message_id, "dropping an unreadable stored feishu event");
                self.forget(&message_id).await;
                continue;
            };
            if self.inbox.send(event).await.is_err() {
                return;
            }
        }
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
            .message_processed(&channel.id, &msg.message_id)
            .await?
        {
            return Ok(());
        }
        let routing = Routing {
            bot_open_id: &self.bot_open_id,
            space_id: &channel.space_id,
            allowed_open_ids: &channel.allowed_open_ids,
            bound_chat_ids: &channel.bound_chat_ids,
        };
        let addressed =
            msg.chat_type == ChatType::P2p || msg.mentioned_open_ids.contains(&self.bot_open_id);
        if is_new_command(&msg.text) && addressed && self.admitted(&msg, &routing) {
            return self.handle_new(&channel, &msg).await;
        }
        let engaged = match &msg.thread_id {
            Some(thread_id) => self
                .store
                .find_window(&channel.space_id, &channel.id, &msg.chat_id, thread_id)
                .await?
                .is_some(),
            None => false,
        };
        let Decision::Dispatch(dispatch) = decide(&msg, &routing, engaged) else {
            return Ok(());
        };
        if let Some(kind) = &msg.unsupported_type {
            let text = format!("暂不支持「{kind}」类型的消息，请改用文字、文件、图片或富文本。");
            self.reply(&channel, &msg, "unsupported", &text).await?;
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
        folded: crate::quote::Folded,
    ) -> Result<(), GatewayError> {
        let window = self.window_for(channel, msg, &dispatch).await?;
        let session = self.store.open_window(window, self.clock.now_ms()).await?;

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
                        parent_id: &msg.message_id,
                        since: msg.create_time.unwrap_or_else(|| self.clock.now_ms()),
                        card: CardMatch::ReplyToParent,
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
        let options = self.reply_options(channel, msg, purpose, false);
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
        // The stop button: only the people who started the run may press it.
        if value.get("action").and_then(Value::as_str) != Some(ABORT_ACTION) {
            return None;
        }
        let run_id = value.get("runId").and_then(Value::as_str)?;
        let channel_id = self.channel.borrow().id.clone();
        if let Err(error) = self.im.stop_run(&channel_id, run_id, &operator).await {
            tracing::warn!(%error, run_id, "could not stop the run");
        }
        None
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
    async fn handle(&self, envelope: Value) -> Option<Value> {
        let kind = envelope
            .pointer("/header/event_type")
            .and_then(Value::as_str)?;
        let body = envelope.get("event")?.clone();
        match kind {
            "im.message.receive_v1" => {
                self.accept(body).await;
                None
            }
            "card.action.trigger" => {
                let event = serde_json::from_value::<CardActionEvent>(body).ok()?;
                tokio::time::timeout(CARD_ACTION_BUDGET, self.handle_card_action(event))
                    .await
                    .ok()
                    .flatten()
            }
            _ => None,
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
