//! Maps what the agent loop announces onto canonical run events.

use std::sync::Arc;

use async_trait::async_trait;
use meepo_agent::Usage;
use meepo_agent::{AgentEvent, EventSink, Message, Part};
use meepo_protocol::events::{Activity, CanonicalEvent, Measurement};
use std::time::Instant;

pub fn metric(activity: Activity, usage: Usage, elapsed_ms: u64) -> CanonicalEvent {
    CanonicalEvent::RunMetric {
        activity,
        measurement: Measurement {
            input: usage.input,
            output: usage.output,
            cache_read: usage.cache_read,
            cache_write: usage.cache_write,
            elapsed_ms,
            ..Default::default()
        },
    }
}

use meepo_protocol::delta::DeltaChannel;
use meepo_protocol::limits::TOOL_PAYLOAD_BYTES;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::run_channel::RunChannel;

/// Makes each announced message durable on the server before the loop goes on.
pub struct ChannelSink {
    pub processes: meepo_tools::processes::Scope,
    pub stats: Arc<std::sync::Mutex<Option<meepo_protocol::events::PromptStats>>>,
    pub interactive: bool,
    pub generating: bool,
    pub pending: Option<CanonicalEvent>,
    pub started: Instant,
    pub channel: Arc<RunChannel>,
    /// Cancelled when the server stops accepting this run's events.
    pub cancel: CancellationToken,
}

#[async_trait]
impl EventSink for ChannelSink {
    async fn take_input(&mut self, finishing: bool) -> Vec<String> {
        if !self.interactive {
            return vec![];
        }
        let mut input = tokio::select! {
            ()=self.cancel.cancelled()=>vec![],
            result=self.channel.take_input(finishing)=>result.unwrap_or_else(|_|{self.cancel.cancel();vec![]})
        };
        input.extend(self.processes.take_notices());
        input
    }

    async fn emit(&mut self, event: AgentEvent) {
        match event {
            AgentEvent::TextDelta(text) => {
                self.channel.delta(DeltaChannel::Text { text });
                return;
            }
            AgentEvent::ReasoningDelta(_) => {
                // One status transition per model step, regardless of token count.
                if !self.generating {
                    self.generating = true;
                    self.channel.delta(DeltaChannel::Generating);
                }
                return;
            }
            AgentEvent::Measured { .. } => self.generating = false,
            _ => {}
        }
        let measured = matches!(event, AgentEvent::Measured { .. });
        let mut events = canonical(event);
        for event in &mut events {
            if let CanonicalEvent::RunMetric { measurement, .. } = event {
                if measured || measurement.after.is_some() {
                    measurement.prompt = self
                        .stats
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .take();
                }
                measurement.elapsed_ms = self.started.elapsed().as_millis() as u64;
            }
        }
        // Put usage and the assistant's actions behind a single durability barrier.
        if measured {
            self.pending = events.pop();
            return;
        }
        if let Some(metric) = self.pending.take() {
            events.insert(0, metric)
        }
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

pub(crate) fn canonical(event: AgentEvent) -> Vec<CanonicalEvent> {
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
            result: {
                // The local model sees the original payload (including parseable JSON).
                // Only the canonical transcript needs a placeholder for private content.
                let text = joined_text(&parts);
                if text.is_empty() && parts.iter().any(|p| matches!(p, Part::Local { .. })) {
                    Value::String(
                        if is_error {
                            "Local resource unavailable."
                        } else {
                            "Local content loaded."
                        }
                        .into(),
                    )
                } else {
                    Value::String(text)
                }
            },
            is_error,
        }],
        AgentEvent::Measured {
            estimated,
            window,
            usage,
        } => {
            let mut event = metric(Activity::Model, usage, 0);
            if let CanonicalEvent::RunMetric { measurement, .. } = &mut event {
                measurement.estimated = Some(estimated);
                measurement.window = Some(window);
            }
            vec![event]
        }
        AgentEvent::ContextMeasured {
            before,
            after,
            window,
        } => {
            let mut event = metric(Activity::Context, Usage::default(), 0);
            if let CanonicalEvent::RunMetric { measurement, .. } = &mut event {
                measurement.estimated = Some(before);
                measurement.after = Some(after);
                measurement.window = Some(window);
            }
            vec![event]
        }
        AgentEvent::SummaryRequest { usage, degraded } => {
            let mut event = metric(Activity::SummaryRequest, usage, 0);
            if let CanonicalEvent::RunMetric { measurement, .. } = &mut event {
                measurement.degraded = degraded;
            }
            vec![event]
        }
        AgentEvent::Compacted {
            note,
            window,
            before,
            after,
            degraded,
            ..
        } => {
            let mut event = metric(Activity::Summary, Usage::default(), 0);
            if let CanonicalEvent::RunMetric { measurement, .. } = &mut event {
                measurement.estimated = Some(before);
                measurement.after = Some(after);
                measurement.window = Some(window);
                measurement.degraded = degraded;
            }
            vec![
                event,
                CanonicalEvent::ContextNote {
                    content: message_text(&note),
                },
            ]
        }
        AgentEvent::Retried => vec![metric(Activity::Retry, Usage::default(), 0)],
        AgentEvent::Repeating => vec![metric(Activity::Repeating, Usage::default(), 0)],
        AgentEvent::ToolResult { .. }
        | AgentEvent::TextDelta(_)
        | AgentEvent::ReasoningDelta(_) => vec![],
    }
}

// Reasoning and signatures stay in the private worker journal.
fn assistant_events(message: Message) -> Vec<CanonicalEvent> {
    let Message::Assistant { parts, .. } = message else {
        return vec![];
    };
    parts
        .into_iter()
        .filter_map(|part| match part {
            Part::Local { .. } => None,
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
