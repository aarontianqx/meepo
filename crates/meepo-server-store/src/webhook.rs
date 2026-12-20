//! The space's webhook token.

use async_trait::async_trait;
use meepo_core::DomainError;
use meepo_server_domain::WebhookStore;
use rusqlite::{OptionalExtension, params};

use crate::rows::load_space;
use crate::store::SqliteStore;

#[async_trait]
impl WebhookStore for SqliteStore {
    async fn set_webhook_token(
        &self,
        space_id: &str,
        token_hash: &str,
        now: i64,
    ) -> Result<(), DomainError> {
        let (space_id, token_hash) = (space_id.to_owned(), token_hash.to_owned());
        self.write(move |tx| {
            load_space(tx, &space_id)?;
            tx.execute(
                "INSERT INTO webhook_tokens (space_id, token_hash, created_at) VALUES (?1, ?2, ?3) \
                 ON CONFLICT(space_id) DO UPDATE SET token_hash = ?2, created_at = ?3, search_grant=NULL",
                params![space_id, token_hash, now],
            )?;
            Ok(())
        })
        .await
    }

    async fn delete_webhook_token(&self, space_id: &str) -> Result<bool, DomainError> {
        let space_id = space_id.to_owned();
        self.write(move |tx| {
            load_space(tx, &space_id)?;
            let removed = tx.execute(
                "DELETE FROM webhook_tokens WHERE space_id = ?1",
                [&space_id],
            )?;
            Ok(removed > 0)
        })
        .await
    }

    async fn webhook_token_hash(&self, space_id: &str) -> Result<Option<String>, DomainError> {
        let space_id = space_id.to_owned();
        self.read(move |conn| {
            Ok(conn
                .query_row(
                    "SELECT token_hash FROM webhook_tokens WHERE space_id = ?1",
                    [&space_id],
                    |row| row.get(0),
                )
                .optional()?)
        })
        .await
    }
}
