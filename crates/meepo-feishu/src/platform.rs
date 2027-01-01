//! The Feishu implementation of what the domain asks of a chat platform.

use std::sync::Arc;

use async_trait::async_trait;
use meepo_core::{DomainError, Question};
use meepo_protocol::dispatch::Attachment;
use meepo_server_domain::access::LoginOutcome;
use meepo_server_domain::{ChatPlatform, MEDIA_MAX_BYTES, Media, PostTarget, PostedCard};
use sha2::{Digest, Sha256};

use crate::api::{ApiError, FeishuApi, ReplyOptions};
use crate::components::{Button, actions};
use crate::question_card::{open_card, settled_card};

/// One connected channel's calls out.
pub struct FeishuPlatform {
    pub api: Arc<FeishuApi>,
}

#[async_trait]
impl ChatPlatform for FeishuPlatform {
    async fn application_token(&self, app: &str, secret: &str) -> Result<String, DomainError> {
        let config = self.api.config();
        if config.app_id != app || config.app_secret != secret {
            return Err(DomainError::Unavailable("Channel is reconnecting".into()));
        }
        self.api
            .tenant_token(false)
            .await
            .map_err(|_| DomainError::Unavailable("Application token unavailable".into()))
    }

    async fn identity_card(
        &self,
        w: &meepo_server_domain::access::Window,
        n: meepo_server_domain::access::Notice,
        outcome: tokio::sync::oneshot::Receiver<LoginOutcome>,
    ) -> Result<(), DomainError> {
        let card = login_card(n);
        let id = self.api.create_card(&card).await.map_err(unavailable)?;
        let sent = self
            .api
            .reply_card(
                &w.anchor,
                &id,
                &ReplyOptions {
                    in_thread: w.thread,
                    uuid: None,
                },
            )
            .await
            .map_err(unavailable)?;
        let api = self.api.clone();
        tokio::spawn(async move {
            let body = login_receipt(outcome.await.unwrap_or(LoginOutcome::Expired));
            let uuid = format!("{:x}", Sha256::digest(format!("login:{id}")));
            // The visible card may be a copy. Reuse the same sequence and UUID
            // when an update times out after the platform has applied it.
            for delay in [0, 1, 4] {
                if delay > 0 {
                    tokio::time::sleep(std::time::Duration::from_secs(delay)).await;
                }
                let shown = api.card_of_message(&sent.message_id).await.ok().flatten();
                match api
                    .update_card(shown.as_deref().unwrap_or(&id), &body, 1, &uuid[..32])
                    .await
                {
                    Ok(()) => return,
                    Err(e) if e.code() == Some(300_317) => return,
                    Err(_) => {}
                }
            }
            tracing::warn!("Could not update a settled login card");
        });
        Ok(())
    }

    async fn send_text(
        &self,
        target: &PostTarget,
        text: &str,
        uuid: &str,
    ) -> Result<String, DomainError> {
        let sent = match &target.anchor_message_id {
            Some(anchor) => {
                let options = ReplyOptions {
                    in_thread: target.in_thread,
                    uuid: Some(uuid.to_owned()),
                };
                self.api.reply_text(anchor, text, &options).await
            }
            None => self.api.send_text(&target.chat_id, text, uuid).await,
        }
        .map_err(unavailable)?;
        Ok(sent.message_id)
    }

    async fn send_media(
        &self,
        target: &PostTarget,
        upload: meepo_server_domain::Upload,
        uuid: &str,
    ) -> Result<String, DomainError> {
        self.api
            .send_media(target, upload, uuid)
            .await
            .map(|sent| sent.message_id)
            .map_err(unavailable)
    }
    async fn post_question(
        &self,
        target: &PostTarget,
        question: &Question,
        uuid: &str,
    ) -> Result<PostedCard, DomainError> {
        let card_id = self
            .api
            .create_card(&open_card(question))
            .await
            .map_err(unavailable)?;
        let sent = self
            .api
            .post_card(target, &card_id, uuid)
            .await
            .map_err(unavailable)?;
        // A repeated post (same uuid) returns the first message, which shows the first card.
        let shown = self
            .api
            .card_of_message(&sent.message_id)
            .await
            .map_err(unavailable)?
            .unwrap_or(card_id);
        Ok(PostedCard {
            card_id: shown,
            message_id: sent.message_id,
        })
    }

    async fn show_question(&self, question: &Question) -> Result<(), DomainError> {
        if question.card_id.is_empty() {
            return Ok(());
        }
        // The open card is sequence 0; the settled one is the question's only update, so a
        // retry reuses sequence and uuid and the platform drops it.
        let uuid = format!("{:x}", Sha256::digest(format!("question:{}", question.id)));
        match self
            .api
            .update_card(&question.card_id, &settled_card(question), 1, &uuid[..32])
            .await
        {
            Ok(()) => Ok(()),
            // 300317: the sequence was already used: this update was applied before.
            Err(error) if error.code() == Some(300_317) => Ok(()),
            Err(error) => Err(unavailable(error)),
        }
    }

    async fn read_media(&self, attachment: &Attachment) -> Result<Media, DomainError> {
        let (bytes, mime_type) = self
            .api
            .download_media(attachment, MEDIA_MAX_BYTES)
            .await
            .map_err(unavailable)?;
        Ok(Media {
            bytes,
            mime_type,
            file_name: attachment.file_name.clone(),
        })
    }
}

fn unavailable(error: ApiError) -> DomainError {
    DomainError::Unavailable(error.to_string())
}

fn login_card(n: meepo_server_domain::access::Notice) -> String {
    use meepo_server_domain::access::Notice;
    use serde_json::json;
    let elements = match n {
        Notice::Invite { url, provider } => {
            let text = match provider {
                Some(p) => format!(
                    "任务等待 {p} 授权。30 分钟内完成后自动接续，无需再次回复。入口 10 分钟内有效，过期可发送 /auth。"
                ),
                None => "管理个人账号与空间授权。入口 10 分钟内有效。".into(),
            };
            json!([
                {"tag":"markdown","content":text},
                Button::Primary.render("前往个人中心", json!({"type":"open_url","default_url":url}))
            ])
        }
        Notice::Confirm {
            id,
            code,
            association,
        } => {
            let button = |approve: bool, label: &str| {
                let style = if approve {
                    Button::Primary
                } else {
                    Button::Default
                };
                style.callback(
                    label,
                    json!({
                        "action":"personal_login","challenge":id,"approve":approve
                    }),
                )
            };
            let action = match association {
                None => "个人中心登录",
                Some(false) => "合并本人与工作台身份及工具授权",
                Some(true) => "停用此聊天身份，保留工作台登录",
            };
            let text = format!(
                "**{action}确认 · {code}**\n仅当你本人打开的网页显示相同验证码时确认。5 分钟内有效。"
            );
            json!([
                {"tag":"markdown","content":text},
                actions([button(true,if association.is_some(){"确认身份变更"}else{"确认登录"}),button(false,"拒绝")])
            ])
        }
    };
    json!({"schema":"2.0","body":{"elements":elements}}).to_string()
}

#[test]
fn login_actions_wrap_and_keep_the_challenge() {
    let data = login_card(meepo_server_domain::access::Notice::Confirm {
        id: "challenge".into(),
        code: "example".into(),
        association: Some(true),
    });
    let card: serde_json::Value = serde_json::from_str(&data).unwrap();
    let row = &card["body"]["elements"][1];
    assert_eq!(row["flex_mode"], "flow");
    for (index, approve) in [true, false].into_iter().enumerate() {
        let button = &row["columns"][index]["elements"][0];
        assert_eq!(button["size"], "small");
        assert_eq!(
            button["behaviors"][0]["value"],
            serde_json::json!({"action":"personal_login","challenge":"challenge","approve":approve})
        );
    }
}

fn login_receipt(outcome: LoginOutcome) -> String {
    let text = match outcome {
        LoginOutcome::Opened => "已使用此入口。请在原浏览器继续，重新登录可发送 /auth。",
        LoginOutcome::Approved => "已确认，请返回原浏览器查看结果。",
        LoginOutcome::Rejected => "已拒绝登录。",
        LoginOutcome::Expired => "登录请求已过期。请发送 /auth 重新登录。",
    };
    serde_json::json!({"schema":"2.0","body":{"elements":[{"tag":"markdown","content":text}]}})
        .to_string()
}

#[test]
fn settled_login_cards_contain_only_a_receipt() {
    for outcome in [
        LoginOutcome::Opened,
        LoginOutcome::Approved,
        LoginOutcome::Rejected,
        LoginOutcome::Expired,
    ] {
        let card: serde_json::Value = serde_json::from_str(&login_receipt(outcome)).unwrap();
        let elements = card["body"]["elements"].as_array().unwrap();
        assert_eq!(elements.len(), 1);
        assert_eq!(elements[0]["tag"], "markdown");
        assert!(!elements[0]["content"].as_str().unwrap().is_empty());
    }
}
