use meepo_core::DomainError;
#[derive(Debug, thiserror::Error)]
pub enum OpenError {
    #[error("PostgreSQL: {0}")]
    Postgres(#[from] sqlx::Error),
    #[error("database schema is missing, outdated or inaccessible")]
    Schema,
}
#[derive(Debug, thiserror::Error)]
pub(crate) enum StoreError {
    #[error(transparent)]
    Domain(#[from] DomainError),
    #[error("PostgreSQL: {0}")]
    Sql(#[from] sqlx::Error),
    #[error("stored json: {0}")]
    Json(#[from] serde_json::Error),
    #[error("credential: {0}")]
    Secret(#[from] crate::secret::SecretError),
}
