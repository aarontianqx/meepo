//! The provider-neutral conversation model the journal stores.
//!
//! These are Meepo's own types, never a model library's serialization, so upgrading a model
//! adapter cannot invalidate history.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Provider-specific data that must travel back unchanged: signatures, encrypted reasoning,
/// redacted thinking. It is replayed only to the provider that produced it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Opaque {
    pub provider: String,
    pub kind: String,
    pub data: Value,
}

/// One piece of a message.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Part {
    Text {
        text: String,
    },
    ToolCall {
        id: String,
        name: String,
        args: Value,
        /// Provider data tied to this call (Gemini thought signatures), replayed with it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        opaque: Option<Opaque>,
    },
    Reasoning {
        text: Option<String>,
        opaque: Option<Opaque>,
    },
    /// A picture the model can look at; only user messages carry one.
    Image {
        mime: String,
        /// Base64 of the encoded image.
        data: String,
    },
}

/// What an image costs the context, whatever its size: a downscaled image is billed by tile, and
/// a fixed figure keeps compaction decisions stable.
const IMAGE_TOKENS: u64 = 1_200;

/// A picture for a user message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    pub mime: String,
    /// Base64 of the encoded image.
    pub data: String,
}

/// One message of the conversation sent to the model.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "snake_case")]
pub enum Message {
    User {
        parts: Vec<Part>,
    },
    Assistant {
        parts: Vec<Part>,
        origin: String,
    },
    ToolResult {
        call: String,
        parts: Vec<Part>,
        is_error: bool,
    },
}

impl Message {
    /// A user message holding one text part.
    pub fn user_text(text: &str) -> Message {
        Message::User {
            parts: vec![Part::Text {
                text: text.to_owned(),
            }],
        }
    }

    /// A user message holding a text part and then one part per image.
    pub fn user_with_images(text: &str, images: Vec<Image>) -> Message {
        let mut parts = vec![Part::Text {
            text: text.to_owned(),
        }];
        parts.extend(
            images
                .into_iter()
                .map(|Image { mime, data }| Part::Image { mime, data }),
        );
        Message::User { parts }
    }

    /// The text parts of an assistant message joined together; empty for other messages.
    pub fn assistant_text(&self) -> String {
        match self {
            Message::Assistant { parts, .. } => parts
                .iter()
                .filter_map(|part| match part {
                    Part::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n"),
            _ => String::new(),
        }
    }

    /// The tool calls an assistant message asks for, in order; empty for other messages.
    pub fn tool_calls(&self) -> Vec<(&str, &str, &Value)> {
        match self {
            Message::Assistant { parts, .. } => parts
                .iter()
                .filter_map(|part| match part {
                    Part::ToolCall { id, name, args, .. } => {
                        Some((id.as_str(), name.as_str(), args))
                    }
                    _ => None,
                })
                .collect(),
            _ => vec![],
        }
    }

    /// Estimate prose by bytes. Numeric logs and non-ASCII text often pack much less densely.
    pub fn approx_tokens(&self) -> u64 {
        let parts = match self {
            Message::User { parts }
            | Message::Assistant { parts, .. }
            | Message::ToolResult { parts, .. } => parts,
        };
        let bytes: usize = parts
            .iter()
            .map(|part| match part {
                Part::Text { text } => weighted_bytes(text),
                Part::ToolCall { args, .. } => weighted_bytes(&args.to_string()),
                Part::Reasoning { text, .. } => text.as_deref().map_or(0, weighted_bytes),
                Part::Image { .. } => 0,
            })
            .sum();
        let images = parts
            .iter()
            .filter(|part| matches!(part, Part::Image { .. }))
            .count() as u64;
        bytes.div_ceil(4) as u64 + images * IMAGE_TOKENS
    }
}

// Digit runs are commonly split every three digits. Count their line breaks separately.
// Taking the maximum keeps ordinary prose and identifiers on the byte estimate.
fn weighted_bytes(text: &str) -> usize {
    let mut digits = 0usize;
    let mut tokens = 0;
    for ch in text.chars() {
        if ch.is_ascii_digit() {
            if digits.is_multiple_of(3) {
                tokens += 1
            }
            digits += 1;
        } else {
            digits = 0;
            if ch == '\n' || !ch.is_ascii() {
                tokens += 1
            }
        }
    }
    text.len().max(tokens * 4)
}

#[test]
fn dense_numbered_output_counts_line_breaks_and_digit_groups() {
    let log = "4096\n".repeat(2000);
    assert_eq!(Message::user_text(&log).approx_tokens(), 6000);
}
