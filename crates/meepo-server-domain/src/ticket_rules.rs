//! Pure rules of tickets: request normalization, webhook idempotency, the retry decision after a
//! lost attempt, and the text a finished ticket reports to its origin session.

use meepo_core::{DomainError, MAX_TICKET_ATTEMPTS, Ticket, TicketStatus};
use sha2::{Digest, Sha256};

use crate::ports::NewTicket;
use crate::rules::normalize_tags;

const TITLE_CHARS: usize = 200;
const TEXT_CHARS: usize = 32_000;
const KEY_CHARS: usize = 128;

/// The characters of an objective a schedule uses as the ticket title.
const DERIVED_TITLE_CHARS: usize = 80;

/// Lease loss and deadline expiry must agree on which calls have no external effects.
/// Other reads can still incur external costs or have an unknown outcome.
pub fn is_read_only_ticket_tool(name: &str) -> bool {
    use meepo_protocol::tool::{LOCAL_READ_ONLY, RETRIEVAL};
    LOCAL_READ_ONLY.contains(&name) || RETRIEVAL.contains(&name)
}

/// Checks and normalizes a ticket request.
pub fn normalize_new_ticket(mut ticket: NewTicket) -> Result<NewTicket, DomainError> {
    let title = ticket.title.trim();
    if title.is_empty() {
        return Err(DomainError::Validation(
            "a ticket title must not be empty".to_owned(),
        ));
    }
    if ticket.objective.trim().is_empty() {
        return Err(DomainError::Validation(
            "a ticket objective must not be empty".to_owned(),
        ));
    }
    if title.chars().count() > TITLE_CHARS || ticket.objective.chars().count() > TEXT_CHARS {
        return Err(DomainError::Validation(format!(
            "a ticket title is at most {TITLE_CHARS} characters and its objective at most {TEXT_CHARS}"
        )));
    }
    if ticket
        .context_summary
        .as_deref()
        .is_some_and(|text| text.chars().count() > TEXT_CHARS)
    {
        return Err(DomainError::Validation(format!(
            "a context summary is at most {TEXT_CHARS} characters"
        )));
    }
    ticket.title = title.to_owned();
    ticket.context_summary = ticket
        .context_summary
        .filter(|text| !text.trim().is_empty());
    ticket.required_tags = ticket
        .required_tags
        .as_deref()
        .map(normalize_tags)
        .transpose()?;
    Ok(ticket)
}

/// The title a schedule gives the tickets it creates.
pub fn derived_title(objective: &str) -> String {
    objective.chars().take(DERIVED_TITLE_CHARS).collect()
}

/// An `Idempotency-Key`: 1 to 128 printable ASCII characters without space.
pub fn validate_idempotency_key(key: &str) -> Result<(), DomainError> {
    let valid = !key.is_empty()
        && key.len() <= KEY_CHARS
        && key.bytes().all(|byte| (0x21..=0x7e).contains(&byte));
    if valid {
        Ok(())
    } else {
        Err(DomainError::Validation(format!(
            "an Idempotency-Key is 1 to {KEY_CHARS} printable characters without spaces"
        )))
    }
}

/// The hash a webhook request is compared by: of the normalized payload, so that formatting of
/// the JSON body does not matter.
pub fn webhook_fingerprint(ticket: &NewTicket) -> String {
    let payload = serde_json::json!([
        ticket.title,
        ticket.objective,
        ticket.context_summary,
        ticket.idempotent,
    ]);
    format!("{:x}", Sha256::digest(payload.to_string().as_bytes()))
}

/// What happens to a ticket whose attempt was lost.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Retry {
    /// Back to `pending` for another attempt.
    Automatic,
    /// Parked for an operator: the attempt may have had side effects.
    Review,
    /// No attempts left.
    GiveUp,
}

/// Decides the fate of a ticket after its attempt `attempt` was lost. Replaying is safe when the
/// attempt never started, when the ticket is declared idempotent, or when every tool call it
/// recorded was read-only.
pub fn retry_decision<'a>(
    attempt: u32,
    idempotent: bool,
    started: bool,
    tool_names: impl IntoIterator<Item = &'a str>,
) -> Retry {
    if attempt >= MAX_TICKET_ATTEMPTS {
        return Retry::GiveUp;
    }
    let safe = !started || idempotent || tool_names.into_iter().all(is_read_only_ticket_tool);
    if safe {
        Retry::Automatic
    } else {
        Retry::Review
    }
}

/// Whether a transition into `status` is reported to the origin session.
pub fn is_reported(status: TicketStatus) -> bool {
    matches!(
        status,
        TicketStatus::Completed
            | TicketStatus::Failed
            | TicketStatus::Cancelled
            | TicketStatus::ManualReview
    )
}

/// The note a ticket's outcome wakes its origin session with.
pub fn receipt_text(ticket: &Ticket) -> String {
    // The origin can be a group. Keep worker diagnostics in the management
    // record even when the failed attempt returned a detailed error summary.
    let summary = match (&ticket.result, ticket.terminal_reason.as_deref()) {
        (_, Some("error")) => "Ticket failed. Ask a space manager to review the attempt.",
        (Some(result), _) => &result.summary,
        (None, Some(reason)) => reason,
        (None, None) => ticket.status.as_str(),
    };
    format!(
        "<ticket-result ticketId=\"{}\" status=\"{}\">\n{summary}\n</ticket-result>",
        ticket.id,
        ticket.status.as_str()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> NewTicket {
        NewTicket {
            space_id: "sp".to_owned(),
            title: "  Audit  ".to_owned(),
            objective: "Check the logs".to_owned(),
            context_summary: Some("  ".to_owned()),
            required_tags: Some(vec![" linux ".to_owned(), "linux".to_owned()]),
            origin_session_id: None,
            idempotent: false,
        }
    }

    #[test]
    fn a_request_is_trimmed_and_its_tags_deduplicated() {
        let ticket = normalize_new_ticket(request()).unwrap();
        assert_eq!(ticket.title, "Audit");
        assert_eq!(ticket.context_summary, None);
        assert_eq!(ticket.required_tags, Some(vec!["linux".to_owned()]));
    }

    #[test]
    fn blank_or_oversized_text_is_rejected() {
        let mut blank = request();
        blank.objective = " \n".to_owned();
        assert!(normalize_new_ticket(blank).is_err());
        let mut long = request();
        long.title = "t".repeat(201);
        assert!(normalize_new_ticket(long).is_err());
        let mut long = request();
        long.objective = "o".repeat(32_001);
        assert!(normalize_new_ticket(long).is_err());
    }

    #[test]
    fn idempotency_keys_are_printable_ascii_without_space() {
        assert!(validate_idempotency_key("abc-123_~").is_ok());
        for bad in ["", "has space", "tab\t", "ünï", &"k".repeat(129)] {
            assert!(validate_idempotency_key(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_fingerprint_follows_the_payload_not_its_formatting() {
        let a = request();
        let mut b = request();
        assert_eq!(webhook_fingerprint(&a), webhook_fingerprint(&b));
        b.objective = "Another".to_owned();
        assert_ne!(webhook_fingerprint(&a), webhook_fingerprint(&b));
    }

    #[test]
    fn only_a_provably_harmless_attempt_is_replayed() {
        let read_only = [
            "read",
            "grep",
            "session_search",
            "session_list",
            "session_read",
        ];
        let writes = ["read", "bash"];
        assert_eq!(retry_decision(1, false, false, writes), Retry::Automatic);
        assert_eq!(retry_decision(1, true, true, writes), Retry::Automatic);
        assert_eq!(retry_decision(1, false, true, read_only), Retry::Automatic);
        assert_eq!(retry_decision(1, false, true, writes), Retry::Review);
        assert_eq!(retry_decision(2, false, true, writes), Retry::Review);
        assert_eq!(retry_decision(3, false, false, read_only), Retry::GiveUp);
    }

    #[test]
    fn a_memory_call_is_not_read_only() {
        assert_eq!(
            retry_decision(1, false, true, ["memory_read"]),
            Retry::Review
        );
    }
}
