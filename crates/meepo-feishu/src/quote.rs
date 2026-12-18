//! A reply to an earlier message carries that message with it: the agent reads what the person
//! answered to, and sees the attachments of the quoted message too.

use meepo_core::{QuotedMessage, format_quoted_message};
use meepo_protocol::dispatch::Attachment;
use meepo_server_domain::{Channel, InboundMessage, shorten};

use crate::history::ChatHistory;

/// The longest quoted body, in characters.
const QUOTED_BODY_CHARS: usize = 12_000;
const MAX_QUOTED_ATTACHMENTS: usize = 4;

/// A message's text and attachments with its quote folded in.
pub struct Folded {
    pub text: String,
    pub attachments: Vec<Attachment>,
}

impl ChatHistory {
    /// Folds the quoted message into the turn. A quote that cannot be read, or that lives in
    /// another chat, leaves the message as it is.
    pub async fn fold_quote(&self, channel: &Channel, message: &InboundMessage) -> Folded {
        let plain = Folded {
            text: message.text.clone(),
            attachments: message.attachments.clone(),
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
        let (body, quoted_attachments) = parent.read();
        let quoted = QuotedMessage {
            sender: author.name,
            body: shorten(body.trim(), QUOTED_BODY_CHARS),
        };
        let mut text = format_quoted_message(&quoted, &message.text);
        let mut attachments = message.attachments.clone();
        let left_out = quoted_attachments
            .len()
            .saturating_sub(MAX_QUOTED_ATTACHMENTS);
        attachments.extend(quoted_attachments.into_iter().take(MAX_QUOTED_ATTACHMENTS));
        if left_out > 0 {
            text.push_str(&format!("\n（被引用的消息另有 {left_out} 个附件未附上）"));
        }
        Folded { text, attachments }
    }
}
