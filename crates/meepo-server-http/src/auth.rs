//! The console authenticator: an optional admin bearer token, and the development header
//! identity when explicitly allowed.

use async_trait::async_trait;
use meepo_core::DomainError;
use meepo_server_domain::{Authenticator, Credentials, Identity, hash_token};

/// The user a request without any identity acts as when header authentication is allowed.
const DEFAULT_USER: &str = "dev-user";

/// The identity behind a valid admin token.
pub const ADMIN_USER: &str = "admin";

/// Accepts the admin bearer token; with `allow_header_identity`, also trusts the
/// `x-meepo-user-id` and `x-meepo-user-name` headers, for a trusted proxy or local development.
pub struct HeaderAuthenticator {
    admin_token_hash: Option<String>,
    allow_header_identity: bool,
}

impl HeaderAuthenticator {
    pub fn new(admin_token: Option<&str>, allow_header_identity: bool) -> HeaderAuthenticator {
        HeaderAuthenticator {
            admin_token_hash: admin_token.map(hash_token),
            allow_header_identity,
        }
    }
}

#[async_trait]
impl Authenticator for HeaderAuthenticator {
    async fn authenticate(&self, credentials: &Credentials) -> Result<Identity, DomainError> {
        if let Some(bearer) = &credentials.bearer {
            return match &self.admin_token_hash {
                Some(expected) if hash_token(bearer) == *expected => Ok(Identity {
                    generation: None,
                    expires: None,
                    user_id: ADMIN_USER.to_owned(),
                    display_name: "Administrator".to_owned(),
                }),
                _ => Err(DomainError::Unauthorized("invalid token".to_owned())),
            };
        }
        if !self.allow_header_identity {
            return Err(DomainError::Unauthorized("credentials required".to_owned()));
        }
        let user_id = credentials
            .user_id
            .clone()
            .unwrap_or_else(|| DEFAULT_USER.to_owned());
        let display_name = credentials
            .user_name
            .clone()
            .unwrap_or_else(|| user_id.clone());
        Ok(Identity {
            generation: None,
            expires: None,
            user_id,
            display_name,
        })
    }
}
