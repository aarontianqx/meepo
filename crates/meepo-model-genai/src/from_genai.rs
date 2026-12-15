//! genai's final stream event, turned into Meepo's `Done`.

use genai::chat::{ContentPart, StopReason, StreamEnd, Usage as GenaiUsage};
use meepo_agent::{Message, ModelEvent, Opaque, Part, Stop, Usage};
use serde_json::{Value, json};

use crate::client::Protocol;

/// Opaque kinds this crate writes and `to_genai` reads back.
pub const THOUGHT_SIGNATURE: &str = "thought_signature";
pub const CUSTOM_BLOCK: &str = "custom_block";
pub const TOOL_CALL_DATA: &str = "tool_call";

/// Gemini's stand-in id for a call that came without one repeats across turns; ids that start
/// like this are replaced by our own.
const SYNTHETIC_CALL_PREFIX: &str = "call#";

/// The `Done` event for a finished stream.
pub fn completed(protocol: Protocol, end: StreamEnd) -> ModelEvent {
    let usage = end
        .captured_usage
        .as_ref()
        .map(usage_of)
        .unwrap_or_default();
    let stop = match end.captured_stop_reason {
        Some(StopReason::MaxTokens(_)) => Stop::MaxTokens,
        _ => Stop::End,
    };
    ModelEvent::Done {
        message: Message::Assistant {
            parts: parts_of(protocol, end),
            origin: protocol.name().to_owned(),
        },
        usage,
        stop,
    }
}

/// Keeps genai's own order: signed reasoning blocks first, then text, then tool calls.
fn parts_of(protocol: Protocol, end: StreamEnd) -> Vec<Part> {
    let mut parts = vec![];
    let mut signature: Option<String> = None;
    let mut saw_reasoning_text = false;
    let content = end
        .captured_content
        .map(|c| c.into_parts())
        .unwrap_or_default();
    for part in content {
        match part {
            ContentPart::ThoughtSignature(next) => {
                flush_signature(protocol, &mut signature, &mut parts);
                signature = Some(next);
            }
            ContentPart::ReasoningContent(text) => {
                saw_reasoning_text = true;
                parts.push(Part::Reasoning {
                    text: Some(text),
                    opaque: signature.take().map(|s| signature_block(protocol, s)),
                });
            }
            ContentPart::Custom(custom) => {
                flush_signature(protocol, &mut signature, &mut parts);
                parts.push(Part::Reasoning {
                    text: None,
                    opaque: Some(Opaque {
                        provider: protocol.name().to_owned(),
                        kind: CUSTOM_BLOCK.to_owned(),
                        data: serde_json::to_value(&custom).unwrap_or(Value::Null),
                    }),
                });
            }
            ContentPart::Text(text) => {
                flush_signature(protocol, &mut signature, &mut parts);
                parts.push(Part::Text { text });
            }
            ContentPart::ToolCall(call) => {
                flush_signature(protocol, &mut signature, &mut parts);
                parts.push(tool_call_part(protocol, call));
            }
            ContentPart::Binary(_) | ContentPart::ToolResponse(_) => {}
        }
    }
    flush_signature(protocol, &mut signature, &mut parts);
    // OpenAI-compatible services put their reasoning only here, never in the content parts; a
    // reasoning text that is not stored would not be sent back with the next request.
    if !saw_reasoning_text && let Some(text) = end.captured_reasoning_content {
        parts.insert(
            0,
            Part::Reasoning {
                text: Some(text),
                opaque: None,
            },
        );
    }
    parts
}

fn flush_signature(protocol: Protocol, pending: &mut Option<String>, parts: &mut Vec<Part>) {
    if let Some(signature) = pending.take() {
        parts.push(Part::Reasoning {
            text: None,
            opaque: Some(signature_block(protocol, signature)),
        });
    }
}

fn signature_block(protocol: Protocol, signature: String) -> Opaque {
    Opaque {
        provider: protocol.name().to_owned(),
        kind: THOUGHT_SIGNATURE.to_owned(),
        data: Value::String(signature),
    }
}

fn tool_call_part(protocol: Protocol, call: genai::chat::ToolCall) -> Part {
    let synthetic = call.call_id.is_empty() || call.call_id.starts_with(SYNTHETIC_CALL_PREFIX);
    let id = if synthetic {
        meepo_core::new_id("call")
    } else {
        call.call_id.clone()
    };
    // Whatever the provider will want back with this call, in its own words.
    let provider_id = (id != call.call_id).then_some(call.call_id);
    let opaque = (provider_id.is_some() || call.thought_signatures.is_some()).then(|| Opaque {
        provider: protocol.name().to_owned(),
        kind: TOOL_CALL_DATA.to_owned(),
        data: json!({
            "providerCallId": provider_id,
            "thoughtSignatures": call.thought_signatures,
        }),
    });
    Part::ToolCall {
        id,
        name: call.fn_name,
        args: call.fn_arguments,
        opaque,
    }
}

/// genai counts cached tokens inside the prompt total; Meepo counts the three kinds apart.
fn usage_of(usage: &GenaiUsage) -> Usage {
    let count = |value: Option<i32>| u64::try_from(value.unwrap_or(0)).unwrap_or(0);
    let prompt = usage.prompt_tokens_details.as_ref();
    let cache_read = count(prompt.and_then(|d| d.cached_tokens));
    let cache_write = count(prompt.and_then(|d| d.cache_creation_tokens));
    Usage {
        input: count(usage.prompt_tokens).saturating_sub(cache_read + cache_write),
        cache_read,
        cache_write,
        output: count(usage.completion_tokens),
        reasoning: count(
            usage
                .completion_tokens_details
                .as_ref()
                .and_then(|d| d.reasoning_tokens),
        ),
    }
}
