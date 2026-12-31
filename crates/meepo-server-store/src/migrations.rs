//! Schema migrations, applied in order and never edited once released.

use meepo_core::DomainError;
use rusqlite::{OptionalExtension, Transaction};

use crate::error::StoreError;

const MIGRATIONS: &[&str] = &[
    include_str!("../migrations/0001_init.sql"),
    include_str!("../migrations/0002_prompt.sql"),
    include_str!("../migrations/0003_registry.sql"),
    include_str!("../migrations/0004_console.sql"),
    include_str!("../migrations/0005_memory.sql"),
    include_str!("../migrations/0006_tickets_and_schedules.sql"),
    include_str!("../migrations/0007_im.sql"),
    include_str!("../migrations/0008_chat_context.sql"),
    include_str!("../migrations/0009_merged_runs.sql"),
    include_str!("../migrations/0010_inbound_inbox.sql"),
    include_str!("../migrations/0011_session_compactions.sql"),
    include_str!("../migrations/0012_compaction_markers.sql"),
    include_str!("../migrations/0013_extensions.sql"),
    include_str!("../migrations/0014_extension_queue.sql"),
    include_str!("../migrations/0015_run_deadline.sql"),
    include_str!("../migrations/0016_cleanup_warnings.sql"),
    include_str!("../migrations/0017_retrieval.sql"),
    include_str!("../migrations/0018_share_cards.sql"),
    include_str!("../migrations/0019_workspace.sql"),
    include_str!("../migrations/0020_health.sql"),
    include_str!("../migrations/0021_attachments.sql"),
    include_str!("../migrations/0022_steering.sql"),
    include_str!("../migrations/0023_inbox.sql"),
    include_str!("../migrations/0024_delivery.sql"),
    include_str!("../migrations/0025_console.sql"),
    include_str!("../migrations/0026_worker_maintenance.sql"),
    include_str!("../migrations/0027_prompt.sql"),
    include_str!("../migrations/0028_turn_origin.sql"),
    include_str!("../migrations/0029_scheduling.sql"),
    include_str!("../migrations/0030_prompt_history.sql"),
    include_str!("../migrations/0031_processes.sql"),
    include_str!("../migrations/0032_controls.sql"),
    include_str!("../migrations/0033_access.sql"),
    include_str!("../migrations/0034_access_continuation.sql"),
    include_str!("../migrations/0035_managed_accounts.sql"),
    include_str!("../migrations/0036_channel_identity.sql"),
    include_str!("../migrations/0037_attachment_directory.sql"),
];

/// Applies every migration the database has not seen, tracked in `PRAGMA user_version`, and
/// fails if they leave a dangling foreign key. Runs with enforcement off (`Db::write_unchecked`),
/// so migrations may rebuild tables.
pub fn migrate(tx: &Transaction) -> Result<(), StoreError> {
    let applied: i64 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
    for (index, sql) in MIGRATIONS.iter().enumerate().skip(applied as usize) {
        tx.execute_batch(sql)?;
        if index + 1 == 25 {
            crate::session::index::seed(tx)?;
        }
        tx.pragma_update(None, "user_version", index as i64 + 1)?;
    }
    tx.execute("UPDATE channels SET connected=0 WHERE connected<>0", [])?;
    let dangling: Option<(String, String)> = tx
        .query_row("PRAGMA foreign_key_check", [], |row| {
            Ok((row.get(0)?, row.get(2)?))
        })
        .optional()?;
    match dangling {
        None => Ok(()),
        Some((table, parent)) => Err(DomainError::Internal(format!(
            "the migration left a dangling reference from {table} to {parent}"
        ))
        .into()),
    }
}
