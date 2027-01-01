//! Tickets: creation, the operator's controls and the attempts' traces.

use async_trait::async_trait;
use meepo_core::{DomainError, RunView, SessionEvent, Ticket};
use serde::{Deserialize, Serialize};

use super::space::Fallout;

/// A request for a new ticket, as the console and the API send it.
#[derive(schemars::JsonSchema, Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewTicket {
    pub space_id: String,
    pub title: String,
    pub objective: String,
    #[serde(default)]
    pub context_summary: Option<String>,
    /// `None` takes the space's required tags.
    #[serde(default)]
    pub required_tags: Option<Vec<String>>,
    /// The session the outcome is reported to; it must belong to the space.
    #[serde(default)]
    pub origin_session_id: Option<String>,
    #[serde(default)]
    pub idempotent: bool,
}

/// The `Idempotency-Key` of a webhook request and the fingerprint of its normalized payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebhookKey {
    pub key: String,
    pub fingerprint: String,
}

/// One execution attempt of a ticket with its recorded events, as the console reads it.
#[derive(schemars::JsonSchema, Debug, Clone, PartialEq, Serialize)]
pub struct TicketAttempt {
    #[serde(flatten)]
    pub run: RunView,
    pub events: Vec<SessionEvent>,
}

#[async_trait]
pub trait TicketStore: Send + Sync {
    async fn create_ticket_as(
        &self,
        ticket: NewTicket,
        webhook: Option<WebhookKey>,
        now: i64,
        actor: super::Initiator,
    ) -> Result<Ticket, DomainError>;
    /// Creates a `pending` ticket. With a webhook key, a repeat of the same request returns the
    /// first ticket and a repeat with another payload fails with `Conflict`.
    async fn create_ticket(
        &self,
        ticket: NewTicket,
        webhook: Option<WebhookKey>,
        now: i64,
    ) -> Result<Ticket, DomainError> {
        self.create_ticket_as(ticket, webhook, now, super::Initiator::System)
            .await
    }

    async fn get_ticket(&self, ticket_id: &str) -> Result<Ticket, DomainError>;

    /// The tickets of the given spaces, newest first.
    async fn list_tickets(
        &self,
        space_ids: &[String],
        viewer: &str,
    ) -> Result<Vec<Ticket>, DomainError>;

    /// The ticket's attempts in order, each with its events.
    async fn ticket_attempts(&self, ticket_id: &str) -> Result<Vec<TicketAttempt>, DomainError>;

    /// `manual_review` back to `pending`, within the attempt limit.
    async fn requeue_ticket(&self, ticket_id: &str, now: i64) -> Result<Ticket, DomainError>;

    /// `manual_review` to `failed(abandoned)`.
    async fn abandon_ticket(&self, ticket_id: &str, now: i64) -> Result<Ticket, DomainError>;

    /// Cancels a ticket that has not finished and fences its runs as `failed(cancelled)`. A
    /// repeat on a cancelled ticket changes nothing and lists the runs to stop again.
    async fn cancel_ticket(
        &self,
        ticket_id: &str,
        now: i64,
    ) -> Result<(Ticket, Fallout), DomainError>;

    /// Fails the tickets that stayed `pending` for 24 hours; returns how many.
    async fn expire_unclaimed_tickets(&self, now: i64) -> Result<u32, DomainError>;

    /// Forgets webhook requests created before `before`; returns how many.
    async fn purge_webhook_requests(&self, before: i64) -> Result<u32, DomainError>;
}
