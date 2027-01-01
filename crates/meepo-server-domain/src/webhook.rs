//! Webhook ingestion: the space's bearer token, the per-space rate limit and ticket creation.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use meepo_core::{Clock, DomainError, Ticket};

use crate::auth::{generate_webhook_token, hash_token};
use crate::ports::{NewTicket, Store, WebhookKey};
use crate::ticket_rules::{normalize_new_ticket, validate_idempotency_key, webhook_fingerprint};

/// Requests a space's webhook accepts per minute.
const REQUESTS_PER_MINUTE: u32 = 60;
const WINDOW_MS: i64 = 60_000;

/// What a webhook request asks for; the title defaults to a generic one.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebhookTicket {
    #[serde(default)]
    pub title: Option<String>,
    pub objective: String,
    #[serde(default)]
    pub context_summary: Option<String>,
    #[serde(default)]
    pub idempotent: bool,
}

/// How a webhook request proved it may create tickets in the space.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WebhookAuth {
    /// The space's webhook token from an `Authorization: Bearer` header.
    Token(String),
    /// A signed-in manager, already checked by the caller.
    Manager(String),
}

pub struct WebhookService {
    store: Arc<dyn Store>,
    clock: Arc<dyn Clock>,
    /// Per space: the start of its current minute and the requests counted in it.
    windows: Mutex<HashMap<String, (i64, u32)>>,
}

impl WebhookService {
    pub fn new(store: Arc<dyn Store>, clock: Arc<dyn Clock>) -> WebhookService {
        WebhookService {
            store,
            clock,
            windows: Mutex::new(HashMap::new()),
        }
    }

    /// Replaces the space's webhook token; the plaintext is returned once.
    pub async fn issue_token(&self, space_id: &str) -> Result<String, DomainError> {
        let token = generate_webhook_token();
        self.store
            .set_webhook_token(space_id, &hash_token(&token), self.clock.now_ms())
            .await?;
        Ok(token)
    }

    /// Removes the space's webhook token; whether there was one.
    pub async fn revoke_token(&self, space_id: &str) -> Result<bool, DomainError> {
        self.store.delete_webhook_token(space_id).await
    }

    /// Creates a ticket from a webhook request. The same `Idempotency-Key` with the same payload
    /// returns the first ticket; with another payload it is a conflict.
    pub async fn create_ticket(
        &self,
        space_id: &str,
        auth: WebhookAuth,
        request: WebhookTicket,
        idempotency_key: Option<&str>,
    ) -> Result<Ticket, DomainError> {
        if let WebhookAuth::Token(token) = &auth {
            self.check_token(space_id, token).await?;
        }
        self.count(space_id)?;
        let ticket = normalize_new_ticket(NewTicket {
            space_id: space_id.to_owned(),
            title: request
                .title
                .filter(|title| !title.trim().is_empty())
                .unwrap_or_else(|| "Webhook event".to_owned()),
            objective: request.objective,
            context_summary: request.context_summary,
            required_tags: None,
            origin_session_id: None,
            idempotent: request.idempotent,
        })?;
        let key = match idempotency_key {
            Some(key) => {
                validate_idempotency_key(key)?;
                Some(WebhookKey {
                    key: key.to_owned(),
                    fingerprint: webhook_fingerprint(&ticket),
                })
            }
            None => None,
        };
        self.store
            .create_ticket_as(
                ticket,
                key,
                self.clock.now_ms(),
                match auth {
                    WebhookAuth::Manager(id) => crate::Initiator::Console(id, None),
                    WebhookAuth::Token(t) => crate::Initiator::Webhook(hash_token(&t)),
                },
            )
            .await
    }

    async fn check_token(&self, space_id: &str, token: &str) -> Result<(), DomainError> {
        let stored = self.store.webhook_token_hash(space_id).await?;
        // A missing token and a wrong one look the same to the caller.
        match stored {
            Some(hash) if hash == hash_token(token) => Ok(()),
            _ => Err(DomainError::Unauthorized(
                "invalid webhook token".to_owned(),
            )),
        }
    }

    /// Counts a request against the space's minute; fails once the minute is used up.
    fn count(&self, space_id: &str) -> Result<(), DomainError> {
        let now = self.clock.now_ms();
        let mut windows = self
            .windows
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        windows.retain(|_, (start, _)| now - *start < WINDOW_MS);
        let window = windows.entry(space_id.to_owned()).or_insert((now, 0));
        if window.1 >= REQUESTS_PER_MINUTE {
            let wait_ms = window.0 + WINDOW_MS - now;
            return Err(DomainError::RateLimited {
                retry_after_secs: u64::try_from((wait_ms + 999) / 1000).unwrap_or(1).max(1),
            });
        }
        window.1 += 1;
        Ok(())
    }
}
