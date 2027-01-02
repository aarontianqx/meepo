//! Space memory: the curated notebook a space's agents and members share.

use serde::{Deserialize, Serialize};

/// Who last wrote an entry.
#[derive(schemars::JsonSchema, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum MemoryActor {
    Console {
        user_id: String,
    },
    /// `session_id` is `ticket:<id>` on ticket runs; `author_id` is the user whose message
    /// started the run, and is absent on machine turns.
    Agent {
        session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        author_id: Option<String>,
    },
}

/// An entry without its body.
#[derive(schemars::JsonSchema, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryMetadata {
    pub path: String,
    pub description: String,
    pub keywords: Vec<String>,
    pub revision: u64,
    pub pinned: bool,
    pub updated_at: i64,
    pub updated_by: MemoryActor,
}

#[derive(schemars::JsonSchema, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryEntry {
    #[serde(flatten)]
    pub meta: MemoryMetadata,
    pub content: String,
}

/// A search result: the entry's metadata plus where the query matched.
#[derive(schemars::JsonSchema, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemorySearchHit {
    #[serde(flatten)]
    pub meta: MemoryMetadata,
    pub matched_fields: Vec<String>,
    pub matched_terms: Vec<String>,
    pub partial: bool,
    pub snippets: Vec<MemorySnippet>,
}

#[derive(schemars::JsonSchema, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemorySnippet {
    pub text: String,
    pub offset: u64,
    pub length: u64,
}
