//! Credentials: hashing, generation and the console authenticator port.

use async_trait::async_trait;
use meepo_core::DomainError;
use sha2::{Digest, Sha256};
use uuid::Uuid;

/// Who is calling the console API.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub user_id: String,
    pub display_name: String,
    pub generation: Option<String>,
    pub expires: Option<i64>,
}

/// What a request carries to say who it is from.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Credentials {
    pub proof: Option<String>,
    /// The token of an `Authorization: Bearer` header.
    pub bearer: Option<String>,
    /// The user a trusted proxy (or a developer) names in `x-meepo-user-id`.
    pub user_id: Option<String>,
    /// The matching display name from `x-meepo-user-name`.
    pub user_name: Option<String>,
}

/// Resolves credentials to an identity. Meepo owns no account table.
#[async_trait]
pub trait Authenticator: Send + Sync {
    fn proof_header(&self) -> Option<&str> {
        None
    }
    async fn current(&self, _who: &Identity) -> bool {
        true
    }
    async fn authenticate(&self, credentials: &Credentials) -> Result<Identity, DomainError>;
}

/// The stored form of a secret token: lowercase hex SHA-256.
pub fn hash_token(token: &str) -> String {
    format!("{:x}", Sha256::digest(token.as_bytes()))
}

/// A new random worker enrollment token (244 bits from the OS random source).
pub fn generate_token() -> String {
    format!("mwt_{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

/// What every space webhook token starts with; it tells one apart from a user's own credentials.
pub const WEBHOOK_TOKEN_PREFIX: &str = "mwh_";

/// A new random space webhook token.
pub fn generate_webhook_token() -> String {
    format!(
        "{WEBHOOK_TOKEN_PREFIX}{}{}",
        Uuid::new_v4().simple(),
        Uuid::new_v4().simple()
    )
}
