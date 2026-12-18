//! Feishu events as received, and their reduction to what the router decides on.

use meepo_protocol::dispatch::{Attachment, MediaKind};
use meepo_server_domain::{ChatType, InboundMessage};
use serde::Deserialize;
use serde_json::Value;

/// `im.message.receive_v1` (wire input).
#[derive(Debug, Clone, Deserialize)]
pub struct MessageEvent {
    pub sender: Option<Sender>,
    pub message: RawMessage,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Sender {
    pub sender_id: Option<SenderId>,
    pub sender_type: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SenderId {
    pub open_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RawMessage {
    pub message_id: String,
    pub chat_id: String,
    pub chat_type: String,
    pub thread_id: Option<String>,
    pub root_id: Option<String>,
    pub parent_id: Option<String>,
    pub message_type: String,
    pub content: String,
    /// Epoch ms as a string.
    pub create_time: Option<String>,
    #[serde(default)]
    pub mentions: Vec<Mention>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Mention {
    pub key: String,
    pub name: Option<String>,
    pub id: Option<SenderId>,
}

/// `card.action.trigger` (wire input).
#[derive(Debug, Clone, Deserialize)]
pub struct CardActionEvent {
    pub operator: Option<SenderId>,
    pub action: Option<CardAction>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CardAction {
    pub value: Option<Value>,
    /// What a form's inputs held when it was submitted.
    pub form_value: Option<Value>,
}

fn image(message_id: &str, file_key: String) -> Attachment {
    Attachment {
        message_id: message_id.into(),
        file_key,
        kind: MediaKind::Image,
        file_name: None,
    }
}

/// What a message body reads as.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Body {
    pub text: String,
    pub attachments: Vec<Attachment>,
    /// The message type nobody can read here.
    pub unsupported: bool,
}

/// Reduces a message event to a routable message. `None` for a message that is not from a person
/// or has an unreadable body.
pub fn normalize(event: &MessageEvent, bot_open_id: &str) -> Option<InboundMessage> {
    let message = &event.message;
    let sender = event.sender.as_ref()?;
    if sender
        .sender_type
        .as_deref()
        .is_some_and(|kind| kind != "user")
    {
        return None;
    }
    let sender_open_id = sender.sender_id.as_ref()?.open_id.clone()?;
    let chat_type = match message.chat_type.as_str() {
        "p2p" => ChatType::P2p,
        "group" => ChatType::Group,
        _ => return None,
    };
    let body = read_body(&message.message_id, &message.message_type, &message.content)?;

    let mentions = mention_refs(&message.mentions);
    let Resolved {
        text,
        mentioned_open_ids,
    } = resolve_mentions(&body.text, &mentions, Some(bot_open_id));

    Some(InboundMessage {
        message_id: message.message_id.clone(),
        chat_id: message.chat_id.clone(),
        chat_type,
        thread_id: message.thread_id.clone().filter(|id| !id.is_empty()),
        root_id: message.root_id.clone().filter(|id| !id.is_empty()),
        // Feishu stamps every thread message with parent_id = the thread root: not a user quote.
        parent_id: match (&message.thread_id, &message.parent_id, &message.root_id) {
            (Some(_), parent, root) if parent == root => None,
            (_, parent, _) => parent.clone().filter(|id| !id.is_empty()),
        },
        create_time: message
            .create_time
            .as_deref()
            .and_then(|time| time.parse().ok()),
        sender_open_id,
        text,
        mentioned_open_ids,
        attachments: body.attachments,
        unsupported_type: body.unsupported.then(|| message.message_type.clone()),
    })
}

/// A mention in a message: the placeholder in its text and who it stands for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MentionRef {
    pub key: String,
    pub name: Option<String>,
    pub open_id: Option<String>,
}

/// The mentions of an event as the text resolution reads them.
pub fn mention_refs(mentions: &[Mention]) -> Vec<MentionRef> {
    mentions
        .iter()
        .map(|mention| MentionRef {
            key: mention.key.clone(),
            name: mention.name.clone(),
            open_id: mention.id.as_ref().and_then(|id| id.open_id.clone()),
        })
        .collect()
}

/// A message text with its mention placeholders replaced, and who was mentioned.
#[derive(Debug, PartialEq, Eq)]
pub struct Resolved {
    pub text: String,
    pub mentioned_open_ids: Vec<String>,
}

/// Replaces mention placeholders by `@name`. With `strip_bot`, the bot's own mention is dropped
/// (it only addresses the bot and would clutter the prompt) unless nothing else is left.
pub fn resolve_mentions(
    body_text: &str,
    mentions: &[MentionRef],
    strip_bot: Option<&str>,
) -> Resolved {
    let mut text = body_text.to_owned();
    let mut named = body_text.to_owned();
    let mut mentioned_open_ids = Vec::new();
    for mention in mentions {
        let readable = match &mention.name {
            Some(name) if !name.is_empty() => format!("@{name}"),
            _ => mention.key.clone(),
        };
        let open_id = mention.open_id.as_deref();
        named = named.replace(&mention.key, &readable);
        let replacement = if open_id.is_some() && open_id == strip_bot {
            ""
        } else {
            &readable
        };
        text = text.replace(&mention.key, replacement);
        if let Some(open_id) = open_id {
            mentioned_open_ids.push(open_id.to_owned());
        }
    }
    // A bare "@bot" keeps its name so the turn still has a prompt.
    let text = match text.trim() {
        "" => named.trim().to_owned(),
        trimmed => trimmed.to_owned(),
    };
    Resolved {
        text,
        mentioned_open_ids,
    }
}

/// What a message of any type reads as in imported history, and the attachments it carries.
pub fn history_text(
    message_id: &str,
    message_type: &str,
    raw: &str,
    mentions: &[MentionRef],
) -> (String, Vec<Attachment>) {
    match message_type {
        "text" | "post" | "file" => match read_body(message_id, message_type, raw) {
            Some(body) => (
                resolve_mentions(&body.text, mentions, None).text,
                body.attachments,
            ),
            None => (format!("[{message_type}]"), Vec::new()),
        },
        "image" => {
            let keys = read_body(message_id, "image", raw)
                .map(|body| body.attachments)
                .unwrap_or_default();
            ("[图片]".to_owned(), keys)
        }
        "interactive" => {
            let text = card_text(raw);
            let text = if text.is_empty() {
                "[卡片消息]".to_owned()
            } else {
                format!("[卡片消息]\n{text}")
            };
            (text, Vec::new())
        }
        other => (format!("[{other}]"), Vec::new()),
    }
}

/// The visible text of a card body (wire input): every `content` string of its markdown and
/// text elements, in order.
fn card_text(raw: &str) -> String {
    fn walk(value: &Value, out: &mut Vec<String>) {
        match value {
            Value::Object(map) => {
                for (key, child) in map {
                    match (key.as_str(), child) {
                        ("content", Value::String(text)) if !text.trim().is_empty() => {
                            out.push(text.trim().to_owned());
                        }
                        _ => walk(child, out),
                    }
                }
            }
            Value::Array(items) => items.iter().for_each(|item| walk(item, out)),
            _ => {}
        }
    }
    let Ok(card) = serde_json::from_str::<Value>(raw) else {
        return String::new();
    };
    let mut parts = Vec::new();
    walk(&card, &mut parts);
    parts.dedup();
    parts.join("\n")
}

/// Whether the text is the `/new` command, ignoring mentions.
pub fn is_new_command(text: &str) -> bool {
    text.split_whitespace()
        .filter(|word| !word.starts_with('@'))
        .collect::<Vec<_>>()
        == ["/new"]
}

/// Reads a message body by type (wire input); `None` when a readable type has an invalid body.
pub fn read_body(message_id: &str, message_type: &str, raw: &str) -> Option<Body> {
    if !matches!(message_type, "text" | "image" | "post" | "file") {
        return Some(Body {
            unsupported: true,
            ..Body::default()
        });
    }
    let content: Value = serde_json::from_str(raw).ok()?;
    if !content.is_object() {
        return None;
    }
    match message_type {
        "post" => {
            let post = parse_post(message_id, &content);
            (!post.text.is_empty() || !post.attachments.is_empty()).then_some(post)
        }
        "file" => {
            let key = content
                .get("file_key")?
                .as_str()
                .filter(|s| !s.is_empty())?;
            let name = content
                .get("file_name")
                .and_then(Value::as_str)
                .and_then(|s| s.rsplit(['/', '\\']).next())
                .map(str::trim)
                .filter(|s| {
                    !s.is_empty()
                        && s.len() <= 255
                        && !matches!(*s, "." | "..")
                        && !s.contains(char::is_control)
                })
                .unwrap_or("attachment");
            Some(Body {
                text: format!("[File: {name}]"),
                attachments: vec![Attachment {
                    message_id: message_id.into(),
                    file_key: key.into(),
                    kind: MediaKind::File,
                    file_name: Some(name.into()),
                }],
                unsupported: false,
            })
        }
        "image" => {
            let key = content
                .get("image_key")?
                .as_str()
                .filter(|key| !key.is_empty())?;
            Some(Body {
                text: "[Image]".to_owned(),
                attachments: vec![image(message_id, key.to_owned())],
                unsupported: false,
            })
        }
        _ => Some(Body {
            text: content.get("text")?.as_str()?.to_owned(),
            ..Body::default()
        }),
    }
}

/// Flattens a `post` (rich text) body into text and image keys. Mentions are emitted as the
/// event's mention keys so the caller's substitution handles them as it does for `text`.
fn parse_post(message_id: &str, content: &Value) -> Body {
    let mut images = Vec::new();
    let mut lines: Vec<String> = Vec::new();
    if let Some(post) = find_post_body(content) {
        if let Some(title) = post.get("title").and_then(Value::as_str)
            && !title.is_empty()
        {
            lines.push(title.to_owned());
        }
        for paragraph in post
            .get("content")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default()
        {
            let nodes = paragraph.as_array().map(Vec::as_slice).unwrap_or_default();
            lines.push(
                nodes
                    .iter()
                    .map(|node| render_node(node, &mut images))
                    .collect(),
            );
        }
    }
    Body {
        text: lines.join("\n").trim().to_owned(),
        attachments: images
            .into_iter()
            .map(|key| image(message_id, key))
            .collect(),
        unsupported: false,
    }
}

/// Received posts carry `{title, content}` directly; some payloads wrap it in a locale key.
fn find_post_body(content: &Value) -> Option<&Value> {
    if content.get("content").is_some_and(Value::is_array) {
        return Some(content);
    }
    content
        .as_object()?
        .values()
        .find(|value| value.get("content").is_some_and(Value::is_array))
}

fn render_node(node: &Value, images: &mut Vec<String>) -> String {
    let field = |name: &str| node.get(name).and_then(Value::as_str);
    match field("tag").unwrap_or_default() {
        "text" => field("text").unwrap_or_default().to_owned(),
        "a" => match (field("href"), field("text")) {
            (Some(href), text) if Some(href) != text => {
                format!("[{}]({href})", text.unwrap_or(href))
            }
            (_, text) => text.unwrap_or_default().to_owned(),
        },
        "at" => match (field("user_id"), field("user_name")) {
            (Some(id), _) if id.starts_with("@_") => id.to_owned(),
            (_, Some(name)) => format!("@{name}"),
            (id, None) => id.unwrap_or_default().to_owned(),
        },
        "img" => {
            if let Some(key) = field("image_key") {
                images.push(key.to_owned());
            }
            "[Image]".to_owned()
        }
        "media" => "[Video]".to_owned(),
        "emotion" => field("emoji_type").map_or_else(String::new, |kind| format!(":{kind}:")),
        "hr" => "---".to_owned(),
        "code_block" => format!(
            "```{}\n{}\n```",
            field("language").unwrap_or_default().to_lowercase(),
            field("text").unwrap_or_default()
        ),
        "md" => replace_md_mentions(field("text").unwrap_or_default()),
        _ => String::new(),
    }
}

/// `<at user_id="id">name</at>` becomes the mention key or `@name`.
fn replace_md_mentions(text: &str) -> String {
    const OPEN: &str = "<at user_id=\"";
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find(OPEN) {
        let after = &rest[start + OPEN.len()..];
        let parsed = after.find("\">").and_then(|id_end| {
            let tail = &after[id_end + 2..];
            tail.find("</at>")
                .map(|name_end| (&after[..id_end], &tail[..name_end], &tail[name_end + 5..]))
        });
        let Some((id, name, remainder)) = parsed else {
            break;
        };
        out.push_str(&rest[..start]);
        if id.starts_with("@_") {
            out.push_str(id);
        } else {
            out.push('@');
            out.push_str(name);
        }
        rest = remainder;
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const BOT: &str = "ou_bot";

    fn event(chat_type: &str, message_type: &str, content: Value, extra: Value) -> MessageEvent {
        let mut message = json!({
            "message_id": "om_1",
            "chat_id": "oc_1",
            "chat_type": chat_type,
            "message_type": message_type,
            "content": content.to_string(),
            "create_time": "1700000000000",
        });
        for (key, value) in extra.as_object().cloned().unwrap_or_default() {
            message[key] = value;
        }
        serde_json::from_value(json!({
            "sender": { "sender_id": { "open_id": "ou_a" }, "sender_type": "user" },
            "message": message,
        }))
        .expect("event")
    }

    #[test]
    fn the_bots_own_mention_is_stripped_and_others_are_named() {
        let event = event(
            "group",
            "text",
            json!({ "text": "@_user_1 ask @_user_2 about it" }),
            json!({ "mentions": [
                { "key": "@_user_1", "name": "Meepo", "id": { "open_id": BOT } },
                { "key": "@_user_2", "name": "Ann", "id": { "open_id": "ou_ann" } },
            ]}),
        );
        let msg = normalize(&event, BOT).expect("message");
        assert_eq!(msg.text, "ask @Ann about it");
        assert_eq!(msg.mentioned_open_ids, vec![BOT, "ou_ann"]);
        assert_eq!(msg.create_time, Some(1_700_000_000_000));
    }

    #[test]
    fn a_bare_mention_keeps_the_name_so_the_turn_has_a_prompt() {
        let event = event(
            "group",
            "text",
            json!({ "text": "@_user_1" }),
            json!({ "mentions": [{ "key": "@_user_1", "name": "Meepo", "id": { "open_id": BOT } }] }),
        );
        assert_eq!(normalize(&event, BOT).expect("message").text, "@Meepo");
    }

    #[test]
    fn a_thread_messages_parent_equal_to_its_root_is_not_a_quote() {
        let event = event(
            "group",
            "text",
            json!({ "text": "hi" }),
            json!({ "thread_id": "omt_1", "root_id": "om_0", "parent_id": "om_0" }),
        );
        let msg = normalize(&event, BOT).expect("message");
        assert_eq!(msg.parent_id, None);
        assert_eq!(msg.root_id.as_deref(), Some("om_0"));
        let quoting = self::event(
            "group",
            "text",
            json!({ "text": "hi" }),
            json!({ "thread_id": "omt_1", "root_id": "om_0", "parent_id": "om_5" }),
        );
        assert_eq!(
            normalize(&quoting, BOT)
                .expect("message")
                .parent_id
                .as_deref(),
            Some("om_5")
        );
    }

    #[test]
    fn messages_from_apps_are_not_normalized() {
        let mut raw = event("group", "text", json!({ "text": "hi" }), json!({}));
        raw.sender.as_mut().expect("sender").sender_type = Some("app".into());
        assert!(normalize(&raw, BOT).is_none());
    }

    #[test]
    fn a_post_flattens_to_text_and_images() {
        let event = event(
            "p2p",
            "post",
            json!({ "title": "T", "content": [
                [ { "tag": "text", "text": "see " }, { "tag": "a", "text": "docs", "href": "https://x.y" } ],
                [ { "tag": "img", "image_key": "img_1" }, { "tag": "md", "text": "hi <at user_id=\"@_user_1\">B</at>" } ],
            ]}),
            json!({}),
        );
        let msg = normalize(&event, BOT).expect("message");
        assert_eq!(msg.text, "T\nsee [docs](https://x.y)\n[Image]hi @_user_1");
        assert_eq!(msg.attachments.len(), 1);
        assert_eq!(msg.attachments[0].file_key, "img_1");
    }

    #[test]
    fn an_unreadable_type_is_flagged_and_a_broken_body_is_dropped() {
        let sticker = event("p2p", "sticker", json!({}), json!({}));
        assert_eq!(
            normalize(&sticker, BOT)
                .expect("message")
                .unsupported_type
                .as_deref(),
            Some("sticker")
        );
        let mut broken = event("p2p", "text", json!({}), json!({}));
        broken.message.content = "not json".into();
        assert!(normalize(&broken, BOT).is_none());
    }

    #[test]
    fn the_new_command_ignores_mentions() {
        assert!(is_new_command("/new"));
        assert!(is_new_command("@Meepo /new"));
        assert!(!is_new_command("/new thing"));
        assert!(!is_new_command("please /new"));
    }
}
