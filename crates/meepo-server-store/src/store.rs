//! Serializable control-plane transactions. A retried body has no external effects.
use crate::{
    db::Connection,
    error::{OpenError, StoreError},
    secret::SecretKey,
};
use meepo_core::DomainError;
use sqlx::{PgPool, postgres::PgPoolOptions};
use std::{pin::Pin, sync::Arc, time::Duration};

type Operation<'a, T> = Pin<Box<dyn Future<Output = Result<T, StoreError>> + Send + 'a>>;
#[derive(Clone)]
pub struct PgStore {
    pub(crate) recovery_ms: i64,
    pub(crate) memory_limit: Option<u32>,
    pub(crate) timeouts: (Option<u32>, u32),
    pub(crate) pool: PgPool,
    pub(crate) installed_sources: Arc<tokio::sync::RwLock<std::collections::BTreeSet<String>>>,
    pub(crate) secrets: Arc<SecretKey>,
}
#[async_trait::async_trait]
impl meepo_server_domain::Readiness for PgStore {
    async fn ready(&self) -> bool {
        sqlx::query_scalar(
            "SELECT NOT pg_is_in_recovery() AND current_setting('transaction_read_only') = 'off'
             FROM (SELECT count(*) FROM spaces WHERE false) probe",
        )
        .fetch_one(&self.pool)
        .await
        .unwrap_or(false)
    }
}
impl PgStore {
    pub fn with_memory_limit(mut self, limit: Option<u32>) -> Self {
        self.memory_limit = limit;
        self
    }

    pub fn with_recovery(mut self, seconds: u32) -> Self {
        self.recovery_ms = i64::from(seconds) * 1000;
        self
    }
    pub fn with_timeouts(mut self, turn: Option<u32>, ticket: u32) -> Self {
        self.timeouts = (turn, ticket);
        self
    }
    pub async fn open(url: &str, secrets: SecretKey) -> Result<Self, OpenError> {
        let pool = PgPoolOptions::new()
            .max_connections(16)
            .acquire_timeout(Duration::from_secs(5))
            .connect(url)
            .await?;
        crate::schema::check(&pool).await?;
        Ok(Self {
            pool,
            installed_sources: Default::default(),
            recovery_ms: 600_000,
            memory_limit: None,
            timeouts: (None, 7200),
            secrets: Arc::new(secrets),
        })
    }
    pub(crate) async fn read<T: Send + 'static>(
        &self,
        f: impl for<'a> FnOnce(&'a Connection) -> Operation<'a, T> + Send + 'static,
    ) -> Result<T, DomainError> {
        self.transaction(true, f).await.map_err(report)
    }
    async fn transaction<T: Send>(
        &self,
        read: bool,
        f: impl for<'a> FnOnce(&'a Connection) -> Operation<'a, T> + Send,
    ) -> Result<T, StoreError> {
        let mut tx = self.pool.begin().await?;
        let isolation = if read {
            "SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY"
        } else {
            "SET TRANSACTION ISOLATION LEVEL SERIALIZABLE"
        };
        sqlx::query(isolation).execute(&mut *tx).await?;
        let conn = Connection(tx.into());
        let outcome = f(&conn).await;
        let tx = conn.0.into_inner();
        match outcome {
            Ok(value) => {
                tx.commit().await?;
                Ok(value)
            }
            Err(e) => {
                tx.rollback().await?;
                Err(e)
            }
        }
    }
    pub(crate) async fn write<T: Send + 'static>(
        &self,
        f: impl for<'a> FnOnce(&'a Connection) -> Operation<'a, T> + Send + Clone + 'static,
    ) -> Result<T, DomainError> {
        let db = self.clone();
        // A caller disconnect must not abort an accepted transition halfway through.
        tokio::spawn(async move {
            for attempt in 0..7 {
                match db.transaction(false, f.clone()).await {
                    Err(StoreError::Sql(sqlx::Error::Database(e))) if retryable(e.as_ref()) => {
                        tokio::time::sleep(Duration::from_millis(1 << attempt)).await;
                    }
                    other => return other.map_err(report),
                }
            }
            db.transaction(false, f).await.map_err(report)
        })
        .await
        .map_err(|_| DomainError::Internal("database operation interrupted".into()))?
    }
}
// Concurrent appends can race on the same next sequence or open window before
// PostgreSQL reports a serialization failure. Re-read only those derived keys.
fn retryable(error: &dyn sqlx::error::DatabaseError) -> bool {
    matches!(error.code().as_deref(), Some("40001" | "40P01"))
        || (error.is_unique_violation()
            && matches!(
                error.constraint(),
                Some(
                    "session_events_pkey"
                        | "sessions_window"
                        | "active_session_run"
                        | "ticket_attempt"
                )
            ))
}

fn report(err: StoreError) -> DomainError {
    if let StoreError::Domain(e) = err {
        return e;
    }
    if let StoreError::Sql(sqlx::Error::Database(ref e)) = err {
        if e.is_unique_violation() {
            return DomainError::Conflict("A conflicting record already exists".into());
        }
        tracing::error!(code = ?e.code(), constraint = ?e.constraint(), "database statement failed");
    } else {
        tracing::error!(error = %err, "database operation failed");
    }
    DomainError::Internal("database operation failed".into())
}
