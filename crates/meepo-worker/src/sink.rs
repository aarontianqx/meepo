//! Maps what the agent loop announces onto canonical run events.

use std::sync::Arc;

use async_trait::async_trait;
use meepo_agent::{AgentEvent, EventSink, Message, Part};
use meepo_protocol::events::CanonicalEvent;
use meepo_protocol::limits::TOOL_PAYLOAD_BYTES;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::run_channel::RunChannel;

/// Makes each announced message durable on the server before the loop goes on.
pub struct ChannelSink {
    pub channel: Arc<RunChannel>,
    /// Cancelled when the server stops accepting this run's events.
    pub cancel: CancellationToken,
}

#[async_trait]
impl EventSink for ChannelSink {
    async fn emit(&mut self, event: AgentEvent) {
        match event {
            AgentEvent::TextDelta(text) => {
                self.channel.delta(text);
                return;
            }
            // Reasoning stays on the worker until the console shows it (a later slice).
            AgentEvent::ReasoningDelta(_) => return,
            _ => {}
        }
        let events = canonical(event);
        if events.is_empty() {
            return;
        }
        if let Err(failure) = self.channel.append(events).await {
            tracing::warn!(
                ?failure,
                "events could not be made durable; stopping the run"
            );
            self.cancel.cancel();
        }
    }
}

fn canonical(event: AgentEvent) -> Vec<CanonicalEvent> {
    match event {
        AgentEvent::Assistant { message, .. } => assistant_events(message),
        AgentEvent::ToolResult {
            message:
                Message::ToolResult {
                    call,
                    parts,
                    is_error,
                },
            ..
        } => vec![CanonicalEvent::ToolResult {
            tool_call_id: call,
            result: Value::String(joined_text(&parts)),
            is_error,
        }],
        AgentEvent::Compacted { note, .. } => vec![CanonicalEvent::ContextNote {
            content: message_text(&note),
        }],
        AgentEvent::ToolResult { .. }
        | AgentEvent::TextDelta(_)
        | AgentEvent::ReasoningDelta(_)
        | AgentEvent::Retried => vec![],
    }
}

// Reasoning parts stay worker-local until the console shows them (a later slice).
fn assistant_events(message: Message) -> Vec<CanonicalEvent> {
    let Message::Assistant { parts, .. } = message else {
        return vec![];
    };
    parts
        .into_iter()
        .filter_map(|part| match part {
            Part::Text { text } => Some(CanonicalEvent::AssistantText { content: text }),
            Part::ToolCall { id, name, args, .. } => Some(CanonicalEvent::ToolCall {
                tool_call_id: id,
                tool_name: name,
                args: bounded_args(args),
            }),
            Part::Reasoning { .. } | Part::Image { .. } => None,
        })
        .collect()
}

/// Arguments over the payload bound become a marker with a head and tail preview. The model's
/// journal keeps the originals; only the event, which the console reads, is shortened. Without
/// this, one `write` of a large file would exceed the event batch limit and stop the run.
fn bounded_args(args: Value) -> Value {
    let json = args.to_string();
    if json.len() <= TOOL_PAYLOAD_BYTES {
        return args;
    }
    // Escaping inside the preview string can grow it up to six times.
    let half = (TOOL_PAYLOAD_BYTES - 256) / 12;
    let head = &json[..floor_boundary(&json, half)];
    let tail = &json[ceil_boundary(&json, json.len() - half)..];
    serde_json::json!({
        "truncated": true,
        "originalBytes": json.len(),
        "preview": format!("{head}\n[truncated]\n{tail}"),
    })
}

fn floor_boundary(text: &str, mut at: usize) -> usize {
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}

fn ceil_boundary(text: &str, mut at: usize) -> usize {
    while !text.is_char_boundary(at) {
        at += 1;
    }
    at
}

fn message_text(message: &Message) -> String {
    match message {
        Message::User { parts }
        | Message::Assistant { parts, .. }
        | Message::ToolResult { parts, .. } => joined_text(parts),
    }
}

fn joined_text(parts: &[Part]) -> String {
    parts
        .iter()
        .filter_map(|part| match part {
            Part::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn small_arguments_pass_unchanged() {
        let args = json!({ "path": "a.txt", "content": "hello" });
        assert_eq!(bounded_args(args.clone()), args);
    }

    #[test]
    fn large_arguments_become_a_marker_that_fits_the_bound() {
        // Multi-byte text and quotes: the preview must stay on character boundaries and its
        // escaped form must still fit.
        let content = "\"é\u{4e2d}\n".repeat(60_000);
        let bounded = bounded_args(json!({ "path": "big.txt", "content": content }));
        assert_eq!(bounded["truncated"], json!(true));
        assert!(bounded["originalBytes"].as_u64().unwrap() > TOOL_PAYLOAD_BYTES as u64);
        assert!(bounded.to_string().len() <= TOOL_PAYLOAD_BYTES);
    }
}
