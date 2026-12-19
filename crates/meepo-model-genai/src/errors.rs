//! Sorting genai's failures into the ones worth retrying and the ones that are not.

use std::time::Duration;

use genai::Error;
use meepo_agent::ModelError;

/// How much of a provider's error text is kept; it can carry a whole request payload.
const REASON_BYTES: usize = 400;

/// Rate limits, overload and connection faults are transient; anything else the provider
/// rejected would be rejected again.
pub fn classify(outer: &Error) -> ModelError {
    let reason = reason_of(outer);
    let error = underlying(outer);
    if let Some(status) = error.status() {
        let code = status.as_u16();
        let lower = reason.to_ascii_lowercase();
        if matches!(code, 400 | 413 | 422)
            && [
                "context_length_exceeded",
                "maximum context length",
                "prompt is too long",
                "input token count exceeds",
                "context window exceeded",
            ]
            .iter()
            .any(|s| lower.contains(s))
        {
            return ModelError::ContextOverflow;
        }
        let transient = matches!(code, 408 | 425 | 429) || (500..600).contains(&code);
        return if transient {
            ModelError::Retryable {
                reason,
                after: retry_after(error),
            }
        } else {
            ModelError::Fatal(reason)
        };
    }
    match outer {
        // A fault without a status is the connection itself, or an `error` event the provider
        // sent inside the stream (Anthropic reports overload that way).
        Error::WebStream { .. }
        | Error::WebModelCall { .. }
        | Error::WebAdapterCall { .. }
        | Error::ChatResponse { .. } => ModelError::Retryable {
            reason,
            after: None,
        },
        _ => ModelError::Fatal(reason),
    }
}

/// An HTTP failure of a stream arrives boxed inside `WebStream`, out of reach of `status()`.
fn underlying(error: &Error) -> &Error {
    match error {
        Error::WebStream { error: inner, .. } => inner.downcast_ref::<Error>().unwrap_or(error),
        other => other,
    }
}

/// The provider's status and message when it gave one, else genai's first line.
fn reason_of(error: &Error) -> String {
    let text = match underlying(error) {
        Error::HttpError { status, body, .. } => format!("HTTP {}: {body}", status.as_u16()),
        other => other.to_string(),
    };
    let first_line = text.lines().next().unwrap_or_default();
    let mut end = first_line.len().min(REASON_BYTES);
    while !first_line.is_char_boundary(end) {
        end -= 1;
    }
    first_line[..end].to_owned()
}

/// `retry-after-ms`, else `retry-after` in seconds; dates are not honored.
fn retry_after(error: &Error) -> Option<Duration> {
    let headers = error.headers()?;
    let value = |name: &str| headers.get(name)?.to_str().ok()?.trim().parse::<f64>().ok();
    let seconds = value("retry-after-ms")
        .map(|ms| ms / 1000.0)
        .or_else(|| value("retry-after"))?;
    (seconds.is_finite() && seconds >= 0.0).then(|| Duration::from_secs_f64(seconds))
}
