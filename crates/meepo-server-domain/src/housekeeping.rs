//! Periodic cleanup of ticket and webhook state that nothing else would ever remove.

use std::sync::Arc;

use meepo_core::{Clock, DomainError};

use crate::ports::Store;

/// How long an `Idempotency-Key` is remembered.
const WEBHOOK_KEY_WINDOW_MS: i64 = 30 * 24 * 60 * 60 * 1000;

pub struct Housekeeping {
    store: Arc<dyn Store>,
    clock: Arc<dyn Clock>,
}

impl Housekeeping {
    pub fn new(store: Arc<dyn Store>, clock: Arc<dyn Clock>) -> Housekeeping {
        Housekeeping { store, clock }
    }

    /// Fails the tickets nobody claimed for a day; how many.
    pub async fn expire_unclaimed_tickets(&self) -> Result<u32, DomainError> {
        self.store
            .expire_unclaimed_tickets(self.clock.now_ms())
            .await
    }

    /// Forgets the webhook idempotency keys older than the dedup window; how many.
    pub async fn forget_old_webhook_keys(&self) -> Result<u32, DomainError> {
        self.store
            .purge_webhook_requests(self.clock.now_ms() - WEBHOOK_KEY_WINDOW_MS)
            .await
    }
}
