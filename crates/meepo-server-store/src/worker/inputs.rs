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

async fn mark(conn: &Connection, run: &Run, survivor: &Run, now: i64) -> Result<(), StoreError> {
    let seq = run.acked_seq + 1;
    let event = CanonicalEvent::RunMerged {
        merged_into_run_id: survivor.id.clone(),
    };
    conn.execute(
        "INSERT INTO run_events (run_id, seq, event, created_at) VALUES ($1, $2, $3::json, $4)",
        params![run.id, int(seq), serde_json::to_string(&event)?, now],
    )
    .await?;
    conn.execute(
        "UPDATE runs SET status = 'merged', merged_into_run_id = $2, acked_seq = $3, \
             completed_at = $4, updated_at = $4 WHERE id = $1",
        params![run.id, survivor.id, int(seq), now],
    )
    .await?;
    project_event(conn, run, &event, now).await?;

    Ok(())
}

fn size(dispatch: &RunDispatchParams) -> usize {
    encode_request::<RunDispatch>(&RequestId::Number(i64::MAX), dispatch).len()
}

async fn paused(db: &Connection, run: &Run) -> Result<bool, StoreError> {
    Ok(db
        .one(
            "SELECT EXISTS(SELECT 1 FROM worker_pauses
          WHERE worker_id=$1 AND (space_id='' OR space_id=$2))",
            params![run.worker_id, run.space_id],
            |row| row.get(0),
        )
        .await?)
}

fn pending(db: &Connection) -> Result<crate::db::Statement<'_>, StoreError> {
    Ok(db.statement("SELECT id FROM runs WHERE session_id=$1 AND status='queued' ORDER BY manual_compact DESC,ordinal"))
}

/// Rebuild from attributed events, never by editing text supplied by the user.
/// The queue clock can cross the display threshold even between dispatch attempts.
struct ChatInput<'a> {
    session: &'a str,
    timezone: String,
}

impl<'a> ChatInput<'a> {
    async fn for_run(db: &Connection, run: &'a Run) -> Result<Option<Self>, StoreError> {
        let Some(session) = run.session_id.as_deref() else {
            return Ok(None);
        };
        if message_id_of(&turn_input(db, session, &run.id).await?).is_none() {
            return Ok(None);
        }
        let timezone = match stored_identity(db, session).await? {
            Some(identity) => identity.timezone,
            None => load_space(db, &run.space_id).await?.timezone,
        };
        Ok(Some(Self { session, timezone }))
    }

    async fn render(
        &self,
        db: &Connection,
        run: &Run,
        clock: MessageClock,
    ) -> Result<String, StoreError> {
        let payload = turn_input(db, self.session, &run.id).await?;
        let history = history_context(db, self.session, &self.timezone, Some(&run.id)).await?;
        Ok(compose_prompt(
            &history.text,
            &render_chat_turn(&payload, clock, run.created_at, &self.timezone),
        ))
    }

    async fn dispatch(&self, db: &Connection, run: &Run, now: i64) -> Result<String, StoreError> {
        let mut prompt = self.render(db, run, MessageClock::Dispatch(now)).await?;
        let merged = db.statement(
            "SELECT id FROM runs WHERE session_id=$1 AND merged_into_run_id=$2 AND input_batch IS NULL ORDER BY ordinal",
        );
        for (n, id) in merged
            .map(params![self.session, run.id], |r| r.get::<_, String>(0))
            .await?
            .enumerate()
        {
            let next = load_run(db, &id?).await?;
            let text = self.render(db, &next, MessageClock::Dispatch(now)).await?;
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

/// A missing origin is ordinary service work. An invalid origin must never become service work.
pub(super) async fn requester(db: &Connection, run: &Run) -> Result<Option<Value>, StoreError> {
    let row=db.one("SELECT o.principal,coalesce(m.role,'guest'),
       CASE WHEN o.channel_id IS NULL THEN 'console' ELSE 'chat' END,p.display_name,
       i.principal IS NOT NULL AND NOT EXISTS(SELECT FROM space_suspensions WHERE space_id=$2 AND principal=o.principal)
          AND (o.channel_id IS NOT NULL OR m.role IS NOT NULL)
       FROM access_origins o LEFT JOIN external_identities i ON i.principal=o.principal AND i.generation=o.identity_generation AND NOT i.disabled
       LEFT JOIN space_members m ON m.user_id=o.principal AND m.space_id=$2
       LEFT JOIN im_people p ON p.channel_id=o.channel_id AND p.sender=o.sender
       WHERE o.subject_id=$1",params![run.id,run.space_id],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,Option<String>>(3)?,r.get::<_,bool>(4)?))).await.optional()?;
    Ok(match row {
        Some((principal, role, source, name, true)) => Some(
            serde_json::json!({"principal":principal,"role":role,"source":source,"displayName":name}),
        ),
        Some(_) => None,
        None => Some(serde_json::json!({"source":"system"})),
    })
}

pub(super) async fn finish(
    db: &Connection,
    mut dispatch: RunDispatchParams,
    now: i64,
) -> Result<Option<RunDispatchParams>, StoreError> {
    let run = load_run(db, &dispatch.run_id).await?;
    if run.status != RunStatus::Dispatched || run.dispatch_epoch != dispatch.dispatch_epoch {
        return Ok(None);
    }
    // A claimed ticket has already spent an attempt and cannot absorb new input.
    // Let it drain instead of consuming a retry on a concurrent pause.
    if run.session_id.is_some() && paused(db, &run).await? {
        release_unstarted(db, &run, now).await?;
        return Ok(None);
    }
    let chat = ChatInput::for_run(db, &run).await?;
    if let (Some(chat), DispatchTarget::Turn { prompt, .. }) = (&chat, &mut dispatch.target) {
        *prompt = chat.dispatch(db, &run, dispatch.current_time).await?;
    }
    let Some(actor) = requester(db, &run).await? else {
        fail_held_run(
            db,
            &run,
            "access_revoked",
            "Initiating identity changed",
            now,
        )
        .await?;
        return Ok(None);
    };
    let identity = if let (Some(id), Some(role), Some(source)) = (
        actor["principal"].as_str(),
        actor["role"].as_str(),
        actor["source"].as_str(),
    ) {
        format!("[Requester {id} · {role} · {source}]\n")
    } else {
        String::new()
    };
    let mut used = size(&dispatch) + identity.len() + usize::from(!identity.is_empty());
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
            )
            .await?;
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
        fail_held_run(db, &run, code, message, now).await?;
        return Ok(None);
    }
    let explicit = skill_command(db, &run).await?.is_some();
    let queued = pending(db)?;
    *more_queued = false;
    for candidate in queued
        .map(params![&run.session_id], |row| row.get::<_, String>(0))
        .await?
    {
        let id = &candidate?;
        if !crate::retrieval::mergeable(db, &run.id, id).await?
            && !crate::windows::steer(db, &run.id, id).await?
        {
            *more_queued = true;
            break;
        }
        let next = load_run(db, id).await?;
        if explicit || skill_command(db, &next).await?.is_some() {
            *more_queued = true;
            break;
        }
        let info = turn_brief(db, id, &next.session_id).await?;
        let count = merged_source_ids.len();
        let prefix = if count == 1 { FIRST } else { "" };
        let text = match &chat {
            Some(chat) => {
                chat.render(db, &next, MessageClock::Dispatch(dispatch.current_time))
                    .await?
            }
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
        mark(db, &next, &run, now).await?;
        used += extra;
        prompt.insert_str(0, prefix);
        prompt.push_str(&suffix);
        attachments.extend(info.attachments);
        merged_source_ids.extend(info.merged_source_ids);
    }
    if *prompt != run.prompt {
        db.execute(
            "UPDATE runs SET prompt=$2 WHERE id=$1",
            params![run.id, *prompt],
        )
        .await?;
    }
    prompt.insert_str(0, &identity);
    if size(&dispatch) > FRAME_BYTES {
        return Err(DomainError::Internal("Dispatch accounting mismatch".into()).into());
    }
    Ok(Some(dispatch))
}

pub(super) async fn input_pending(
    db: &Connection,
    worker: &str,
    request: InputPendingParams,
    now: i64,
) -> Result<bool, StoreError> {
    let run = load_run(db, &request.run_id).await?;
    check_owner(&run, worker, request.dispatch_epoch, now)?;
    if run.status != RunStatus::Running
        || run.session_id.is_none()
        || crate::retrieval::isolated(db, &run.id).await?
        || paused(db, &run).await?
    {
        return Ok(false);
    }
    Ok(!mergeable_prefix(db, &run, true).await?.is_empty())
}

pub(super) async fn take(
    db: &Connection,
    worker: &str,
    request: TakeInputParams,
    now: i64,
) -> Result<Vec<String>, StoreError> {
    let run = load_run(db, &request.run_id).await?;
    check_owner(&run, worker, request.dispatch_epoch, now)?;
    if run.status != RunStatus::Running
        || run.session_id.is_none()
        || crate::retrieval::isolated(db, &run.id).await?
    {
        return Err(DomainError::Fenced("Not an interactive turn".into()).into());
    }
    if request.batch_id.is_empty() || request.batch_id.len() > 64 {
        return Err(DomainError::Validation("Invalid batch".into()).into());
    }
    let stmt = db.statement(
        "SELECT prompt FROM (SELECT prompt, ordinal FROM runs WHERE merged_into_run_id=$1 AND input_batch=$2
         UNION ALL SELECT prompt, 0 FROM event_corrections WHERE run_id=$1 AND batch_id=$2) inputs ORDER BY ordinal",
    );
    let mut result = stmt
        .map(params![run.id, request.batch_id], |r| r.get(0))
        .await?
        .collect::<crate::db::Result<Vec<String>>>()?;
    if !result.is_empty() || paused(db, &run).await? {
        return Ok(result);
    }
    for (next, text) in mergeable_prefix(db, &run, false).await? {
        mark(db, &next, &run, now).await?;
        db.execute(
            "UPDATE runs SET input_batch=$2, prompt=$3 WHERE id=$1",
            params![next.id, request.batch_id, text],
        )
        .await?;
        result.push(text);
    }
    if result.is_empty()
        && request.finishing
        && let Some(text) = crate::events::correction(db, &run, &request.batch_id, now).await?
    {
        result.push(text);
    }
    Ok(result)
}

// A hint must respect the same FIFO barriers as delivery. Only take() commits the merge.
async fn mergeable_prefix(
    db: &Connection,
    run: &Run,
    first_only: bool,
) -> Result<Vec<(Run, String)>, StoreError> {
    let mut selected = Vec::new();
    let queued = pending(db)?;
    let mut ids = queued
        .map(params![&run.session_id], |row| row.get::<_, String>(0))
        .await?
        .peekable();
    if ids.peek().is_none() || skill_command(db, run).await?.is_some() {
        return Ok(selected);
    }
    let chat = ChatInput::for_run(db, run).await?;
    let mut left = MESSAGE_TEXT_BYTES;
    for candidate in ids {
        let id = candidate?;
        if !crate::retrieval::mergeable(db, &run.id, &id).await?
            && !crate::windows::steer(db, &run.id, &id).await?
            && !crate::events::steer(db, &run.id, &id).await?
        {
            break;
        }
        let next = load_run(db, &id).await?;
        if skill_command(db, &next).await?.is_some() {
            break;
        }
        let text = match &chat {
            Some(chat) => chat.render(db, &next, MessageClock::Standalone).await?,
            None => next.prompt.clone(),
        };
        let encoded = serde_json::to_vec(&text)?.len() + 1;
        if encoded > left
            || !turn_brief(db, &id, &next.session_id)
                .await?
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
