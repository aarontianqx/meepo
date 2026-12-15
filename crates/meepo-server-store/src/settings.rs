//! Global settings.

use async_trait::async_trait;
use meepo_core::DomainError;
use meepo_server_domain::SettingsStore;
use rusqlite::{OptionalExtension, params};

use crate::store::SqliteStore;

const GLOBAL_INSTRUCTIONS: &str = "global_instructions";

#[async_trait]
impl SettingsStore for SqliteStore {
    async fn global_instructions(&self) -> Result<String, DomainError> {
        self.read(|conn| {
            Ok(conn
                .query_row(
                    "SELECT value FROM settings WHERE key = ?1",
                    [GLOBAL_INSTRUCTIONS],
                    |row| row.get(0),
                )
                .optional()?
                .unwrap_or_default())
        })
        .await
    }

    async fn set_global_instructions(&self, text: &str) -> Result<String, DomainError> {
        let text = text.trim().to_owned();
        self.write(move |tx| {
            if text.is_empty() {
                tx.execute("DELETE FROM settings WHERE key = ?1", [GLOBAL_INSTRUCTIONS])?;
            } else {
                tx.execute(
                    "INSERT INTO settings (key, value) VALUES (?1, ?2) \
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                    params![GLOBAL_INSTRUCTIONS, text],
                )?;
            }
            Ok(text)
        })
        .await
    }
}
