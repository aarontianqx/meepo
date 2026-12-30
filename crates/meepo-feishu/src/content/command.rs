//! Controls come from the sender's original body. Flattening for display can
//! discard media, unknown nodes or formatting that makes a command an example.
use super::{MentionRef, MessageEvent, find_post_body, mention_refs};
use serde_json::Value;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Command {
    Activate,
    Auth(Option<String>),
    New,
    Stop,
    Info,
    Mute(bool),
    Compact(String),
}

impl MessageEvent {
    pub(crate) fn command(&self, bot: &str) -> Option<Command> {
        let message = &self.message;
        let command = parse(
            &message.message_type,
            &message.content,
            &mention_refs(&message.mentions),
            bot,
        )?;
        if command == Command::Activate
            && (self.sender.as_ref()?.sender_type.as_deref() != Some("user")
                || message.chat_type != "group"
                || message.mentions.is_empty())
        {
            return None;
        }
        Some(command)
    }
}

pub(crate) fn parse(kind: &str, raw: &str, mentions: &[MentionRef], bot: &str) -> Option<Command> {
    if !matches!(kind, "text" | "post")
        || !(raw.contains('/') || raw.contains(r"\u002f") || raw.contains(r"\u002F"))
    {
        return None;
    }
    let target = match mentions {
        [] => None,
        [mention] if mention.open_id.as_deref() == Some(bot) && !mention.key.is_empty() => {
            Some(mention.key.as_str())
        }
        _ => return None,
    };
    let body: Value = serde_json::from_str(raw).ok()?;
    let text = match kind {
        "text" => {
            let text = body.get("text")?.as_str()?.trim();
            match target {
                Some(key) => text.strip_prefix(key)?.trim(),
                None => text,
            }
            .to_owned()
        }
        "post" => {
            // Several translations can express different intent.
            if body.get("content").is_none() && body.as_object()?.len() != 1 {
                return None;
            }
            let post = find_post_body(&body)?;
            if let Some(title) = post.get("title")
                && !title.as_str()?.trim().is_empty()
            {
                return None;
            }
            let text = post_text(post.get("content")?, target, bot)?;
            if let Some(other) = post.get("content_v2")
                && post_text(other, target, bot)? != text
            {
                return None;
            }
            text
        }
        _ => return None,
    };
    match text.as_str() {
        "/activate" => Some(Command::Activate),
        "/auth" => Some(Command::Auth(None)),
        t if t.starts_with("/auth confirm ") => {
            Some(Command::Auth(Some(t[14..].trim().to_ascii_lowercase())))
        }
        "/new" => Some(Command::New),
        "/stop" => Some(Command::Stop),
        "/info" => Some(Command::Info),
        "/mute" => Some(Command::Mute(true)),
        "/unmute" => Some(Command::Mute(false)),
        "/compact" => Some(Command::Compact(String::new())),
        t if t.strip_prefix("/compact")?.starts_with(char::is_whitespace) => {
            Some(Command::Compact(t[8..].trim().to_owned()))
        }
        _ => None,
    }
}

fn post_text(rows: &Value, mut target: Option<&str>, bot: &str) -> Option<String> {
    let mut text = String::new();
    for row in rows.as_array()? {
        for node in row.as_array()? {
            if let Some(style) = node.get("style")
                && style
                    .as_array()?
                    .iter()
                    .any(|s| !matches!(s.as_str(), Some("bold" | "italic" | "underline")))
            {
                return None;
            }
            match node.get("tag")?.as_str()? {
                "text" => text.push_str(node.get("text")?.as_str()?),
                "at" if text.trim().is_empty() => {
                    let id = node.get("user_id")?.as_str()?;
                    let key = target.take()?;
                    if id != key && id != bot {
                        return None;
                    }
                }
                _ => return None,
            }
        }
        text.push('\n');
    }
    target.is_none().then(|| text.trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const BOT: &str = "ou_bot";
    fn activation() -> MessageEvent {
        let rows = json!([[
            {"tag":"at","user_id":"@_user_1","user_name":"TestBot","style":[]},
            {"tag":"text","text":" /activate","style":[]}
        ]]);
        serde_json::from_value(json!({
            "sender":{"sender_type":"user","sender_id":{"open_id":"ou_user"}},
            "message":{"chat_id":"oc_group","chat_type":"group","message_id":"om_request",
            "message_type":"post","content":json!({"title":"","content":rows,"content_v2":rows}).to_string(),
            "mentions":[{"key":"@_user_1","id":{"open_id":BOT}}]}
        })).expect("event")
    }

    #[test]
    fn activation_requires_a_real_user_and_a_matching_group_mention() {
        let mut event = activation();
        assert_eq!(event.command(BOT), Some(Command::Activate));
        assert_eq!(event.command("ou_else"), None);
        event.message.chat_type = "p2p".into();
        assert_eq!(event.command(BOT), None);
        event.message.chat_type = "group".into();
        event.message.message_type = "text".into();
        event.message.content = json!({"text":"@_user_1 /activate"}).to_string();
        assert_eq!(event.command(BOT), Some(Command::Activate));
        event.sender = None;
        assert_eq!(event.command(BOT), None);
        let mut event = activation();
        event.message.mentions.clear();
        assert_eq!(event.command(BOT), None);
        event.message.content =
            json!({"content":[[{"tag":"text","text":"/activate"}]]}).to_string();
        assert_eq!(event.command(BOT), None);
    }

    #[test]
    fn only_direct_commands_are_controls() {
        for (name, command) in [
            ("stop", Command::Stop),
            ("info", Command::Info),
            ("new", Command::New),
            ("mute", Command::Mute(true)),
            ("unmute", Command::Mute(false)),
            ("compact", Command::Compact(String::new())),
            (
                "compact  keep decisions",
                Command::Compact("keep decisions".into()),
            ),
        ] {
            let raw = json!({"zh_cn":{"content":[[{"tag":"text","text":" /"},{"tag":"text","text":name,"style":["bold"]}]]}});
            assert_eq!(
                parse("post", &raw.to_string(), &[], BOT),
                Some(command.clone())
            );
            let text = json!({"text":format!(" /{name} ")}).to_string();
            assert_eq!(parse("text", &text, &[], BOT), Some(command));
            for kind in ["interactive", "merge_forward", "file", "post"] {
                assert_eq!(parse(kind, &text, &[], BOT), None);
            }
        }
        for text in [
            "@TestBot /stop",
            "/new more",
            "/mute now",
            "/compactly",
            "/unmute now",
            "please /info",
            "/activate oc_else",
        ] {
            assert_eq!(
                parse("text", &json!({"text":text}).to_string(), &[], BOT),
                None
            );
        }
        for node in [
            json!({"tag":"img"}),
            json!({"tag":"a"}),
            json!({"tag":"unknown"}),
            json!({"tag":"md"}),
            json!({"tag":"at","user_id":"ou_else"}),
        ] {
            let post = json!({"content":[[{"tag":"text","text":"/stop"},node]]});
            assert_eq!(parse("post", &post.to_string(), &[], BOT), None);
        }
        let rows = json!([[{"tag":"text","text":"/new"}]]);
        for post in [
            json!({"title":"example","content":rows}),
            json!({"content":rows,"content_v2":[[]]}),
            json!({"content":[[{"tag":"text","text":"/stop","style":["lineThrough"]}]]}),
        ] {
            assert_eq!(parse("post", &post.to_string(), &[], BOT), None);
        }
    }
}
