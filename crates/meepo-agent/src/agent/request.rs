//! Only retry while the caller can still replace the entire stream.
use super::{
    AgentEvent, EventSink, MAX_REQUEST_RETRIES, MAX_RETRY_DELAY, Message, ModelClient, ModelError,
    ModelEvent, ModelRequest, Outcome, RETRY_BACKOFF, Stop, Usage,
};
use std::time::Duration;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

const FIRST: Duration = Duration::from_secs(180);
const IDLE: Duration = Duration::from_secs(120);

pub(super) async fn request_model(
    model: &dyn ModelClient,
    request: &ModelRequest,
    cancel: &CancellationToken,
    sink: &mut impl EventSink,
) -> Result<(Message, Usage, Stop), Outcome> {
    let mut retries = 0;
    loop {
        let permit = if let Some((pool, owner)) = model.permits() {
            let waiting = pool
                .enqueue(&owner)
                .ok_or_else(|| Outcome::Failed("model_queue_full".into()))?;
            Some(tokio::select! {
                biased;
                ()=cancel.cancelled()=>return Err(Outcome::Cancelled),
                p=waiting=>p.map_err(|_|Outcome::Cancelled)?,
            })
        } else {
            None
        };
        if !crate::model::admitted(model.gate(), cancel).await {
            return Err(Outcome::Cancelled);
        }
        let mut stream = model.stream(request.clone());
        let mut visible = false;
        let mut progress = false;
        let mut deadline = Instant::now() + FIRST;
        let failure = loop {
            let event = tokio::select! {
                biased;
                ()=cancel.cancelled()=>return Err(Outcome::Cancelled),
                () = tokio::time::sleep_until(deadline) => {
                    let reason = if progress { "model_stream_idle" } else { "model_first_packet_timeout" };
                    break ModelError::Retryable { reason: reason.to_owned(), after: None };
                },
                event=stream.recv()=>event,
            };
            match event {
                Some(ModelEvent::TextDelta(text)) if !text.is_empty() => {
                    visible = true;
                    sink.emit(AgentEvent::TextDelta(text)).await;
                }
                Some(ModelEvent::ReasoningDelta(text)) if !text.is_empty() => {
                    sink.emit(AgentEvent::ReasoningDelta(text)).await
                }
                Some(ModelEvent::Progress) => {}
                Some(ModelEvent::Done {
                    message,
                    usage,
                    stop,
                }) => return Ok((message, usage, stop)),
                Some(ModelEvent::Failed(error)) => break error,
                None => break ModelError::Truncated,
                _ => continue,
            }
            progress = true;
            deadline = Instant::now() + IDLE;
        };
        drop(stream);
        drop(permit);
        let delay = match failure {
            ModelError::ContextOverflow if !visible => {
                return Err(Outcome::Failed("context_overflow".into()));
            }
            ModelError::ContextOverflow | ModelError::Truncated if visible => {
                return Err(Outcome::Failed("incomplete_stream".into()));
            }
            ModelError::ContextOverflow => return Err(Outcome::Failed("incomplete_stream".into())),
            ModelError::Fatal(reason) => return Err(Outcome::Failed(reason)),
            ModelError::Truncated => Duration::ZERO,
            ModelError::Retryable { reason, after } => {
                let delay = after.unwrap_or(RETRY_BACKOFF[retries.min(MAX_REQUEST_RETRIES - 1)]);
                if visible
                    || delay > MAX_RETRY_DELAY
                    || (retries == MAX_REQUEST_RETRIES && reason.starts_with("model_"))
                {
                    return Err(Outcome::Failed(reason));
                }
                delay
            }
        };
        if retries == MAX_REQUEST_RETRIES {
            return Err(Outcome::Failed("model request kept failing".into()));
        }
        retries += 1;
        sink.emit(AgentEvent::Retried).await;
        tokio::select! {
            ()=cancel.cancelled()=>return Err(Outcome::Cancelled),
            ()=tokio::time::sleep(delay)=>{}
        }
    }
}
