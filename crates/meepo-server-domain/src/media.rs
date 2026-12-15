//! Images of chat messages for the workers whose turns carry them. The platform's credentials
//! stay on the server: a worker names the image, the server fetches it.

use std::sync::Arc;

use meepo_core::{Clock, DomainError};
use meepo_protocol::dispatch::ImageReference;

use crate::platform::{Media, Platforms};
use crate::ports::WorkerStore;

/// What a worker presents to download an image.
pub struct MediaRequest<'a> {
    pub token_hash: &'a str,
    pub worker_id: &'a str,
    pub run_id: &'a str,
    pub dispatch_epoch: u32,
    pub image: &'a ImageReference,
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

    /// Serves an image to the worker that holds the run, and only an image the run's own turn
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
            .run_image_channel(
                request.run_id,
                &request.image.message_id,
                &request.image.file_key,
            )
            .await?
            .ok_or_else(|| DomainError::NotFound("image of this run".to_owned()))?;
        self.platforms
            .get(&channel_id)?
            .read_media(request.image)
            .await
    }
}
