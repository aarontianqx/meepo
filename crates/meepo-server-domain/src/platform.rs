//! What the domain asks of a chat platform that is online: the calls that leave the server on
//! the agents' behalf. Channel credentials stay inside the adapter that implements it.

use std::collections::HashMap;
use std::sync::{Arc, PoisonError, RwLock};

use async_trait::async_trait;
use meepo_core::{DomainError, Question};
use meepo_protocol::dispatch::Attachment;
pub use meepo_protocol::limits::MEDIA_MAX_BYTES;

/// Where a plain message is posted: under `anchor_message_id` (in its thread when `in_thread`),
/// or into the chat's main stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PostTarget {
    pub chat_id: String,
    pub anchor_message_id: Option<String>,
    pub in_thread: bool,
}

/// Where a question card is posted: as a reply under the window's anchor message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardTarget {
    pub anchor_message_id: String,
    pub in_thread: bool,
}

/// A question card the platform accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PostedCard {
    pub card_id: String,
    pub message_id: String,
}

pub struct Media {
    pub bytes: futures::stream::BoxStream<'static, Result<Vec<u8>, std::io::Error>>,
    pub mime_type: String,
    pub file_name: Option<String>,
}

pub struct Upload {
    pub kind: meepo_protocol::dispatch::MediaKind,
    pub file_name: String,
    pub bytes: Vec<u8>,
}

#[async_trait]
pub trait ChatPlatform: Send + Sync {
    /// Mint only for the exact configuration approved by the control plane.
    async fn application_token(&self, _app: &str, _secret: &str) -> Result<String, DomainError> {
        Err(DomainError::Unavailable(
            "Application identity unavailable".into(),
        ))
    }
    async fn identity_card(
        &self,
        _window: &crate::access::Window,
        _notice: crate::access::Notice,
        _outcome: tokio::sync::oneshot::Receiver<crate::access::LoginOutcome>,
    ) -> Result<(), DomainError> {
        Err(DomainError::Unavailable(
            "Identity cards unavailable".into(),
        ))
    }
    /// Posts text; `uuid` makes the platform drop a repeated post of the same message. Returns
    /// the platform's id of the message.
    async fn send_text(
        &self,
        target: &PostTarget,
        text: &str,
        uuid: &str,
    ) -> Result<String, DomainError>;

    async fn send_media(
        &self,
        target: &PostTarget,
        upload: Upload,
        uuid: &str,
    ) -> Result<String, DomainError>;

    /// Posts the card of an open question; a repeated `uuid` returns the first message.
    async fn post_question(
        &self,
        target: &CardTarget,
        question: &Question,
        uuid: &str,
    ) -> Result<PostedCard, DomainError>;

    /// Rewrites the question's card to show how the question ended.
    async fn show_question(&self, question: &Question) -> Result<(), DomainError>;

    /// Downloads an attachment of a message, at most [`MEDIA_MAX_BYTES`].
    async fn read_media(&self, attachment: &Attachment) -> Result<Media, DomainError>;
}

/// The platforms online right now, by channel.
#[derive(Default)]
pub struct Platforms {
    online: RwLock<HashMap<String, Arc<dyn ChatPlatform>>>,
}

impl Platforms {
    /// Makes `platform` the channel's connection; it replaces an earlier one.
    pub fn register(&self, channel_id: &str, platform: Arc<dyn ChatPlatform>) {
        self.online
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(channel_id.to_owned(), platform);
    }

    /// Forgets the channel's connection, unless a newer one replaced `platform` meanwhile.
    pub fn unregister(&self, channel_id: &str, platform: &Arc<dyn ChatPlatform>) {
        let mut online = self.online.write().unwrap_or_else(PoisonError::into_inner);
        if online
            .get(channel_id)
            .is_some_and(|current| Arc::ptr_eq(current, platform))
        {
            online.remove(channel_id);
        }
    }

    /// The channel's connection; `Unavailable` while it is not connected.
    pub fn get(&self, channel_id: &str) -> Result<Arc<dyn ChatPlatform>, DomainError> {
        self.online
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(channel_id)
            .cloned()
            .ok_or_else(|| DomainError::Unavailable(format!("channel {channel_id} is not online")))
    }
}
