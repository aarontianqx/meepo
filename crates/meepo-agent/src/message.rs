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
    /// Worker-only journal payload. Only text goes to the model. State is an
    /// opaque delivery checkpoint, never interpreted from model or user text.
    Local {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        state: Option<Value>,
    },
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

/// Conservative fallback for missing or unreadable dimensions.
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
    pub(crate) fn state(&self) -> Option<&Value> {
        let (Self::User { parts } | Self::ToolResult { parts, .. }) = self else {
            return None;
        };
        parts.iter().rev().find_map(|p| match p {
            Part::Local { state, .. } => state.as_ref(),
            _ => None,
        })
    }

    pub(crate) fn local(&mut self, text: String, state: Option<Value>) {
        if (!text.is_empty() || state.is_some())
            && let Self::User { parts } | Self::ToolResult { parts, .. } = self
        {
            parts.push(Part::Local { text, state });
        }
    }

    pub(crate) fn retire_updates(mut self) -> Self {
        if let Self::User { parts } | Self::ToolResult { parts, .. } = &mut self {
            parts.retain(|p| !matches!(p, Part::Local { .. }));
        }
        self
    }

    pub(crate) fn for_model(mut self) -> Self {
        if let Self::User { parts } | Self::ToolResult { parts, .. } = &mut self {
            let mut extra = String::new();
            parts.retain(|p| match p {
                Part::Local { text, .. } => {
                    if !text.is_empty() {
                        extra.push_str("\n\n");
                        extra.push_str(text);
                    }
                    false
                }
                _ => true,
            });
            if let Some(Part::Text { text }) = parts.first_mut() {
                text.push_str(&extra);
            }
        }
        self
    }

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
                Part::Text { text } | Part::Local { text, .. } => weighted_bytes(text),
                Part::ToolCall { args, .. } => weighted_bytes(&args.to_string()),
                Part::Reasoning { text, .. } => text.as_deref().map_or(0, weighted_bytes),
                Part::Image { .. } => 0,
            })
            .sum();
        let images: u64 = parts
            .iter()
            .map(|p| match p {
                Part::Image { data, .. } => image_cost(data),
                _ => 0,
            })
            .sum();
        bytes.div_ceil(4) as u64 + images
    }
}

fn image_cost(data: &str) -> u64 {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let header = &data.as_bytes()[..data.len().min(16384)];
    let dims = STANDARD.decode(header).ok().and_then(|b| {
        image::ImageReader::new(std::io::Cursor::new(b))
            .with_guessed_format()
            .ok()?
            .into_dimensions()
            .ok()
    });
    match dims {
        Some((w, h)) if w > 0 && h > 0 => {
            (u64::from(w).div_ceil(32) * u64::from(h).div_ceil(32) + 32).clamp(128, 8192)
        }
        _ => IMAGE_TOKENS,
    }
}

pub(crate) fn weighted_bytes(text: &str) -> usize {
    let mut digits = 0usize;
    let mut weight = 0;
    for ch in text.chars() {
        if ch.is_ascii_digit() {
            if digits.is_multiple_of(3) {
                weight += 4
            }
            digits += 1;
        } else {
            digits = 0;
            weight += match ch {
                '\n' | '\t' => 4,
                c if !c.is_ascii() => 4,
                c if c.is_ascii_punctuation() => 2,
                _ => 1,
            };
        }
    }
    text.len().max(weight)
}

#[test]
fn dense_numbered_output_counts_line_breaks_and_digit_groups() {
    let log = "4096\n".repeat(2000);
    assert_eq!(Message::user_text(&log).approx_tokens(), 6000);
}
