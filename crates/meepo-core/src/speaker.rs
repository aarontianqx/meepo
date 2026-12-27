//! How a person's chat message is shown to the model.

use serde::Serialize;

/// Attribution for one message, independent of the session's delivery address.
#[derive(Debug, Clone, Default)]
pub(crate) struct Speaker<'a> {
    pub name: Option<&'a str>,
    pub open_id: Option<&'a str>,
    pub message_id: Option<&'a str>,
    pub time: Option<String>,
}

pub(crate) fn format_user_message(content: &str, speaker: &Speaker<'_>) -> String {
    let mut attrs = Vec::new();
    if let Some(name) = speaker.name {
        attrs.push(format!("sender=\"{}\"", escape_attr(name)));
    }
    if let Some(open_id) = speaker.open_id {
        attrs.push(format!("open_id=\"{}\"", escape_attr(open_id)));
    }
    if let Some(id) = speaker.message_id {
        attrs.push(format!("message_id=\"{}\"", escape_attr(id)));
    }
    if let Some(time) = &speaker.time {
        attrs.push(format!("time=\"{}\"", escape_attr(time)));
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
            name: Some("A \"b\" <c>"),
            open_id: Some("ou_1"),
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
}
