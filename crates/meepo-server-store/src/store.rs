//! The SQLite store: one handle implementing the admin and worker ports.

use std::num::NonZeroUsize;
use std::path::Path;
use std::sync::Arc;

use meepo_core::DomainError;

use crate::db::Db;
use crate::error::{OpenError, StoreError, TxError};
use crate::migrations::migrate;
use crate::secret::SecretKey;

/// The control-plane database.
#[derive(Clone)]
pub struct SqliteStore {
    pub(crate) recovery_ms: i64,
    pub(crate) timeouts: (Option<u32>, u32),
    pub(crate) db: Db,
    /// Seals provider keys before they are written and opens them when a run is dispatched.
    pub(crate) secrets: Arc<SecretKey>,
}

impl SqliteStore {
    pub fn with_recovery(mut self, seconds: u32) -> Self {
        self.recovery_ms = i64::from(seconds) * 1000;
        self
    }
    pub fn with_timeouts(mut self, turn: Option<u32>, ticket: u32) -> Self {
        self.timeouts = (turn, ticket);
        self
    }
    /// Opens the database at `path`, migrating it to the current schema. Provider keys are
    /// encrypted with `secrets`.
    pub async fn open(
        path: &Path,
        readers: NonZeroUsize,
        secrets: SecretKey,
    ) -> Result<SqliteStore, OpenError> {
        let db = Db::open(path, readers)?;
        db.write_unchecked(migrate)
            .await
            .map_err(OpenError::from_tx)?;
        Ok(SqliteStore {
            recovery_ms: 600_000,
            timeouts: (None, 7200),
            db,
            secrets: Arc::new(secrets),
        })
    }

    /// Runs a write transaction and maps its failure onto a domain error.
    pub(crate) async fn write<T: Send + 'static>(
        &self,
        f: impl FnOnce(&rusqlite::Transaction) -> Result<T, StoreError> + Send + 'static,
    ) -> Result<T, DomainError> {
        self.db.write(f).await.map_err(into_domain)
    }

    /// Runs a read on a pooled connection and maps its failure onto a domain error.
    pub(crate) async fn read<T: Send + 'static>(
        &self,
        f: impl FnOnce(&rusqlite::Connection) -> Result<T, StoreError> + Send + 'static,
    ) -> Result<T, DomainError> {
        self.db.read(f).await.map_err(into_domain)
    }
}

fn into_domain(error: TxError<StoreError>) -> DomainError {
    match error {
        TxError::Domain(StoreError::Domain(domain)) => domain,
        other => DomainError::Internal(other.to_string()),
    }
}
