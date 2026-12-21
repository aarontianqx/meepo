//! Reduce platform listings to reference material for chat history.
use serde_json::Value;

use crate::content::{MentionRef, history_text};

/// Who sent a listed message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListedSender {
    User {
        open_id: String,
    },
    /// An app (bot), by app id.
    App {
        app_id: String,
    },
    Other,
}

/// One message of a chat or thread listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedMessage {
    pub message_id: String,
    pub chat_id: String,
    pub message_type: String,
    pub sender: ListedSender,
    /// Epoch ms.
    pub created_at: i64,
    pub thread_id: Option<String>,
    pub root_id: Option<String>,
    pub parent_id: Option<String>,
    pub deleted: bool,
    /// The body as the platform serializes it.
    pub content: String,
    pub mentions: Vec<MentionRef>,
}

impl ListedMessage {
    /// Reads one item of a list or get response; `None` when it lacks an id.
    pub fn from_item(item: &Value) -> Option<ListedMessage> {
        let text = |value: Option<&Value>| {
            value
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
                .map(str::to_owned)
        };
        let sender_id = text(item.pointer("/sender/id"));
        let sender = match (
            item.pointer("/sender/sender_type").and_then(Value::as_str),
            sender_id,
        ) {
            (Some("user"), Some(open_id)) => ListedSender::User { open_id },
            (Some("app"), Some(app_id)) => ListedSender::App { app_id },
            _ => ListedSender::Other,
        };
        let mentions = item
            .get("mentions")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default()
            .iter()
            .filter_map(|mention| {
                Some(MentionRef {
                    key: text(mention.get("key"))?,
                    name: text(mention.get("name")),
                    open_id: text(mention.get("id")),
                })
            })
            .collect();
        Some(ListedMessage {
            message_id: text(item.get("message_id"))?,
            chat_id: text(item.get("chat_id")).unwrap_or_default(),
            message_type: text(item.get("msg_type")).unwrap_or_default(),
            sender,
            created_at: item
                .get("create_time")
                .and_then(Value::as_str)
                .and_then(|time| time.parse().ok())
                .unwrap_or_default(),
            thread_id: text(item.get("thread_id")),
            root_id: text(item.get("root_id")),
            parent_id: text(item.get("parent_id")),
            deleted: item
                .get("deleted")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            content: text(item.pointer("/body/content")).unwrap_or_default(),
            mentions,
        })
    }

    /// A reply inside a thread, as opposed to the main stream's top-level messages (a thread's
    /// root has a thread id but no root id).
    pub fn is_thread_reply(&self) -> bool {
        self.thread_id.is_some() && self.root_id.is_some()
    }

    /// What the message reads as, and the attachments it carries.
    pub fn read(&self) -> (String, Vec<meepo_protocol::dispatch::Attachment>) {
        history_text(
            &self.message_id,
            &self.message_type,
            &self.content,
            &self.mentions,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn item(extra: Value) -> Value {
        let mut base = json!({
            "message_id": "om_1",
            "chat_id": "oc_1",
            "msg_type": "text",
            "create_time": "1700000000000",
            "sender": { "id": "ou_a", "id_type": "open_id", "sender_type": "user" },
            "body": { "content": "{\"text\":\"hi @_user_1\"}" },
            "mentions": [{ "key": "@_user_1", "id": "ou_b", "name": "Bea" }],
        });
        for (key, value) in extra.as_object().cloned().unwrap_or_default() {
            base[key] = value;
        }
        base
    }

    #[test]
    fn an_item_reads_into_sender_time_text_and_mentions() {
        let message = ListedMessage::from_item(&item(json!({}))).expect("message");
        assert_eq!(
            message.sender,
            ListedSender::User {
                open_id: "ou_a".into()
            }
        );
        assert_eq!(message.created_at, 1_700_000_000_000);
        assert_eq!(message.read().0, "hi @Bea");
    }

    #[test]
    fn apps_cards_and_images_read_as_placeholders_with_text() {
        let card = ListedMessage::from_item(&item(json!({
            "msg_type": "interactive",
            "sender": { "id": "cli_x", "id_type": "app_id", "sender_type": "app" },
            "body": { "content": "{\"elements\":[[{\"tag\":\"text\",\"text\":\"x\"}]],\"header\":{\"title\":{\"content\":\"Build\"}}}" },
        })))
        .expect("message");
        assert_eq!(
            card.sender,
            ListedSender::App {
                app_id: "cli_x".into()
            }
        );
        assert_eq!(card.read().0, "[卡片消息]\nBuild\nx");

        let image = ListedMessage::from_item(&item(json!({
            "msg_type": "image",
            "body": { "content": "{\"image_key\":\"img_1\"}" },
        })))
        .expect("message");
        assert_eq!(image.read().0, "[图片]");
        assert_eq!(image.read().1[0].file_key, "img_1");

        let sticker =
            ListedMessage::from_item(&item(json!({ "msg_type": "sticker" }))).expect("message");
        assert_eq!(sticker.read().0, "[sticker]");
    }

    #[test]
    fn a_thread_root_is_not_a_thread_reply() {
        let root = ListedMessage::from_item(&item(json!({ "thread_id": "omt_1" }))).expect("m");
        assert!(!root.is_thread_reply());
        let reply = ListedMessage::from_item(&item(json!({
            "thread_id": "omt_1", "root_id": "om_0"
        })))
        .expect("m");
        assert!(reply.is_thread_reply());
    }
}
