//! The Feishu implementation of what the domain asks of a chat platform.

use std::sync::Arc;

use async_trait::async_trait;
use meepo_core::{DomainError, Question};
use meepo_protocol::dispatch::Attachment;
use meepo_server_domain::{
    CardTarget, ChatPlatform, MEDIA_MAX_BYTES, Media, PostTarget, PostedCard,
};
use sha2::{Digest, Sha256};

use crate::api::{ApiError, FeishuApi, ReplyOptions};
use crate::question_card::{open_card, settled_card};

/// One connected channel's calls out.
pub struct FeishuPlatform {
    pub api: Arc<FeishuApi>,
}

#[async_trait]
impl ChatPlatform for FeishuPlatform {
    async fn identity_card(
        &self,
        w: &meepo_server_domain::access::Window,
        n: meepo_server_domain::access::Notice,
    ) -> Result<(), DomainError> {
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
                    {"tag":"button","type":"primary",
                     "text":{"tag":"plain_text","content":"前往个人中心"},
                     "behaviors":[{"type":"open_url","default_url":url}]}
                ])
            }
            Notice::Confirm { id, code } => {
                let button = |approve: bool, label: &str| {
                    json!({
                        "tag":"button","type":if approve{"primary"}else{"default"},
                        "text":{"tag":"plain_text","content":label},
                        "behaviors":[{"type":"callback","value":{
                            "action":"personal_login","challenge":id,"approve":approve
                        }}]
                    })
                };
                let text = format!(
                    "**个人中心登录确认 · {code}**\n仅当你本人打开的网页显示相同验证码时确认。5 分钟内有效。"
                );
                json!([
                    {"tag":"markdown","content":text},
                    button(true,"确认登录"),button(false,"拒绝")
                ])
            }
        };
        let card = json!({"schema":"2.0","body":{"elements":elements}}).to_string();
        let id = self.api.create_card(&card).await.map_err(unavailable)?;
        self.api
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
        target: &CardTarget,
        question: &Question,
        uuid: &str,
    ) -> Result<PostedCard, DomainError> {
        let card_id = self
            .api
            .create_card(&open_card(question))
            .await
            .map_err(unavailable)?;
        let options = ReplyOptions {
            in_thread: target.in_thread,
            uuid: Some(uuid.to_owned()),
        };
        let sent = self
            .api
            .reply_card(&target.anchor_message_id, &card_id, &options)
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
