//! How transcript entries that carry chat text read to the model, shared by the server (imported
//! history rides in a prompt) and the worker (a rebuilt context replays the transcript).

use serde_json::Value;

use crate::speaker::{Speaker, format_user_message};
use crate::time::format_time;

/// A history-only entry as the model reads it: a note is its wording, a chat message is wrapped
/// with its speaker and the time it was sent in `timezone`.
pub fn render_history_entry(
    kind: &str,
    payload: &Value,
    recorded_at: i64,
    timezone: &str,
) -> String {
    let content = text_field(payload, "content").unwrap_or_default();
    if kind != "message" {
        return content.to_owned();
    }
    let time = format_time(sent_at(payload, recorded_at), timezone);
    if text_field(payload, "role") == Some("assistant") {
        let id = message_id(payload)
            .map(|id| format!(" message_id=\"{id}\""))
            .unwrap_or_default();
        return format!("<assistant_message{id} time=\"{time}\">\n{content}\n</assistant_message>");
    }
    render_message(payload, Some(time))
}

/// Only platform message IDs are reply targets. Internal events also carry deduplication keys.
pub fn platform_message_id(value: &str) -> bool {
    value.strip_prefix("om_").is_some_and(|id| {
        !id.is_empty()
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    })
}

fn message_id(payload: &Value) -> Option<&str> {
    text_field(payload, "externalMessageId").filter(|id| platform_message_id(id))
}

fn render_message(payload: &Value, time: Option<String>) -> String {
    format_user_message(
        text_field(payload, "content").unwrap_or_default(),
        &Speaker {
            name: text_field(payload, "author"),
            open_id: text_field(payload, "authorOpenId"),
            message_id: message_id(payload),
            time,
        },
    )
}

/// The queue preview has no dispatch clock yet.
pub fn render_queued_chat(payload: &Value) -> String {
    render_message(payload, None)
}

/// A dispatch shares one clock across
/// all merged messages, while steering and replay stand on their own.
pub enum MessageClock {
    Dispatch(i64),
    Standalone,
}

pub fn render_chat_turn(
    payload: &Value,
    clock: MessageClock,
    recorded_at: i64,
    timezone: &str,
) -> String {
    let sent = sent_at(payload, recorded_at);
    let show_time = match clock {
        MessageClock::Dispatch(now) => now.saturating_sub(sent) > 60_000,
        MessageClock::Standalone => true,
    };
    render_message(payload, show_time.then(|| format_time(sent, timezone)))
}

pub fn render_user_turn(payload: &Value, recorded_at: i64, timezone: &str) -> String {
    if text_field(payload, "author").is_none()
        && text_field(payload, "authorOpenId").is_none()
        && text_field(payload, "externalMessageId").is_none()
    {
        return text_field(payload, "content")
            .unwrap_or_default()
            .to_owned();
    }
    render_chat_turn(payload, MessageClock::Standalone, recorded_at, timezone)
}

fn text_field<'a>(payload: &'a Value, name: &str) -> Option<&'a str> {
    payload.get(name).and_then(Value::as_str)
}

fn sent_at(payload: &Value, recorded_at: i64) -> i64 {
    payload
        .get("sentAt")
        .and_then(Value::as_i64)
        .unwrap_or(recorded_at)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const AT: i64 = 1_797_150_709_830;

    #[test]
    fn dispatch_clock_is_shared_only_with_recent_messages() {
        let mut payload = json!({"content":"test", "externalMessageId":"om_test", "sentAt":AT});
        for delta in [-1, 0, 60_000, 60_001] {
            let text = render_chat_turn(&payload, MessageClock::Dispatch(AT + delta), 0, "UTC");
            assert_eq!(text.contains(" time="), delta > 60_000);
            assert!(text.contains("message_id=\"om_test\""));
        }
        payload["externalMessageId"] = json!("question:internal");
        let text = render_user_turn(&payload, 0, "UTC");
        assert!(text.contains(" time=") && !text.contains("internal"));
    }

    #[test]
    fn an_imported_message_carries_its_speaker_and_send_time() {
        let payload = json!({"role": "user", "content": "hi", "author": "Ann", "sentAt": AT});
        let text = render_history_entry("message", &payload, 0, "UTC");
        assert!(
            text.starts_with("<message sender=\"Ann\" time=\"2026-"),
            "{text}"
        );
        assert!(text.ends_with("hi\n</message>"), "{text}");
    }

    #[test]
    fn a_note_is_its_wording_and_the_bots_own_post_is_marked() {
        let note = json!({"content": "background follows"});
        assert_eq!(
            render_history_entry("system_note", &note, 0, "UTC"),
            "background follows"
        );
        let own = json!({"role": "assistant", "content": "done", "sentAt": AT});
        assert!(
            render_history_entry("message", &own, 0, "UTC").starts_with("<assistant_message time=")
        );
    }

    #[test]
    fn a_console_turn_stays_bare_and_a_chat_turn_names_its_speaker() {
        let console = json!({"role": "user", "content": "hello"});
        assert_eq!(render_user_turn(&console, AT, "UTC"), "hello");
        let chat = json!({"content": "hello", "author": "Ann", "chatLabel": "ops"});
        let text = render_user_turn(&chat, AT, "UTC");
        assert!(
            text.contains("sender=\"Ann\"") && !text.contains("ops"),
            "{text}"
        );
    }
}
