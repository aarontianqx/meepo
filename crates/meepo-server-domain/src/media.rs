//! Resolve references under the live lease without exposing channel credentials.
use std::sync::Arc;

use meepo_core::{Clock, DomainError};

use crate::platform::{Media, Platforms};
use crate::ports::WorkerStore;

/// What a worker presents to download an attachment.
pub struct MediaRequest<'a> {
    pub token_hash: &'a str,
    pub worker_id: &'a str,
    pub run_id: &'a str,
    pub dispatch_epoch: u32,
    pub reference: &'a str,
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

    pub async fn fetch(&self, request: MediaRequest<'_>) -> Result<Media, DomainError> {
        if !self
            .store
            .token_is_valid(request.token_hash, request.worker_id, self.clock.now_ms())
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
        let (channel_id, attachment) = self
            .store
            .run_attachment(request.run_id, request.reference)
            .await?
            .ok_or_else(|| DomainError::NotFound("attachment of this session".to_owned()))?;
        self.platforms
            .get(&channel_id)?
            .read_media(&attachment)
            .await
    }
}
