//! Domain errors with stable meaning; transports map them onto their own error shapes.

/// Why a domain operation failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DomainError {
    #[error("not found: {0}")]
    NotFound(String),
    #[error("invalid: {0}")]
    Validation(String),
    #[error("conflict: {0}")]
    Conflict(String),
    /// A refusal with its own stable code, for callers that react to the reason; `revision` is
    /// the winning revision of a lost update.
    #[error("{message}")]
    Refused {
        kind: Refusal,
        code: &'static str,
        message: String,
        current_revision: Option<u64>,
    },
    #[error("unauthorized: {0}")]
    Unauthorized(String),
    /// The caller no longer owns the run (wrong worker, stale epoch, expired lease, terminal).
    #[error("fenced: {0}")]
    Fenced(String),
    /// An event sequence skipped numbers; resend from `acked_through + 1`.
    #[error("sequence gap after {acked_through}")]
    SequenceGap { acked_through: u64 },
    #[error("payload too large: {0}")]
    PayloadTooLarge(String),
    /// Too many requests; try again after `retry_after_secs`.
    #[error("rate limited: retry after {retry_after_secs}s")]
    RateLimited { retry_after_secs: u64 },
    #[error("unavailable: {0}")]
    Unavailable(String),
    #[error("internal: {0}")]
    Internal(String),
}

/// How a [`DomainError::Refused`] is classed by the transports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    Validation,
    Conflict,
}
