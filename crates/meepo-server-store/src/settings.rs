//! Global settings.

use crate::db::{OptionalExtension, params};
use async_trait::async_trait;
use meepo_core::DomainError;
use meepo_server_domain::SettingsStore;

use crate::store::PgStore;

const GLOBAL_INSTRUCTIONS: &str = "global_instructions";

#[async_trait]
impl SettingsStore for PgStore {
    async fn global_instructions(&self) -> Result<String, DomainError> {
        self.read(|conn| {
            Box::pin(async move {
                Ok(conn
                    .one(
                        "SELECT value FROM settings WHERE key = $1",
                        params![GLOBAL_INSTRUCTIONS],
                        |row| row.get(0),
                    )
                    .await
                    .optional()?
                    .unwrap_or_default())
            })
        })
        .await
    }

    async fn set_global_instructions(&self, text: &str) -> Result<String, DomainError> {
        let text = text.trim().to_owned();
        self.write(move |tx| {
            Box::pin(async move {
                if text.is_empty() {
                    tx.execute(
                        "DELETE FROM settings WHERE key = $1",
                        params![GLOBAL_INSTRUCTIONS],
                    )
                    .await?;
                } else {
                    tx.execute(
                        "INSERT INTO settings (key, value) VALUES ($1, $2)
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                        params![GLOBAL_INSTRUCTIONS, text],
                    )
                    .await?;
                }
                Ok(text)
            })
        })
        .await
    }
}
