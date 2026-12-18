//! Attachments of chat messages for the workers whose turns carry them. The platform's credentials
//! stay on the server: a worker names the attachment, the server fetches it.

use std::sync::Arc;

use meepo_core::{Clock, DomainError};
use meepo_protocol::dispatch::Attachment;

use crate::platform::{Media, Platforms};
use crate::ports::WorkerStore;

/// What a worker presents to download an attachment.
pub struct MediaRequest<'a> {
    pub token_hash: &'a str,
    pub worker_id: &'a str,
    pub run_id: &'a str,
    pub dispatch_epoch: u32,
    pub attachment: &'a Attachment,
}

pub struct MediaService {
    store: Arc<dyn WorkerStore>,
    platforms: Arc<Platforms>,
    clock: Arc<dyn Clock>,
}

impl MediaService {
    pub fn new(
        store: Arc<dyn WorkerStore>,
        platforms: Arc<Platforms>,
        clock: Arc<dyn Clock>,
    ) -> MediaService {
        MediaService {
            store,
            platforms,
            clock,
        }
    }

    /// Serves an attachment to the worker that holds the run, and only an attachment the run's own turn
    /// carries: a worker cannot read arbitrary messages through the bot's credentials.
    pub async fn fetch(&self, request: MediaRequest<'_>) -> Result<Media, DomainError> {
        if !self
            .store
            .token_is_valid(request.token_hash, request.worker_id)
            .await?
        {
            return Err(DomainError::Unauthorized("invalid worker token".to_owned()));
        }
        self.store
            .run_gate(
                request.worker_id,
                request.run_id,
                request.dispatch_epoch,
                self.clock.now_ms(),
            )
            .await?;
        let channel_id = self
            .store
            .run_attachment_channel(
                request.run_id,
                &request.attachment.message_id,
                &request.attachment.file_key,
                request.attachment.kind,
            )
            .await?
            .ok_or_else(|| DomainError::NotFound("attachment of this run".to_owned()))?;
        self.platforms
            .get(&channel_id)?
            .read_media(request.attachment)
            .await
    }
}
