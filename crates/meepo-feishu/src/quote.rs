//! A reply to an earlier message carries that message with it: the agent reads what the person
//! answered to, and sees the images of the quoted message too.

use meepo_core::{QuotedMessage, format_quoted_message};
use meepo_protocol::dispatch::ImageReference;
use meepo_server_domain::{Channel, InboundMessage, shorten};

use crate::history::ChatHistory;

/// The longest quoted body, in characters.
const QUOTED_BODY_CHARS: usize = 12_000;
/// Images a turn carries; the quoted message's come after the message's own.
const MAX_TURN_IMAGES: usize = 4;

/// A message's text and images with its quote folded in.
pub struct Folded {
    pub text: String,
    pub images: Vec<ImageReference>,
}

impl ChatHistory {
    /// Folds the quoted message into the turn. A quote that cannot be read, or that lives in
    /// another chat, leaves the message as it is.
    pub async fn fold_quote(&self, channel: &Channel, message: &InboundMessage) -> Folded {
        let plain = Folded {
            text: message.text.clone(),
            images: message.images.clone(),
        };
        let Some(parent_id) = &message.parent_id else {
            return plain;
        };
        let parent = match self.api.get_message(parent_id).await {
            Ok(Some(parent)) if !parent.deleted && parent.chat_id == message.chat_id => parent,
            Ok(_) => return plain,
            Err(error) => {
                tracing::warn!(%error, parent_id, "quoted message not read");
                return plain;
            }
        };
        let Some(author) = self.author(channel, &parent.sender).await else {
            return plain;
        };
        let (body, keys) = parent.read();
        let quoted = QuotedMessage {
            sender: author.name,
            body: shorten(body.trim(), QUOTED_BODY_CHARS),
        };
        let mut text = format_quoted_message(&quoted, &message.text);
        let mut images = message.images.clone();
        let mut left_out = 0;
        for file_key in keys {
            if images.len() < MAX_TURN_IMAGES {
                images.push(ImageReference {
                    message_id: parent.message_id.clone(),
                    file_key,
                    mime_type: None,
                    size_bytes: None,
                });
            } else {
                left_out += 1;
            }
        }
        if left_out > 0 {
            text.push_str(&format!("\n（被引用的消息另有 {left_out} 张图片未附上）"));
        }
        Folded { text, images }
    }
}
