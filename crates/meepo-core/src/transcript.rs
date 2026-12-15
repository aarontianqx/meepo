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
        return format!("<assistant_message time=\"{time}\">\n{content}\n</assistant_message>");
    }
    format_user_message(
        content,
        &Speaker {
            name: text_field(payload, "author").map(str::to_owned),
            open_id: text_field(payload, "authorOpenId").map(str::to_owned),
            time: Some(time),
            chat_label: None,
        },
    )
}

/// The text of a recorded `user_message`: the speaker wrapper when the message names a speaker
/// or a chat, the bare text otherwise (a console message).
pub fn render_user_turn(payload: &Value, recorded_at: i64, timezone: &str) -> String {
    let content = text_field(payload, "content").unwrap_or_default();
    let speaker = Speaker {
        name: text_field(payload, "author").map(str::to_owned),
        open_id: text_field(payload, "authorOpenId").map(str::to_owned),
        time: Some(format_time(sent_at(payload, recorded_at), timezone)),
        chat_label: text_field(payload, "chatLabel").map(str::to_owned),
    };
    if speaker.name.is_none() && speaker.open_id.is_none() && speaker.chat_label.is_none() {
        return content.to_owned();
    }
    format_user_message(content, &speaker)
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
            text.contains("sender=\"Ann\"") && text.contains("chat=\"ops\""),
            "{text}"
        );
    }
}
