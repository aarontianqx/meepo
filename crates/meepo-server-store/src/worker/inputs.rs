//! Merge a contiguous queue prefix only after the final model and tools are known.
use super::*;
use crate::rows::history_context;
use meepo_core::{MessageClock, render_chat_turn};
use meepo_protocol::dispatch::{DispatchTarget, RunDispatchParams};
use meepo_protocol::jsonrpc::{RequestId, encode_request};
use meepo_protocol::limits::{FRAME_BYTES, MESSAGE_TEXT_BYTES, TURN_ATTACHMENTS};
use meepo_protocol::method::RunDispatch;
use meepo_protocol::notice::{InputPendingParams, TakeInputParams};
use meepo_server_domain::compose_prompt;

fn mark(conn: &Connection, run: &Run, survivor: &Run, now: i64) -> Result<(), StoreError> {
    let seq = run.acked_seq + 1;
    let event = CanonicalEvent::RunMerged {
        merged_into_run_id: survivor.id.clone(),
    };
    conn.execute(
        "INSERT INTO run_events (run_id, seq, event, created_at) VALUES (?1, ?2, ?3, ?4)",
        params![run.id, int(seq), serde_json::to_string(&event)?, now],
    )?;
    conn.execute(
        "UPDATE runs SET status = 'merged', merged_into_run_id = ?2, acked_seq = ?3, \
             completed_at = ?4, updated_at = ?4 WHERE id = ?1",
        params![run.id, survivor.id, int(seq), now],
    )?;
    project_event(conn, run, &event, now)?;

    Ok(())
}

fn size(dispatch: &RunDispatchParams) -> usize {
    encode_request::<RunDispatch>(&RequestId::Number(i64::MAX), dispatch).len()
}

fn paused(db: &Connection, run: &Run) -> Result<bool, StoreError> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM worker_pauses
          WHERE worker_id=?1 AND (space_id='' OR space_id=?2))",
        params![run.worker_id, run.space_id],
        |row| row.get(0),
    )?)
}

fn pending(db: &Connection) -> Result<rusqlite::Statement<'_>, StoreError> {
    Ok(db.prepare("SELECT id FROM runs WHERE session_id=?1 AND status='queued' ORDER BY manual_compact DESC,rowid")?)
}

/// Rebuild from attributed events, never by editing text supplied by the user.
/// The queue clock can cross the display threshold even between dispatch attempts.
struct ChatInput<'a> {
    session: &'a str,
    timezone: String,
}

impl<'a> ChatInput<'a> {
    fn for_run(db: &Connection, run: &'a Run) -> Result<Option<Self>, StoreError> {
        let Some(session) = run.session_id.as_deref() else {
            return Ok(None);
        };
        if message_id_of(&turn_input(db, session, &run.id)?).is_none() {
            return Ok(None);
        }
        let timezone = match stored_identity(db, session)? {
            Some(identity) => identity.timezone,
            None => load_space(db, &run.space_id)?.timezone,
        };
        Ok(Some(Self { session, timezone }))
    }

    fn render(
        &self,
        db: &Connection,
        run: &Run,
        clock: MessageClock,
    ) -> Result<String, StoreError> {
        let payload = turn_input(db, self.session, &run.id)?;
        let history = history_context(db, self.session, &self.timezone, Some(&run.id))?;
        Ok(compose_prompt(
            &history.text,
            &render_chat_turn(&payload, clock, run.created_at, &self.timezone),
        ))
    }

    fn dispatch(&self, db: &Connection, run: &Run, now: i64) -> Result<String, StoreError> {
        let mut prompt = self.render(db, run, MessageClock::Dispatch(now))?;
        let mut merged = db.prepare(
            "SELECT id FROM runs WHERE session_id=?1 AND merged_into_run_id=?2 AND input_batch IS NULL ORDER BY rowid",
        )?;
        for (n, id) in merged
            .query_map(params![self.session, run.id], |r| r.get::<_, String>(0))?
            .enumerate()
        {
            let next = load_run(db, &id?)?;
            let text = self.render(db, &next, MessageClock::Dispatch(now))?;
            if n == 0 {
                prompt.insert_str(0, FIRST);
            }
            prompt.push_str(&queued_suffix(n + 2, &text));
        }
        Ok(prompt)
    }
}

const FIRST: &str = "[queued message 1]\n";
fn queued_suffix(index: usize, text: &str) -> String {
    format!("\n\n[queued message {index}]\n{text}")
}

pub(super) fn finish(
    db: &Connection,
    mut dispatch: RunDispatchParams,
    now: i64,
) -> Result<Option<RunDispatchParams>, StoreError> {
    let run = load_run(db, &dispatch.run_id)?;
    if run.status != RunStatus::Dispatched || run.dispatch_epoch != dispatch.dispatch_epoch {
        return Ok(None);
    }
    // A claimed ticket has already spent an attempt and cannot absorb new input.
    // Let it drain instead of consuming a retry on a concurrent pause.
    if run.session_id.is_some() && paused(db, &run)? {
        release_unstarted(db, &run, now)?;
        return Ok(None);
    }
    let chat = ChatInput::for_run(db, &run)?;
    if let (Some(chat), DispatchTarget::Turn { prompt, .. }) = (&chat, &mut dispatch.target) {
        *prompt = chat.dispatch(db, &run, dispatch.current_time)?;
    }
    let mut used = size(&dispatch);
    let DispatchTarget::Turn {
        prompt,
        attachments,
        merged_source_ids,
        more_queued,
        ..
    } = &mut dispatch.target
    else {
        if used > FRAME_BYTES {
            fail_held_run(
                db,
                &run,
                "dispatch_too_large",
                "Ticket or configuration exceeds the dispatch limit",
                now,
            )?;
            return Ok(None);
        }
        return Ok(Some(dispatch));
    };
    if used > FRAME_BYTES || attachments.len() > TURN_ATTACHMENTS {
        prompt.clear();
        attachments.clear();
        merged_source_ids.clear();
        let (code, message) = if size(&dispatch) > FRAME_BYTES {
            (
                "configuration_too_large",
                "Model and tool configuration exceeds the frame limit",
            )
        } else {
            ("input_too_large", "Split this input or send a file")
        };
        fail_held_run(db, &run, code, message, now)?;
        return Ok(None);
    }
    let explicit = skill_command(db, &run)?.is_some();
    let mut queued = pending(db)?;
    *more_queued = false;
    for candidate in queued.query_map([&run.session_id], |row| row.get::<_, String>(0))? {
        let id = &candidate?;
        if !crate::retrieval::mergeable(db, &run.id, id)? {
            *more_queued = true;
            break;
        }
        let next = load_run(db, id)?;
        if explicit || skill_command(db, &next)?.is_some() {
            *more_queued = true;
            break;
        }
        let info = turn_brief(db, id, &next.session_id)?;
        let count = merged_source_ids.len();
        let prefix = if count == 1 { FIRST } else { "" };
        let text = match &chat {
            Some(chat) => chat.render(db, &next, MessageClock::Dispatch(dispatch.current_time))?,
            None => next.prompt.clone(),
        };
        let suffix = queued_suffix(count + 1, &text);
        // Encoded string contents and the exact array deltas, including commas and
        // the field name when the first attachment is added.
        let extra = serde_json::to_vec(&prefix)?.len() - 2 + serde_json::to_vec(&suffix)?.len() - 2
            + serde_json::to_vec(&info.merged_source_ids)?.len()
            - 1
            + if info.attachments.is_empty() {
                0
            } else if attachments.is_empty() {
                r#","attachments":"#.len() + serde_json::to_vec(&info.attachments)?.len()
            } else {
                serde_json::to_vec(&info.attachments)?.len() - 1
            };
        if used + extra > FRAME_BYTES
            || attachments.len() + info.attachments.len() > TURN_ATTACHMENTS
        {
            *more_queued = true;
            break;
        }
        mark(db, &next, &run, now)?;
        used += extra;
        prompt.insert_str(0, prefix);
        prompt.push_str(&suffix);
        attachments.extend(info.attachments);
        merged_source_ids.extend(info.merged_source_ids);
    }
    if *prompt != run.prompt {
        db.execute(
            "UPDATE runs SET prompt=?2 WHERE id=?1",
            params![run.id, *prompt],
        )?;
    }
    if size(&dispatch) > FRAME_BYTES {
        return Err(DomainError::Internal("Dispatch accounting mismatch".into()).into());
    }
    Ok(Some(dispatch))
}

pub(super) fn input_pending(
    db: &Connection,
    worker: &str,
    request: InputPendingParams,
    now: i64,
) -> Result<bool, StoreError> {
    let run = load_run(db, &request.run_id)?;
    check_owner(&run, worker, request.dispatch_epoch, now)?;
    if run.status != RunStatus::Running
        || run.session_id.is_none()
        || crate::retrieval::isolated(db, &run.id)?
        || paused(db, &run)?
    {
        return Ok(false);
    }
    Ok(!mergeable_prefix(db, &run, true)?.is_empty())
}

pub(super) fn take(
    db: &Connection,
    worker: &str,
    request: TakeInputParams,
    now: i64,
) -> Result<Vec<String>, StoreError> {
    let run = load_run(db, &request.run_id)?;
    check_owner(&run, worker, request.dispatch_epoch, now)?;
    if run.status != RunStatus::Running
        || run.session_id.is_none()
        || crate::retrieval::isolated(db, &run.id)?
    {
        return Err(DomainError::Fenced("Not an interactive turn".into()).into());
    }
    if request.batch_id.is_empty() || request.batch_id.len() > 64 {
        return Err(DomainError::Validation("Invalid batch".into()).into());
    }
    let mut stmt = db.prepare(
        "SELECT prompt FROM runs WHERE merged_into_run_id=?1 AND input_batch=?2 ORDER BY rowid",
    )?;
    let mut result = stmt
        .query_map(params![run.id, request.batch_id], |r| r.get(0))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    if !result.is_empty() || paused(db, &run)? {
        return Ok(result);
    }
    for (next, text) in mergeable_prefix(db, &run, false)? {
        mark(db, &next, &run, now)?;
        db.execute(
            "UPDATE runs SET input_batch=?2, prompt=?3 WHERE id=?1",
            params![next.id, request.batch_id, text],
        )?;
        result.push(text);
    }
    Ok(result)
}

// A hint must respect the same FIFO barriers as delivery. Only take() commits the merge.
fn mergeable_prefix(
    db: &Connection,
    run: &Run,
    first_only: bool,
) -> Result<Vec<(Run, String)>, StoreError> {
    let mut selected = Vec::new();
    let mut queued = pending(db)?;
    let mut ids = queued
        .query_map([&run.session_id], |row| row.get::<_, String>(0))?
        .peekable();
    if ids.peek().is_none() || skill_command(db, run)?.is_some() {
        return Ok(selected);
    }
    let chat = ChatInput::for_run(db, run)?;
    let mut left = MESSAGE_TEXT_BYTES;
    for candidate in ids {
        let id = candidate?;
        if !crate::retrieval::mergeable(db, &run.id, &id)? {
            break;
        }
        let next = load_run(db, &id)?;
        if skill_command(db, &next)?.is_some() {
            break;
        }
        let text = match &chat {
            Some(chat) => chat.render(db, &next, MessageClock::Standalone)?,
            None => next.prompt.clone(),
        };
        let encoded = serde_json::to_vec(&text)?.len() + 1;
        if encoded > left
            || !turn_brief(db, &id, &next.session_id)?
                .attachments
                .is_empty()
        {
            break;
        }
        left -= encoded;
        selected.push((next, text));
        if first_only {
            break;
        }
    }
    Ok(selected)
}
