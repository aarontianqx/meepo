//! Persist before acknowledging. A slow window holds only its own queue head.
use super::*;
use futures::{StreamExt, stream::FuturesUnordered};
use meepo_server_domain::{InboxEntry, Receipt, WindowStop, window_key};
use std::collections::HashSet;

fn thread(msg: &InboundMessage) -> &str {
    match msg.chat_type {
        ChatType::P2p => &msg.sender_open_id,
        ChatType::Group => msg.thread_id.as_deref().unwrap_or(GROUP_MAIN_SUB_ID),
    }
}

impl Gateway {
    pub(super) async fn accept(&self, body: Value) -> Result<(), ()> {
        let event: MessageEvent = serde_json::from_value(body.clone()).map_err(|_| ())?;
        let msg = normalize(&event, &self.bot_open_id);
        let raw = &event.message;
        let key = msg.as_ref().map_or_else(
            || {
                window_key(
                    &raw.chat_id,
                    raw.thread_id.as_deref().unwrap_or(GROUP_MAIN_SUB_ID),
                )
            },
            |m| window_key(&m.chat_id, thread(m)),
        );
        let now = self.clock.now_ms();
        let channel = self.channel.borrow().id.clone();
        let item = InboxEntry {
            id: raw.message_id.clone(),
            window: key,
            body,
            urgent: msg.is_some() && event.command(&self.bot_open_id) == Some(Command::Stop),
            received_at: now,
            sent_at: raw
                .create_time
                .as_deref()
                .and_then(|v| v.parse().ok())
                .unwrap_or(now),
            expires_at: now.saturating_add(self.ttl),
            attempts: 0,
        };
        self.store
            .inbox_put(&channel, item)
            .await
            .map_err(|_| tracing::error!("inbox persistence failed; rejecting event"))?;
        let _ = self.inbox.try_send(());
        Ok(())
    }

    pub async fn process_inbox(self: Arc<Self>, mut wake: mpsc::Receiver<()>) {
        let channel = self.channel.borrow().id.clone();
        let mut running = HashSet::new();
        let mut tasks = FuturesUnordered::new();
        let mut poll = tokio::time::interval(Duration::from_secs(1));
        loop {
            tokio::select! {
                _=poll.tick()=>{},
                _=wake.recv()=>{},
                Some(id)=tasks.next(),if !tasks.is_empty()=>{running.remove(&id);}
            }
            let Ok(pending) = self
                .store
                .inbox_pending(&channel, self.clock.now_ms())
                .await
            else {
                tracing::error!("inbox recovery failed");
                continue;
            };
            tracing::debug!(
                ready = pending.len(),
                active = running.len(),
                "channel inbox"
            );
            for event in pending {
                if running.len() >= if event.urgent { 10 } else { 8 }
                    || !running.insert(event.id.clone())
                {
                    continue;
                }
                tasks.push(self.process(&channel, event));
            }
        }
    }

    async fn process(&self, channel: &str, item: InboxEntry) -> String {
        let now = self.clock.now_ms();
        let result = match serde_json::from_value::<MessageEvent>(item.body) {
            Err(_) => Receipt::Failed("invalid_event"),
            Ok(event)
                if now >= item.expires_at
                    || item.sent_at < item.received_at.saturating_sub(self.ttl) =>
            {
                self.notice(&event, "expired", "消息已过期，如仍需处理请重新发送。")
                    .await;
                Receipt::Failed("expired")
            }
            Ok(event) => match self.handle_message(&event).await {
                Ok(()) => Receipt::Handled,
                Err(GatewayError::Domain(DomainError::PayloadTooLarge(_))) => {
                    self.notice(&event, "size", "消息过长，请拆分发送或改发文件。")
                        .await;
                    Receipt::Failed("input_too_large")
                }
                Err(GatewayError::Domain(
                    DomainError::Unauthorized(_)
                    | DomainError::Validation(_)
                    | DomainError::NotFound(_),
                )) => Receipt::Failed("invalid_request"),
                Err(GatewayError::Api(error)) if error.permanent_target() => {
                    Receipt::Failed("invalid_target")
                }
                Err(error) => {
                    let reason = match error {
                        GatewayError::Api(_) => "platform",
                        GatewayError::Domain(_) => "store",
                    };
                    tracing::warn!(reason, attempt = item.attempts, "inbound retry scheduled");
                    Receipt::Retry(reason, now + (2000_i64 << item.attempts.min(8)).min(300000))
                }
            },
        };
        if self
            .store
            .inbox_done(channel, &item.id, result)
            .await
            .is_err()
        {
            tracing::error!("cannot save inbound outcome");
        }
        item.id
    }

    async fn notice(&self, event: &MessageEvent, purpose: &str, text: &str) {
        let channel = self.channel.borrow().clone();
        let Some(msg) = normalize(event, &self.bot_open_id) else {
            return;
        };
        let routing = Routing {
            bot_open_id: &self.bot_open_id,
            space_id: &channel.space_id,
            allowed_open_ids: &channel.allowed_open_ids,
            bound_chat_ids: &channel.bound_chat_ids,
        };
        let engaged = if let Some(id) = &msg.thread_id {
            self.store
                .find_window(&channel.space_id, &channel.id, &msg.chat_id, id)
                .await
                .is_ok_and(|s| s.is_some())
        } else {
            false
        };
        if matches!(decide(&msg, &routing, engaged), Decision::Dispatch(_)) {
            let _ = self.reply(&channel, &msg, purpose, text).await;
        }
    }

    pub(super) async fn control(
        &self,
        channel: &Channel,
        msg: &InboundMessage,
        command: Command,
    ) -> Result<(), GatewayError> {
        if let Command::Auth(code) = command {
            if let Some(access) = &self.im.access {
                if let Some(code) = code {
                    let ok = access
                        .confirm_code(&channel.id, &msg.sender_open_id, &code)
                        .await;
                    self.reply(
                        channel,
                        msg,
                        "auth",
                        if ok {
                            "已确认登录。"
                        } else {
                            "确认失败，请核对验证码和登录身份。"
                        },
                    )
                    .await?;
                    return self.mark_done(channel, msg).await;
                }
                let w = meepo_server_domain::access::Window {
                    space: channel.space_id.clone(),
                    channel: channel.id.clone(),
                    app: channel.app_id.clone(),
                    chat: msg.chat_id.clone(),
                    sender: msg.sender_open_id.clone(),
                    anchor: msg.message_id.clone(),
                    thread: msg.chat_type == ChatType::Group,
                    direct: msg.chat_type == ChatType::P2p,
                };
                if access.invite(w, None).await.is_ok() {
                    return self.mark_done(channel, msg).await;
                }
            }
            self.reply(channel, msg, "auth", "个人中心未启用或暂时不可用。")
                .await?;
            return self.mark_done(channel, msg).await;
        }
        let sub = thread(msg);
        let text = if matches!(command, Command::Mute(_))
            && (msg.chat_type != ChatType::Group || msg.thread_id.is_none())
        {
            "仅群话题支持静音。".into()
        } else if matches!(&command, Command::Compact(focus) if focus.len()>4096) {
            "压缩重点过长，请缩短至 4096 字节以内。".into()
        } else if command == Command::Stop {
            let count = self
                .im
                .stop(WindowStop {
                    channel: channel.id.clone(),
                    chat: msg.chat_id.clone(),
                    thread: sub.into(),
                    operator: msg.sender_open_id.clone(),
                    expected_run: None,
                    message_id: Some(msg.message_id.clone()),
                })
                .await?;
            let user = self.api.user_name(&msg.sender_open_id).await;
            let name = if user == msg.sender_open_id {
                "本窗口成员"
            } else {
                &user
            };
            match count {
                Some(0) => "当前没有执行中或排队的用户输入。".into(),
                Some(n) => format!("{name} 已停止本会话，共取消 {n} 项。"),
                None => "此停止指令已失效。".into(),
            }
        } else if let Some(s) = self
            .store
            .find_window(&channel.space_id, &channel.id, &msg.chat_id, sub)
            .await?
        {
            if let Command::Compact(focus) = command {
                self.im.compact(&s.id, &msg.message_id, &focus).await?;
                return Ok(());
            }
            if let Command::Mute(muted) = command {
                if self
                    .store
                    .set_muted(&s.id, &msg.message_id, muted, self.clock.now_ms())
                    .await?
                {
                    let text = if muted {
                        "本话题已静音。@我 可临时唤醒，发送 /unmute 恢复自动跟进。"
                    } else {
                        "已恢复自动跟进本话题。"
                    };
                    self.reply(channel, msg, "mute", text).await?;
                }
                return Ok(());
            }
            use meepo_core::RunStatus;
            let runs = self.store.session_runs(&s.id).await?;
            let queued = runs
                .iter()
                .filter(|r| r.status == RunStatus::Queued)
                .count();
            let status = if runs.iter().any(|r| r.status == RunStatus::Running) {
                "运行中"
            } else if runs.iter().any(|r| r.status == RunStatus::Dispatched) {
                "已派发"
            } else if queued == 0 {
                "空闲"
            } else if self.im.waiting(&s.id).await? {
                "等待 Worker 上线"
            } else {
                "排队中"
            };
            let mode = if s.kind != SessionKind::Thread {
                ""
            } else if self.store.thread_muted(&s.id).await? {
                " · 已静音（仅 @）"
            } else {
                " · 自动跟进"
            };
            format!("当前会话 · {status} · 排队 {queued} 项{mode}")
        } else {
            NO_SESSION_TEXT.into()
        };
        self.reply(channel, msg, "control", &text).await?;
        self.mark_done(channel, msg).await
    }
}
