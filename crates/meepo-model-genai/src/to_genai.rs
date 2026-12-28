//! Meepo's conversation, turned into a genai chat request.

use std::collections::HashMap;

use genai::chat::{
    ChatMessage, ChatRequest, ContentPart, MessageContent, Tool, ToolCall, ToolResponse,
};
use meepo_agent::{Message, ModelRequest, Opaque, Part};
use serde_json::Value;

use crate::client::Protocol;
use crate::from_genai::{CUSTOM_BLOCK, THOUGHT_SIGNATURE, TOOL_CALL_DATA};

/// The request for `protocol`. Reasoning that another protocol produced is left out: its
/// signatures mean nothing here, and a provider rejects a signature it did not issue.
pub fn chat_request(protocol: Protocol, request: ModelRequest) -> ChatRequest {
    let tools: Vec<Tool> = request
        .tools
        .into_iter()
        .map(|tool| {
            Tool::new(tool.name)
                .with_description(tool.description)
                .with_schema(tool.parameters)
        })
        .collect();
    let mut calls = CallBook::default();
    let messages = request
        .messages
        .into_iter()
        .map(|message| chat_message(protocol, message, &mut calls))
        .collect::<Vec<_>>();
    ChatRequest::new(messages)
        .with_system(request.system)
        .with_tools(tools)
}

/// What an assistant message called, so the results that answer it can name the call as the
/// provider knows it.
#[derive(Default)]
struct CallBook {
    by_id: HashMap<String, (String, String)>,
}

fn chat_message(protocol: Protocol, message: Message, calls: &mut CallBook) -> ChatMessage {
    match message {
        Message::User { parts } => ChatMessage::user(user_content(parts)),
        Message::Assistant { parts, origin } => {
            let same_origin = origin == protocol.name();
            let parts: Vec<ContentPart> = parts
                .into_iter()
                .flat_map(|part| assistant_part(protocol, part, same_origin, calls))
                .collect();
            ChatMessage::assistant(MessageContent::from_parts(parts))
        }
        Message::ToolResult {
            call,
            parts,
            is_error,
            ..
        } => {
            let (provider_id, name) = calls
                .by_id
                .get(&call)
                .cloned()
                .unwrap_or_else(|| (call.clone(), String::new()));
            let mut content = texts(parts).join("\n");
            if is_error {
                // The generic ToolResponse has no status field. Only the Anthropic
                // adapter accepts a custom tool-result block in the tool role.
                if matches!(protocol, Protocol::Anthropic) {
                    return ChatMessage::tool(MessageContent::from_parts(vec![
                        ContentPart::Custom(genai::chat::CustomPart {
                            model_iden: None,
                            data: serde_json::json!({
                                "type":"tool_result", "tool_use_id":provider_id,
                                "is_error":true, "content":content
                            }),
                        }),
                    ]));
                }
                content.insert_str(0, "[Tool error]\n");
            }
            let mut response = ToolResponse::new(provider_id, content);
            if !name.is_empty() {
                response = response.with_fn_name(name);
            }
            ChatMessage::from(response)
        }
    }
}

fn assistant_part(
    protocol: Protocol,
    part: Part,
    same_origin: bool,
    calls: &mut CallBook,
) -> Vec<ContentPart> {
    match part {
        Part::Text { text } => vec![ContentPart::Text(text)],
        // Models do not produce images; only user messages carry them.
        Part::Image { .. } | Part::Local { .. } => vec![],
        Part::Reasoning { .. } if !same_origin => vec![],
        Part::Reasoning { text, opaque } => {
            let mut parts = vec![];
            match opaque.filter(|o| o.provider == protocol.name()) {
                Some(Opaque { kind, data, .. }) if kind == THOUGHT_SIGNATURE => {
                    parts.extend(
                        data.as_str()
                            .map(|s| ContentPart::ThoughtSignature(s.to_owned())),
                    );
                }
                Some(Opaque { kind, data, .. }) if kind == CUSTOM_BLOCK => {
                    if let Ok(custom) = serde_json::from_value(data) {
                        parts.push(ContentPart::Custom(custom));
                    }
                }
                _ => {}
            }
            parts.extend(text.map(ContentPart::ReasoningContent));
            parts
        }
        Part::ToolCall {
            id,
            name,
            args,
            opaque,
        } => {
            let data = opaque
                .filter(|o| {
                    same_origin && o.provider == protocol.name() && o.kind == TOOL_CALL_DATA
                })
                .map(|o| o.data);
            let provider_id = data
                .as_ref()
                .and_then(|d| d["providerCallId"].as_str())
                .map_or_else(|| id.clone(), str::to_owned);
            let thought_signatures = data
                .as_ref()
                .and_then(|d| d["thoughtSignatures"].as_array())
                .map(|list| {
                    list.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                });
            calls.by_id.insert(id, (provider_id.clone(), name.clone()));
            vec![ContentPart::ToolCall(ToolCall {
                call_id: provider_id,
                fn_name: name,
                fn_arguments: args,
                thought_signatures,
            })]
        }
    }
}

fn texts(parts: Vec<Part>) -> Vec<String> {
    parts
        .into_iter()
        .filter_map(|part| match part {
            Part::Text { text } => Some(text),
            _ => None,
        })
        .collect()
}

/// A user message: its text and its images, in order.
fn user_content(parts: Vec<Part>) -> MessageContent {
    let parts: Vec<ContentPart> = parts
        .into_iter()
        .filter_map(|part| match part {
            Part::Text { text } => Some(ContentPart::Text(text)),
            Part::Image { mime, data } => Some(ContentPart::from_binary_base64(mime, data, None)),
            Part::Local { .. } | Part::ToolCall { .. } | Part::Reasoning { .. } => None,
        })
        .collect();
    MessageContent::from_parts(parts)
}
