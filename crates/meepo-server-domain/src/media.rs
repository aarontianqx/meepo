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

    async fn authorize(
        &self,
        token_hash: &str,
        worker_id: &str,
        run_id: &str,
        epoch: u32,
    ) -> Result<(), DomainError> {
        if !self
            .store
            .token_is_valid(token_hash, worker_id, self.clock.now_ms())
            .await?
        {
            return Err(DomainError::Unauthorized("invalid worker token".to_owned()));
        }
        self.store
            .run_gate(worker_id, run_id, epoch, self.clock.now_ms())
            .await
    }

    pub async fn list(
        &self,
        token_hash: &str,
        params: meepo_protocol::dispatch::MediaListParams,
    ) -> Result<meepo_protocol::dispatch::AttachmentPage, DomainError> {
        if params
            .message_id
            .as_ref()
            .is_some_and(|id| id.is_empty() || id.len() > 256)
        {
            return Err(DomainError::Validation("Invalid message id".into()));
        }
        self.authorize(
            token_hash,
            &params.worker_id,
            &params.run_id,
            params.dispatch_epoch,
        )
        .await?;
        self.store
            .list_attachments(&params.run_id, params.message_id, params.offset)
            .await
    }

    pub async fn fetch(&self, request: MediaRequest<'_>) -> Result<Media, DomainError> {
        self.authorize(
            request.token_hash,
            request.worker_id,
            request.run_id,
            request.dispatch_epoch,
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
