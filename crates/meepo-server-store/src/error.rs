//! Errors of the store adapter.

use meepo_core::DomainError;

/// Opening the database failed.
#[derive(Debug, thiserror::Error)]
pub enum OpenError {
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("cannot start the writer thread: {0}")]
    Thread(#[from] std::io::Error),
    #[error("migration failed: {0}")]
    Migration(String),
}

/// A transaction or read did not produce a value. `E` is the caller's own error type.
#[derive(Debug, thiserror::Error)]
pub enum TxError<E: std::error::Error + 'static> {
    /// The closure returned an error; the transaction was rolled back.
    #[error(transparent)]
    Domain(E),
    /// Beginning or committing the transaction failed.
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    /// The closure panicked; the transaction was rolled back and the writer keeps serving.
    #[error("the database job panicked")]
    Panicked,
    /// The writer thread is gone.
    #[error("the database writer is closed")]
    Closed,
}

impl OpenError {
    /// Wraps a failed migration.
    pub(crate) fn from_tx(error: TxError<StoreError>) -> OpenError {
        OpenError::Migration(error.to_string())
    }
}

/// What a transaction body can fail with: a domain decision or a storage fault.
#[derive(Debug, thiserror::Error)]
pub(crate) enum StoreError {
    #[error(transparent)]
    Domain(#[from] DomainError),
    #[error("sqlite: {0}")]
    Sql(#[from] rusqlite::Error),
    #[error("stored json: {0}")]
    Json(#[from] serde_json::Error),
    #[error("credential: {0}")]
    Secret(#[from] crate::secret::SecretError),
}
