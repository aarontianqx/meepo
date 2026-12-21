//! Turns a session's server transcript back into the messages a model saw, for a worker that
//! holds no journal of the session.
//!
//! The transcript keeps what happened, not the exact request: it has no reasoning blocks and does
//! not say which tool calls shared one assistant message. The rebuild is therefore a faithful
//! replay of the conversation, not a byte-exact copy of the original context.

use std::collections::HashMap;

use meepo_agent::{Message, Part};
use meepo_core::{render_history_entry, render_user_turn};
use meepo_protocol::snapshot::SnapshotEntry;
use serde_json::Value;

use crate::turn_input::frame;

/// Origin of rebuilt assistant messages. It matches no provider, so no provider-bound reasoning
/// data is replayed with them.
const ORIGIN: &str = "transcript";

const UNKNOWN_OUTCOME: &str = "Outcome unknown: worker stopped before the result was confirmed. \
     Do not blindly repeat this operation; inspect its effects or ask the user.";

/// The conversation `entries` (oldest first) describe, in the session's `timezone`.
pub fn rebuild(entries: &[SnapshotEntry], timezone: &str) -> Vec<Message> {
    let mut builder = Builder::default();
    for entry in entries {
        let payload = &entry.payload;
        match entry.kind.as_str() {
            "user_message" => {
                let text = render_user_turn(payload, entry.timestamp, timezone);
                builder.user(&frame(&text, entry.timestamp, timezone, None));
                for value in payload
                    .get("attachments")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    if let Ok(resource) = serde_json::from_value::<
                        meepo_protocol::dispatch::Attachment,
                    >(value.clone())
                    {
                        let name = resource.file_name.as_deref().unwrap_or("image");
                        builder.user(&format!(
                            "[Attachment {name:?}, download_attachment id={}]",
                            resource.reference()
                        ));
                    }
                }
            }
            "message" | "system_note" => builder.user(&render_history_entry(
                &entry.kind,
                payload,
                entry.timestamp,
                timezone,
            )),
            "assistant_text" => builder.assistant_text(string_field(payload, "content")),
            "tool_call" => builder.tool_call(
                string_field(payload, "toolCallId"),
                string_field(payload, "toolName"),
                payload.get("args").cloned().unwrap_or(Value::Null),
            ),
            "tool_result" => builder.tool_result(
                string_field(payload, "toolCallId"),
                payload.get("result"),
                payload
                    .get("isError")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            ),
            _ => {}
        }
    }
    builder.finish()
}

fn string_field<'a>(payload: &'a Value, name: &str) -> &'a str {
    payload
        .get(name)
        .and_then(Value::as_str)
        .unwrap_or_default()
}

/// One tool call's reported outcome.
struct Outcome {
    text: String,
    is_error: bool,
}

#[derive(Default)]
struct Builder {
    messages: Vec<Message>,
    /// The assistant message being built: text first, then the calls of one step.
    step: Vec<Part>,
    outcomes: HashMap<String, Outcome>,
}

impl Builder {
    fn user(&mut self, text: &str) {
        self.close_step();
        if let Some(Message::User { parts }) = self.messages.last_mut()
            && let Some(Part::Text { text: last }) = parts.last_mut()
        {
            last.push('\n');
            last.push_str(text);
            return;
        }
        self.messages.push(Message::user_text(text));
    }

    fn assistant_text(&mut self, text: &str) {
        // Text after a step's calls opens the next step.
        if self.has_calls() {
            self.close_step();
        }
        if !text.is_empty() {
            self.step.push(Part::Text {
                text: text.to_owned(),
            });
        }
    }

    fn tool_call(&mut self, id: &str, name: &str, args: Value) {
        // A call after results belongs to a new step.
        if !self.outcomes.is_empty() {
            self.close_step();
        }
        self.step.push(Part::ToolCall {
            id: id.to_owned(),
            name: name.to_owned(),
            args,
            opaque: None,
        });
    }

    fn tool_result(&mut self, id: &str, result: Option<&Value>, is_error: bool) {
        let called = self
            .step
            .iter()
            .any(|part| matches!(part, Part::ToolCall { id: call, .. } if call == id));
        if !called {
            return;
        }
        let text = match result {
            Some(Value::String(text)) => text.clone(),
            Some(other) => other.to_string(),
            None => String::new(),
        };
        self.outcomes
            .insert(id.to_owned(), Outcome { text, is_error });
    }

    fn has_calls(&self) -> bool {
        self.step
            .iter()
            .any(|part| matches!(part, Part::ToolCall { .. }))
    }

    /// Ends the assistant message in progress, followed by one result per call: the reported one,
    /// or an unknown-outcome error for a call the run never finished.
    fn close_step(&mut self) {
        if self.step.is_empty() {
            return;
        }
        let parts = std::mem::take(&mut self.step);
        let calls: Vec<String> = parts
            .iter()
            .filter_map(|part| match part {
                Part::ToolCall { id, .. } => Some(id.clone()),
                _ => None,
            })
            .collect();
        self.messages.push(Message::Assistant {
            parts,
            origin: ORIGIN.to_owned(),
        });
        for id in calls {
            let outcome = self.outcomes.remove(&id).unwrap_or(Outcome {
                text: UNKNOWN_OUTCOME.to_owned(),
                is_error: true,
            });
            self.messages.push(Message::ToolResult {
                call: id,
                parts: vec![Part::Text { text: outcome.text }],
                is_error: outcome.is_error,
            });
        }
        self.outcomes.clear();
    }

    fn finish(mut self) -> Vec<Message> {
        self.close_step();
        self.messages
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn entry(seq: u64, kind: &str, payload: Value) -> SnapshotEntry {
        SnapshotEntry {
            seq,
            kind: kind.to_owned(),
            payload,
            timestamp: 1_797_150_709_830,
            run_id: None,
        }
    }

    fn call(id: &str) -> SnapshotEntry {
        entry(
            2,
            "tool_call",
            json!({"toolCallId": id, "toolName": "bash", "args": {"command": "ls"}}),
        )
    }

    fn result(id: &str, text: &str) -> SnapshotEntry {
        entry(
            3,
            "tool_result",
            json!({"toolCallId": id, "result": text, "isError": false}),
        )
    }

    fn roles(messages: &[Message]) -> Vec<&'static str> {
        messages
            .iter()
            .map(|message| match message {
                Message::User { .. } => "user",
                Message::Assistant { .. } => "assistant",
                Message::ToolResult { .. } => "tool",
            })
            .collect()
    }

    #[test]
    fn a_turn_with_a_tool_replays_as_user_assistant_tool_assistant() {
        let messages = rebuild(
            &[
                entry(1, "user_message", json!({"content": "list files"})),
                call("c1"),
                result("c1", "a.txt"),
                entry(4, "assistant_text", json!({"content": "one file"})),
            ],
            "UTC",
        );
        assert_eq!(roles(&messages), ["user", "assistant", "tool", "assistant"]);
        assert_eq!(messages[3].assistant_text(), "one file");
        assert!(
            matches!(&messages[2], Message::ToolResult { call, is_error: false, .. } if call == "c1")
        );
    }

    #[test]
    fn text_before_a_call_shares_its_assistant_message_and_parallel_calls_answer_in_order() {
        let messages = rebuild(
            &[
                entry(1, "user_message", json!({"content": "go"})),
                entry(2, "assistant_text", json!({"content": "looking"})),
                call("a"),
                call("b"),
                result("b", "B"),
                result("a", "A"),
            ],
            "UTC",
        );
        assert_eq!(roles(&messages), ["user", "assistant", "tool", "tool"]);
        assert_eq!(messages[1].tool_calls().len(), 2);
        assert!(matches!(&messages[2], Message::ToolResult { call, .. } if call == "a"));
        assert!(matches!(&messages[3], Message::ToolResult { call, .. } if call == "b"));
    }

    #[test]
    fn a_call_the_run_never_finished_gets_an_unknown_outcome_error() {
        let messages = rebuild(
            &[
                entry(1, "user_message", json!({"content": "go"})),
                call("c1"),
                entry(5, "run_failed", json!({"error": "aborted"})),
                entry(6, "user_message", json!({"content": "again"})),
            ],
            "UTC",
        );
        assert_eq!(roles(&messages), ["user", "assistant", "tool", "user"]);
        assert!(matches!(
            &messages[2],
            Message::ToolResult { is_error: true, .. }
        ));
    }

    #[test]
    fn imported_history_and_the_turn_merge_into_one_user_message() {
        let messages = rebuild(
            &[
                entry(1, "system_note", json!({"content": "background follows"})),
                entry(
                    2,
                    "message",
                    json!({"role": "user", "content": "hi", "author": "Ann"}),
                ),
                entry(
                    3,
                    "user_message",
                    json!({"content": "answer", "author": "Bob"}),
                ),
            ],
            "UTC",
        );
        assert_eq!(roles(&messages), ["user"]);
        let Message::User { parts } = &messages[0] else {
            panic!("a user message");
        };
        let Part::Text { text } = &parts[0] else {
            panic!("text");
        };
        assert!(
            text.starts_with("background follows\n<message sender=\"Ann\""),
            "{text}"
        );
        assert!(
            text.contains("<current-time>") && text.contains("sender=\"Bob\""),
            "{text}"
        );
    }

    #[test]
    fn a_result_without_its_call_is_dropped() {
        let messages = rebuild(
            &[
                result("gone", "late"),
                entry(4, "assistant_text", json!({"content": "hello"})),
            ],
            "UTC",
        );
        assert_eq!(roles(&messages), ["assistant"]);
    }

    #[test]
    fn a_structured_result_is_replayed_as_json_text() {
        let messages = rebuild(
            &[
                entry(1, "user_message", json!({"content": "go"})),
                call("c1"),
                entry(
                    3,
                    "tool_result",
                    json!({"toolCallId": "c1", "result": {"ok": true}, "isError": false}),
                ),
            ],
            "UTC",
        );
        let Message::ToolResult { parts, .. } = &messages[2] else {
            panic!("a tool result");
        };
        assert_eq!(
            parts,
            &[Part::Text {
                text: "{\"ok\":true}".to_owned()
            }]
        );
    }
}
