//! Merge a contiguous queue prefix only after the final model and tools are known.
use super::*;
use meepo_protocol::dispatch::{DispatchTarget, RunDispatchParams};
use meepo_protocol::jsonrpc::{RequestId, encode_request};
use meepo_protocol::limits::{FRAME_BYTES, MESSAGE_TEXT_BYTES, TURN_ATTACHMENTS};
use meepo_protocol::method::RunDispatch;
use meepo_protocol::notice::TakeInputParams;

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
    Ok(db.prepare("SELECT id FROM runs WHERE session_id=?1 AND status='queued' ORDER BY rowid")?)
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
    let mut added = 0;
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
        let prefix = if count == 1 {
            "[queued message 1]\n"
        } else {
            ""
        };
        let suffix = format!("\n\n[queued message {}]\n{}", count + 1, next.prompt);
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
        added += 1;
    }
    if added > 0 {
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
    let mut left = MESSAGE_TEXT_BYTES;
    let explicit = skill_command(db, &run)?.is_some();
    let mut queued = pending(db)?;
    for candidate in queued.query_map([&run.session_id], |row| row.get::<_, String>(0))? {
        let id = candidate?;
        if !crate::retrieval::mergeable(db, &run.id, &id)? {
            break;
        }
        let next = load_run(db, &id)?;
        if explicit || skill_command(db, &next)?.is_some() {
            break;
        }
        let encoded = serde_json::to_vec(&next.prompt)?.len() + 1;
        if encoded > left
            || !turn_brief(db, &id, &next.session_id)?
                .attachments
                .is_empty()
        {
            break;
        }
        left -= encoded;
        mark(db, &next, &run, now)?;
        db.execute(
            "UPDATE runs SET input_batch=?2 WHERE id=?1",
            params![id, request.batch_id],
        )?;
        result.push(next.prompt);
    }
    Ok(result)
}
