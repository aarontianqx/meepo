//! Pure rules of the event plane: who owns a run and which events may be appended.

use meepo_core::{DomainError, Run, RunStatus, validate_timezone};
use meepo_protocol::events::{CanonicalEvent, SequencedEvent};
use meepo_protocol::limits::{EVENTS_BATCH_BYTES, EVENTS_BATCH_MAX, MESSAGE_TEXT_BYTES};

use crate::ports::{ChannelInput, ChannelPatch, NewSpace, SpaceUpdate};

/// What an `events.append` batch changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppendPlan {
    /// Index of the first event not already durable; earlier ones are duplicates.
    pub fresh_from: usize,
    pub status: RunStatus,
    pub error_code: Option<String>,
    /// Highest durable sequence after applying the batch.
    pub acked_through: u64,
}

/// Fails with `Fenced` unless `worker_id` holds `run` at `epoch` with a live lease.
pub fn check_owner(run: &Run, worker_id: &str, epoch: u32, now: i64) -> Result<(), DomainError> {
    let fenced = |why: &str| Err(DomainError::Fenced(format!("run {}: {why}", run.id)));
    if run.worker_id.as_deref() != Some(worker_id) {
        return fenced("owned by another worker");
    }
    if run.dispatch_epoch != epoch {
        return fenced("stale dispatch epoch");
    }
    if !run.status.is_held() {
        return fenced("not held by a worker");
    }
    if run.lease_expires_at <= now {
        return fenced("lease expired");
    }
    Ok(())
}

const NAME_CHARS: usize = 200;
const TAG_CHARS: usize = 64;
const TAGS_MAX: usize = 32;

/// A space name: trimmed, not blank, at most 200 characters.
pub fn normalize_name(what: &str, name: &str) -> Result<String, DomainError> {
    let name = name.trim();
    if name.is_empty() {
        return Err(DomainError::Validation(format!("{what} must not be empty")));
    }
    if name.chars().count() > NAME_CHARS {
        return Err(DomainError::Validation(format!(
            "{what} is at most {NAME_CHARS} characters"
        )));
    }
    Ok(name.to_owned())
}

/// Worker capability tags: trimmed, non-empty, unique, in the given order.
pub fn normalize_tags(tags: &[String]) -> Result<Vec<String>, DomainError> {
    let mut seen = Vec::new();
    for tag in tags {
        let tag = tag.trim();
        if tag.is_empty() || tag.chars().count() > TAG_CHARS {
            return Err(DomainError::Validation(format!(
                "a tag is 1 to {TAG_CHARS} characters"
            )));
        }
        if !seen.iter().any(|t: &String| t == tag) {
            seen.push(tag.to_owned());
        }
    }
    if seen.len() > TAGS_MAX {
        return Err(DomainError::Validation(format!("at most {TAGS_MAX} tags")));
    }
    Ok(seen)
}

/// Checks and normalizes the settings of a new space.
pub fn normalize_new_space(mut input: NewSpace) -> Result<NewSpace, DomainError> {
    input.name = normalize_name("the space name", &input.name)?;
    if let Some(timezone) = &input.timezone {
        validate_timezone(timezone)?;
    }
    if let Some(branch) = &input.default_branch
        && branch.trim().is_empty()
    {
        return Err(DomainError::Validation(
            "the default branch must not be blank".to_owned(),
        ));
    }
    if let Some(tags) = &input.required_tags {
        input.required_tags = Some(normalize_tags(tags)?);
    }
    input.repo_url = input.repo_url.map(|url| url.trim().to_owned());
    Ok(input)
}

/// Checks and normalizes a settings change: an unknown timezone, a blank name or branch and bad
/// tags are rejected.
pub fn normalize_space_update(mut update: SpaceUpdate) -> Result<SpaceUpdate, DomainError> {
    if let Some(name) = &update.name {
        update.name = Some(normalize_name("the space name", name)?);
    }
    if let Some(timezone) = &update.timezone {
        validate_timezone(timezone)?;
    }
    if update
        .default_branch
        .as_deref()
        .is_some_and(|b| b.trim().is_empty())
    {
        return Err(DomainError::Validation(
            "the default branch must not be blank".to_owned(),
        ));
    }
    if let Some(tags) = &update.required_tags {
        update.required_tags = Some(normalize_tags(tags)?);
    }
    update.repo_url = update.repo_url.map(|url| url.trim().to_owned());
    update.instructions = update.instructions.map(|text| text.trim().to_owned());
    Ok(update)
}

/// Checks the allowlists of a channel: every entry a non-blank id.
fn normalize_ids(what: &str, ids: &[String]) -> Result<Vec<String>, DomainError> {
    let mut unique = Vec::new();
    for id in ids {
        let id = id.trim();
        if id.is_empty() {
            return Err(DomainError::Validation(format!(
                "{what} must be non-empty ids"
            )));
        }
        if !unique.iter().any(|u: &String| u == id) {
            unique.push(id.to_owned());
        }
    }
    Ok(unique)
}

/// Checks and normalizes a new channel.
pub fn normalize_channel(mut input: ChannelInput) -> Result<ChannelInput, DomainError> {
    input.name = normalize_name("the channel name", &input.name)?;
    input.app_id = input.app_id.trim().to_owned();
    if input.app_id.is_empty() {
        return Err(DomainError::Validation("appId is required".to_owned()));
    }
    input.app_secret = input
        .app_secret
        .map(|secret| secret.trim().to_owned())
        .filter(|secret| !secret.is_empty());
    if input.app_secret.is_none() {
        return Err(DomainError::Validation("appSecret is required".to_owned()));
    }
    input.allowed_open_ids = normalize_ids("allowedOpenIds", &input.allowed_open_ids)?;
    input.bound_chat_ids = normalize_ids("boundChatIds", &input.bound_chat_ids)?;
    Ok(input)
}

/// Checks and normalizes a channel change; an empty secret keeps the stored one.
pub fn normalize_channel_patch(mut patch: ChannelPatch) -> Result<ChannelPatch, DomainError> {
    if let Some(name) = &patch.name {
        patch.name = Some(normalize_name("the channel name", name)?);
    }
    if let Some(app_id) = &patch.app_id {
        let app_id = app_id.trim().to_owned();
        if app_id.is_empty() {
            return Err(DomainError::Validation(
                "appId must not be blank".to_owned(),
            ));
        }
        patch.app_id = Some(app_id);
    }
    patch.app_secret = patch
        .app_secret
        .map(|secret| secret.trim().to_owned())
        .filter(|secret| !secret.is_empty());
    if let Some(ids) = &patch.allowed_open_ids {
        patch.allowed_open_ids = Some(normalize_ids("allowedOpenIds", ids)?);
    }
    if let Some(ids) = &patch.bound_chat_ids {
        patch.bound_chat_ids = Some(normalize_ids("boundChatIds", ids)?);
    }
    Ok(patch)
}

/// Rejects a mailbox message that is blank or too large to travel in one dispatch frame.
///
/// An oversized prompt would be requeued forever: every dispatch of it would break the worker
/// connection.
pub fn validate_message_text(text: &str) -> Result<(), DomainError> {
    if text.trim().is_empty() {
        return Err(DomainError::Validation(
            "a message must not be blank".to_owned(),
        ));
    }
    if text.len() > MESSAGE_TEXT_BYTES {
        return Err(DomainError::PayloadTooLarge(format!(
            "a message is at most {MESSAGE_TEXT_BYTES} bytes. Split it or send a file."
        )));
    }
    Ok(())
}

/// Decides what to do with a batch of events from `worker_id` for `run`.
///
/// A retry of a batch that is already durable succeeds even after the run ended, so a lost
/// response to the terminal batch does not make the worker believe it was fenced.
pub fn plan_append(
    run: &Run,
    worker_id: &str,
    epoch: u32,
    events: &[SequencedEvent],
    now: i64,
) -> Result<AppendPlan, DomainError> {
    validate_batch(events)?;
    let already_durable = events.last().is_some_and(|last| last.seq <= run.acked_seq);
    let same_holder = run.worker_id.as_deref() == Some(worker_id) && run.dispatch_epoch == epoch;
    if already_durable && same_holder {
        return Ok(AppendPlan {
            fresh_from: events.len(),
            status: run.status,
            error_code: run.error_code.clone(),
            acked_through: run.acked_seq,
        });
    }
    check_owner(run, worker_id, epoch, now)?;

    let fresh_from = events.iter().take_while(|e| e.seq <= run.acked_seq).count();
    if let Some(first) = events.get(fresh_from)
        && first.seq != run.acked_seq + 1
    {
        return Err(DomainError::SequenceGap {
            acked_through: run.acked_seq,
        });
    }

    let mut status = run.status;
    let mut error_code = run.error_code.clone();
    for (index, sequenced) in events.iter().enumerate().skip(fresh_from) {
        let invalid = |why: &str| {
            Err(DomainError::Validation(format!(
                "event {}: {why}",
                sequenced.seq
            )))
        };
        match &sequenced.event {
            CanonicalEvent::RunStarted { .. } => {
                if status != RunStatus::Dispatched || sequenced.seq != 1 {
                    return invalid("run_started must be the first event of a dispatched run");
                }
                status = RunStatus::Running;
            }
            CanonicalEvent::RunMerged { .. } | CanonicalEvent::RunDropped {} => {
                if status.is_terminal() {
                    return invalid("the run already ended");
                }
                status = if matches!(sequenced.event, CanonicalEvent::RunMerged { .. }) {
                    RunStatus::Merged
                } else {
                    RunStatus::Dropped
                };
            }
            other => {
                if status != RunStatus::Running {
                    return invalid("content before run_started or after the run ended");
                }
                match other {
                    CanonicalEvent::RunCompleted { .. } => status = RunStatus::Completed,
                    CanonicalEvent::RunFailed { code, .. } => {
                        status = RunStatus::Failed;
                        error_code = Some(code.clone().unwrap_or_else(|| "run_failed".to_owned()));
                    }
                    _ => {}
                }
            }
        }
        if status.is_terminal() && index + 1 != events.len() {
            return invalid("events follow the terminal event");
        }
    }
    let acked_through = events
        .last()
        .map_or(run.acked_seq, |last| last.seq.max(run.acked_seq));
    Ok(AppendPlan {
        fresh_from,
        status,
        error_code,
        acked_through,
    })
}

fn validate_batch(events: &[SequencedEvent]) -> Result<(), DomainError> {
    if events.is_empty() || events.len() > EVENTS_BATCH_MAX {
        return Err(DomainError::Validation(format!(
            "a batch holds 1 to {EVENTS_BATCH_MAX} events"
        )));
    }
    if events.windows(2).any(|pair| pair[1].seq != pair[0].seq + 1) {
        return Err(DomainError::Validation(
            "sequence numbers must be consecutive".to_owned(),
        ));
    }
    if events.first().is_some_and(|first| first.seq == 0) {
        return Err(DomainError::Validation(
            "sequence numbers start at 1".to_owned(),
        ));
    }
    let bytes: usize = events
        .iter()
        .map(|e| serde_json::to_string(&e.event).map_or(0, |text| text.len()))
        .sum();
    if bytes > EVENTS_BATCH_BYTES {
        return Err(DomainError::PayloadTooLarge(format!(
            "a batch is at most {EVENTS_BATCH_BYTES} bytes"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(status: RunStatus, acked: u64) -> Run {
        Run {
            id: "r1".to_owned(),
            space_id: "sp".to_owned(),
            session_id: Some("s".to_owned()),
            ticket_id: None,
            attempt: 1,
            prompt: String::new(),
            status,
            worker_id: Some("w1".to_owned()),
            dispatch_epoch: 1,
            lease_expires_at: 1_000,
            acked_seq: acked,
            error_code: None,
            merged_into_run_id: None,
            delivery: None,
            delivery_error: None,
            input_tokens: None,
            output_tokens: None,
            created_at: 0,
            started_at: None,
            completed_at: None,
            updated_at: 0,
        }
    }

    fn started(seq: u64) -> SequencedEvent {
        let event = CanonicalEvent::RunStarted {
            worker_id: "w1".to_owned(),
            session_id: None,
            ticket_id: None,
        };
        SequencedEvent { seq, event }
    }

    fn text(seq: u64) -> SequencedEvent {
        SequencedEvent {
            seq,
            event: CanonicalEvent::AssistantText {
                content: "x".to_owned(),
            },
        }
    }

    fn completed(seq: u64) -> SequencedEvent {
        let event = CanonicalEvent::RunCompleted {
            result_summary: None,
            usage: None,
        };
        SequencedEvent { seq, event }
    }

    #[test]
    fn started_then_content_moves_a_dispatched_run_to_running() {
        let plan = plan_append(
            &run(RunStatus::Dispatched, 0),
            "w1",
            1,
            &[started(1), text(2)],
            10,
        );
        let plan = plan.unwrap();
        assert_eq!(
            (plan.status, plan.acked_through, plan.fresh_from),
            (RunStatus::Running, 2, 0)
        );
    }

    #[test]
    fn duplicates_are_skipped_and_a_gap_is_reported() {
        let running = run(RunStatus::Running, 3);
        let plan = plan_append(&running, "w1", 1, &[text(2), text(3), text(4)], 10).unwrap();
        assert_eq!((plan.fresh_from, plan.acked_through), (2, 4));
        let gap = plan_append(&running, "w1", 1, &[text(5)], 10);
        assert_eq!(gap, Err(DomainError::SequenceGap { acked_through: 3 }));
    }

    #[test]
    fn a_stale_epoch_another_worker_or_an_expired_lease_is_fenced() {
        let running = run(RunStatus::Running, 1);
        assert!(matches!(
            plan_append(&running, "w1", 2, &[text(2)], 10),
            Err(DomainError::Fenced(_))
        ));
        assert!(matches!(
            plan_append(&running, "w2", 1, &[text(2)], 10),
            Err(DomainError::Fenced(_))
        ));
        assert!(matches!(
            plan_append(&running, "w1", 1, &[text(2)], 1_000),
            Err(DomainError::Fenced(_))
        ));
    }

    #[test]
    fn a_retry_of_the_terminal_batch_succeeds_but_new_events_are_fenced() {
        let done = run(RunStatus::Completed, 3);
        assert_eq!(
            plan_append(&done, "w1", 1, &[completed(3)], 5_000)
                .unwrap()
                .acked_through,
            3
        );
        assert!(matches!(
            plan_append(&done, "w1", 1, &[text(4)], 5_000),
            Err(DomainError::Fenced(_))
        ));
    }

    #[test]
    fn content_before_run_started_and_events_after_a_terminal_one_are_invalid() {
        let dispatched = run(RunStatus::Dispatched, 0);
        assert!(matches!(
            plan_append(&dispatched, "w1", 1, &[text(1)], 10),
            Err(DomainError::Validation(_))
        ));
        let running = run(RunStatus::Running, 1);
        let batch = [completed(2), text(3)];
        assert!(matches!(
            plan_append(&running, "w1", 1, &batch, 10),
            Err(DomainError::Validation(_))
        ));
    }

    #[test]
    fn batches_are_bounded_and_consecutive() {
        let running = run(RunStatus::Running, 0);
        assert!(plan_append(&running, "w1", 1, &[], 10).is_err());
        assert!(plan_append(&running, "w1", 1, &[text(1), text(3)], 10).is_err());
        let many: Vec<_> = (1..=EVENTS_BATCH_MAX as u64 + 1).map(text).collect();
        assert!(plan_append(&running, "w1", 1, &many, 10).is_err());
    }

    #[test]
    fn a_failed_run_records_its_code() {
        let failed = SequencedEvent {
            seq: 2,
            event: CanonicalEvent::RunFailed {
                error: "e".to_owned(),
                code: Some("boom".to_owned()),
            },
        };
        let plan = plan_append(&run(RunStatus::Running, 1), "w1", 1, &[failed], 10).unwrap();
        assert_eq!(
            (plan.status, plan.error_code.as_deref()),
            (RunStatus::Failed, Some("boom"))
        );
    }
}
