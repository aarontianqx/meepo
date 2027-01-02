//! Space memory storage.

use crate::MemoryQuery;
use async_trait::async_trait;
use meepo_core::{DomainError, MemoryActor, MemoryEntry, MemoryMetadata};

/// What a write supplies. `None` for `keywords` or `pinned` keeps the stored value (a new entry
/// starts empty and unpinned).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryWrite {
    pub path: String,
    pub description: String,
    pub content: String,
    pub keywords: Option<Vec<String>>,
    pub pinned: Option<bool>,
    pub actor: MemoryActor,
}

#[async_trait]
pub trait MemoryStore: Send + Sync {
    /// Active entries under the path prefix, pinned first, then by path.
    async fn list_memory(
        &self,
        space_id: &str,
        prefix: &str,
        limit: u32,
        cursor: u32,
    ) -> Result<Vec<MemoryMetadata>, DomainError>;

    async fn get_memory(
        &self,
        space_id: &str,
        path: &str,
    ) -> Result<Option<MemoryEntry>, DomainError>;

    /// Stream candidates through the domain ranker, retaining only the requested hits.
    async fn find_memory(
        &self,
        space_id: &str,
        query: MemoryQuery,
        prefix: &str,
    ) -> Result<Vec<meepo_core::MemorySearchHit>, DomainError>;

    /// Creates (`expected_revision` 0), updates or recreates an entry in one transaction. A
    /// stale revision fails with the `revision_conflict` refusal carrying the current one; the
    /// configured quota rejects excess new entries with `too_many_entries`.
    async fn write_memory(
        &self,
        space_id: &str,
        write: MemoryWrite,
        expected_revision: u64,
        now: i64,
    ) -> Result<MemoryMetadata, DomainError>;

    /// Tombstones an entry and returns its new revision.
    async fn delete_memory(
        &self,
        space_id: &str,
        path: &str,
        expected_revision: u64,
    ) -> Result<u64, DomainError>;
}
