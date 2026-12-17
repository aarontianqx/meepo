//! How a person's chat message is shown to the model.

use serde::Serialize;

/// Who said a message and where.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Speaker {
    pub name: Option<String>,
    pub open_id: Option<String>,
    /// When it was said, already formatted in the session's timezone. Only imported messages
    /// carry it: a live turn shows the clock in `<current-time>`.
    pub time: Option<String>,
    /// The chat's display name, or `私聊` for a private chat.
    pub chat_label: Option<String>,
}

/// `<message sender="..." open_id="..." time="..." chat="...">` around the text, so a group conversation
/// stays attributable. The attributes are escaped; the text is passed through.
pub fn format_user_message(content: &str, speaker: &Speaker) -> String {
    let mut attrs = Vec::new();
    if let Some(name) = &speaker.name {
        attrs.push(format!("sender=\"{}\"", escape_attr(name)));
    }
    if let Some(open_id) = &speaker.open_id {
        attrs.push(format!("open_id=\"{}\"", escape_attr(open_id)));
    }
    if let Some(time) = &speaker.time {
        attrs.push(format!("time=\"{}\"", escape_attr(time)));
    }
    if let Some(label) = &speaker.chat_label {
        attrs.push(format!("chat=\"{}\"", escape_attr(label)));
    }
    format!("<message {}>\n{content}\n</message>", attrs.join(" "))
}

/// A parent message the user replied to, as shown to the model and the console.
#[derive(schemars::JsonSchema, Debug, Clone, PartialEq, Eq, Serialize)]
pub struct QuotedMessage {
    pub sender: String,
    pub body: String,
}

/// Puts the quoted parent in front of the user's text: `<quoted_message>` around its JSON.
pub fn format_quoted_message(quote: &QuotedMessage, text: &str) -> String {
    // A struct of two strings always serializes.
    let json = serde_json::to_string(quote).unwrap_or_default();
    format!("<quoted_message>\n{json}\n</quoted_message>\n{text}")
}

fn escape_attr(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attributes_are_escaped_and_absent_ones_left_out() {
        let speaker = Speaker {
            name: Some("A \"b\" <c>".to_owned()),
            open_id: Some("ou_1".to_owned()),
            ..Speaker::default()
        };
        assert_eq!(
            format_user_message("hi", &speaker),
            "<message sender=\"A &quot;b&quot; &lt;c&gt;\" open_id=\"ou_1\">\nhi\n</message>"
        );
    }

    #[test]
    fn a_quote_goes_in_front_as_json() {
        let quote = QuotedMessage {
            sender: "Ann".to_owned(),
            body: "the \"plan\"".to_owned(),
        };
        assert_eq!(
            format_quoted_message(&quote, "what about it?"),
            "<quoted_message>\n{\"sender\":\"Ann\",\"body\":\"the \\\"plan\\\"\"}\n</quoted_message>\nwhat about it?"
        );
    }

    #[test]
    fn the_time_sits_between_the_open_id_and_the_chat() {
        let speaker = Speaker {
            name: Some("Ann".to_owned()),
            open_id: Some("ou_2".to_owned()),
            time: Some("2026-12-12T20:20:00+08:00".to_owned()),
            chat_label: Some("ops".to_owned()),
        };
        assert_eq!(
            format_user_message("hi", &speaker),
            "<message sender=\"Ann\" open_id=\"ou_2\" time=\"2026-12-12T20:20:00+08:00\" chat=\"ops\">\nhi\n</message>"
        );
    }
}
