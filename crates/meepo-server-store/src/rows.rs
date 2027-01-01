//! Row mapping and the small queries shared by the port implementations.

use crate::db::{Connection, OptionalExtension, Row, params};
use meepo_core::{
    DomainError, Run, RunStatus, Session, SessionEvent, SessionKind, SessionStatus, Space,
    SpaceModel, new_id,
};
use meepo_protocol::events::CanonicalEvent;
use meepo_server_domain::{StoredHistory, Turn, compose_prompt, render_context};
use serde_json::{Map, Value};

use crate::error::StoreError;

/// Sequence numbers are `u64` in the domain and `BIGINT` in PostgreSQL.
pub fn int(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

/// The inverse of [`int`] for values the store wrote itself.
pub fn uint(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

pub const RUN_COLUMNS: &str = "id, space_id, session_id, ticket_id, attempt, prompt, status, \
     worker_id, dispatch_epoch, lease_expires_at, acked_seq, error_code, input_tokens, \
     output_tokens, created_at, started_at, completed_at, updated_at, merged_into_run_id,delivery,delivery_error";

pub fn run_from_row(row: &Row) -> crate::db::Result<Run> {
    let status: String = row.get(6)?;
    Ok(Run {
        id: row.get(0)?,
        space_id: row.get(1)?,
        session_id: row.get(2)?,
        ticket_id: row.get(3)?,
        attempt: row.get(4)?,
        prompt: row.get(5)?,
        status: RunStatus::parse(&status).unwrap_or(RunStatus::Failed),
        worker_id: row.get(7)?,
        dispatch_epoch: row.get(8)?,
        lease_expires_at: row.get(9)?,
        acked_seq: uint(row.get(10)?),
        error_code: row.get(11)?,
        input_tokens: row.get::<_, Option<i64>>(12)?.map(uint),
        output_tokens: row.get::<_, Option<i64>>(13)?.map(uint),
        created_at: row.get(14)?,
        started_at: row.get(15)?,
        completed_at: row.get(16)?,
        updated_at: row.get(17)?,
        merged_into_run_id: row.get(18)?,
        delivery: row.get(19)?,
        delivery_error: row.get(20)?,
    })
}

pub async fn load_run(conn: &Connection, run_id: &str) -> Result<Run, StoreError> {
    let sql = format!("SELECT {RUN_COLUMNS} FROM runs WHERE id = $1");
    conn.one(&sql, params![run_id], run_from_row)
        .await
        .optional()?
        .ok_or_else(|| DomainError::NotFound(format!("run {run_id}")).into())
}

pub const SPACE_COLUMNS: &str = "id, name, model_id, thinking_level, description, instructions, \
     timezone, bound_worker_id, required_tags, \
     created_at, updated_at";

pub fn space_from_row(row: &Row) -> crate::db::Result<Space> {
    let (model_id, thinking_level): (Option<String>, Option<String>) = (row.get(2)?, row.get(3)?);
    let tags: String = row.get(8)?;
    Ok(Space {
        id: row.get(0)?,
        name: row.get(1)?,
        model: (model_id.is_some() || thinking_level.is_some()).then_some(SpaceModel {
            model_id,
            thinking_level,
        }),
        description: row.get(4)?,
        instructions: row.get(5)?,
        timezone: row.get(6)?,
        bound_worker_id: row.get(7)?,
        required_tags: serde_json::from_str(&tags).unwrap_or_default(),
        created_at: row.get(9)?,
        updated_at: row.get(10)?,
    })
}

pub async fn load_space(conn: &Connection, space_id: &str) -> Result<Space, StoreError> {
    conn.one(
        &format!("SELECT {SPACE_COLUMNS} FROM spaces WHERE id = $1"),
        params![space_id],
        space_from_row,
    )
    .await
    .optional()?
    .ok_or_else(|| DomainError::NotFound(format!("space {space_id}")).into())
}

/// A session's columns, with its status derived from its runs.
pub const SESSION_COLUMNS: &str = "id, space_id, kind, channel_id, chat_id, thread_id, \
     bound_worker_id, created_at, last_active_at, \
     CASE WHEN closed_at IS NOT NULL THEN 'closed' \
          WHEN EXISTS (SELECT 1 FROM runs r WHERE r.session_id = sessions.id \
                       AND r.status IN ('queued', 'dispatched', 'running')) THEN 'active' \
          ELSE 'idle' END, \
     anchor_message_id, prewarm_card_id";

pub fn session_from_row(row: &Row) -> crate::db::Result<Session> {
    let kind: String = row.get(2)?;
    let status: String = row.get(9)?;
    Ok(Session {
        id: row.get(0)?,
        space_id: row.get(1)?,
        kind: SessionKind::parse(&kind).unwrap_or(SessionKind::Main),
        channel_id: row.get(3)?,
        chat_id: row.get(4)?,
        thread_id: row.get(5)?,
        bound_worker_id: row.get(6)?,
        status: SessionStatus::parse(&status).unwrap_or(SessionStatus::Idle),
        created_at: row.get(7)?,
        last_active_at: row.get(8)?,
        anchor_message_id: row.get(10)?,
        prewarm_card_id: row.get(11)?,
    })
}

pub async fn load_session(conn: &Connection, session_id: &str) -> Result<Session, StoreError> {
    conn.one(
        &format!("SELECT {SESSION_COLUMNS} FROM sessions WHERE id = $1"),
        params![session_id],
        session_from_row,
    )
    .await
    .optional()?
    .ok_or_else(|| DomainError::NotFound(format!("session {session_id}")).into())
}

/// Appends an entry to the session's transcript and marks the session active at `now`.
pub async fn append_session_event(
    conn: &Connection,
    session_id: &str,
    kind: &str,
    payload: &Value,
    run_id: Option<&str>,
    now: i64,
) -> Result<SessionEvent, StoreError> {
    let seq: i64 = conn
        .one(
            "INSERT INTO session_events (session_id, seq, type, payload, run_id, created_at)
         VALUES ($1, COALESCE((SELECT MAX(seq) FROM session_events WHERE session_id = $1), 0) + 1,
                 $2, $3::json, $4, $5) RETURNING seq",
            params![session_id, kind, payload.to_string(), run_id, now],
            |row| row.get(0),
        )
        .await?;
    conn.execute(
        "UPDATE sessions SET last_active_at = greatest(last_active_at, $2) WHERE id = $1",
        params![session_id, now],
    )
    .await?;
    crate::session::index::preview(conn, session_id, kind, payload).await?;
    Ok(SessionEvent {
        seq: uint(seq),
        kind: kind.to_owned(),
        payload: payload.clone(),
        timestamp: now,
        run_id: run_id.map(str::to_owned),
    })
}

/// Records a run event in the transcript of its session, as the console shows it. A ticket
/// attempt has no session; its events are only kept with the run.
pub async fn project_event(
    conn: &Connection,
    run: &Run,
    event: &CanonicalEvent,
    now: i64,
) -> Result<(), StoreError> {
    let Some(session_id) = run.session_id.as_deref() else {
        return Ok(());
    };
    if matches!(
        event,
        CanonicalEvent::RunMetric { .. } | CanonicalEvent::Subagent { .. }
    ) {
        return Ok(());
    }
    // The serialized form is `{"type": ..., <camelCase fields>}`: the type moves out, the rest
    // is the payload.
    let Value::Object(mut fields) = serde_json::to_value(event)? else {
        return Ok(());
    };
    let kind = match fields.remove("type") {
        Some(Value::String(kind)) => kind,
        _ => return Ok(()),
    };
    // Context notes are system notes in the transcript.
    let kind = if kind == "context_note" {
        "system_note".to_owned()
    } else {
        kind
    };
    append_session_event(
        conn,
        session_id,
        &kind,
        &Value::Object(fields),
        Some(&run.id),
        now,
    )
    .await?;
    Ok(())
}

/// Appends the turn to the session's transcript and queues a run for it. The run's prompt starts
/// with what was imported into the session since the previous turn.
pub async fn queue_turn(
    conn: &Connection,
    session: &Session,
    turn: &Turn,
    now: i64,
) -> Result<(SessionEvent, Run), StoreError> {
    let timezone = match crate::worker::stored_identity(conn, &session.id).await? {
        Some(i) => i.timezone,
        None => load_space(conn, &session.space_id).await?.timezone,
    };
    let context = history_context(conn, &session.id, &timezone, None).await?;
    enqueue(conn, session, turn, now, Some(context)).await
}

/// A publication runs outside the session journal. Leave imported history
/// pending until a normal turn can actually consume it.
pub(crate) async fn queue_publication(
    conn: &Connection,
    session: &Session,
    turn: &Turn,
    now: i64,
) -> Result<(SessionEvent, Run), StoreError> {
    enqueue(conn, session, turn, now, None).await
}

async fn enqueue(
    conn: &Connection,
    session: &Session,
    turn: &Turn,
    now: i64,
    context: Option<PendingContext>,
) -> Result<(SessionEvent, Run), StoreError> {
    let (kind, payload, prompt) = turn.event_and_prompt();
    let run_id = new_id("run");
    let prompt = match &context {
        Some(context) => compose_prompt(&context.text, &prompt),
        None => prompt,
    };
    conn.execute(
        "INSERT INTO runs (id, space_id, session_id, prompt, status, created_at, updated_at)
         VALUES ($1, $2, $3, $4, 'queued', $5, $5)",
        params![run_id, session.space_id, session.id, prompt, now],
    )
    .await?;
    if let Some(context) = context {
        conn.execute(
            "UPDATE session_events SET delivered_run_id = $2 WHERE session_id = $1 AND seq <= $3 \
         AND history_only = TRUE AND delivered_run_id IS NULL",
            params![session.id, run_id, int(context.through_seq)],
        )
        .await?;
    }
    if let Turn::User {
        author_id,
        generation,
        ..
    }
    | Turn::ConsoleNote {
        author_id,
        generation,
        ..
    } = turn
    {
        if !conn
            .one(
                "SELECT window_visible(window_id,$2) FROM sessions WHERE id=$1",
                params![session.id, author_id],
                |r| r.get::<_, bool>(0),
            )
            .await?
        {
            return Err(DomainError::Unauthorized("conversation unavailable".into()).into());
        }
        if matches!(
            turn,
            Turn::ConsoleNote {
                sync_reply: true,
                ..
            }
        ) {
            if session.channel_id.is_none() {
                return Err(DomainError::Validation("No IM destination".into()).into());
            }
            conn.execute(
                "UPDATE runs SET final_only=TRUE WHERE id=$1",
                params![run_id],
            )
            .await?;
        } else if session.channel_id.is_some() {
            conn.execute("UPDATE runs SET delivery=NULL WHERE id=$1", params![run_id])
                .await?;
        }
        crate::retrieval::delegate(
            conn,
            &session.space_id,
            &run_id,
            meepo_server_domain::Initiator::Console(author_id.clone(), generation.clone()),
        )
        .await?;
    }
    let event = append_session_event(conn, &session.id, kind, &payload, Some(&run_id), now).await?;
    Ok((event, load_run(conn, &run_id).await?))
}

/// History assigned to one input, or still pending when it is first queued.
pub(crate) struct PendingContext {
    pub(crate) text: String,
    through_seq: u64,
}

pub(crate) async fn history_context(
    conn: &Connection,
    session_id: &str,
    timezone: &str,
    delivered_to: Option<&str>,
) -> Result<PendingContext, StoreError> {
    let statement = conn.statement(
        "SELECT seq, type, payload, created_at FROM session_events \
         WHERE session_id = $1 AND history_only = TRUE AND delivered_run_id IS NOT DISTINCT FROM $2 ORDER BY seq DESC LIMIT $3",
    );
    let mut rows = statement
        .map(
            params![
                session_id,
                delivered_to,
                meepo_server_domain::PENDING_CONTEXT_MESSAGES as i64 + 1
            ],
            |row| {
                let payload: String = row.get(2)?;
                Ok((
                    uint(row.get(0)?),
                    StoredHistory {
                        kind: row.get(1)?,
                        payload: serde_json::from_str(&payload).unwrap_or(Value::Null),
                        recorded_at: row.get(3)?,
                    },
                ))
            },
        )
        .await?
        .collect::<crate::db::Result<Vec<_>>>()?;
    rows.reverse();
    let through_seq = rows.last().map_or(0, |(seq, _)| *seq);
    let entries: Vec<StoredHistory> = rows.into_iter().map(|(_, entry)| entry).collect();
    Ok(PendingContext {
        text: render_context(&entries, timezone),
        through_seq,
    })
}

pub fn session_event_from_row(row: &Row) -> crate::db::Result<SessionEvent> {
    let payload: String = row.get(2)?;
    Ok(SessionEvent {
        seq: uint(row.get(0)?),
        kind: row.get(1)?,
        payload: serde_json::from_str(&payload).unwrap_or(Value::Object(Map::new())),
        timestamp: row.get(3)?,
        run_id: row.get(4)?,
    })
}

/// Moves a run to `status`, clearing its worker when it goes back to the queue.
pub async fn set_status(
    conn: &Connection,
    run_id: &str,
    status: RunStatus,
    error_code: Option<&str>,
    now: i64,
) -> Result<(), StoreError> {
    let worker_cleared = status == RunStatus::Queued;
    conn.execute(
        "UPDATE runs SET status = $2, error_code = COALESCE($3, error_code), updated_at = $4, \
         worker_id = CASE WHEN $5 THEN NULL ELSE worker_id END, \
         started_at = CASE WHEN $2 = 'running' AND started_at IS NULL THEN $4 ELSE started_at END, \
         completed_at = CASE WHEN $2 IN ('completed', 'failed', 'merged', 'dropped') \
                             THEN $4 ELSE completed_at END \
         WHERE id = $1",
        params![run_id, status.as_str(), error_code, now, worker_cleared],
    )
    .await?;
    Ok(())
}

/// A deadline wins over later stop and rebind requests even before the next lease sweep.
pub(crate) async fn deadline_passed(
    conn: &Connection,
    run: &Run,
    now: i64,
) -> Result<bool, StoreError> {
    if run.lease_expires_at > now {
        return Ok(false);
    }
    // An earlier lease loss still owns the outcome if the sweep ran late.
    Ok(conn.one(
        "SELECT deadline_at IS NOT NULL AND deadline_at<=$2 AND coalesce(recover_until,lease_expires_at)>=deadline_at
           FROM runs WHERE id=$1",
        params![run.id, now],
        |r| r.get(0),
    ).await?)
}

/// Ends a run the server gave up on: failed with `code`, and a `run_failed` event after the last
/// durable one so the event log is complete without the worker's cooperation.
pub async fn fail_run(
    conn: &Connection,
    run: &Run,
    code: &str,
    message: &str,
    now: i64,
) -> Result<(), StoreError> {
    let (code, message) = if deadline_passed(conn, run, now).await? {
        ("timeout", "Run deadline exceeded")
    } else {
        (code, message)
    };
    let seq = run.acked_seq + 1;
    let event = CanonicalEvent::RunFailed {
        error: message.to_owned(),
        code: Some(code.to_owned()),
    };
    conn.execute(
        "INSERT INTO run_events (run_id, seq, event, created_at) VALUES ($1, $2, $3::json, $4)",
        params![run.id, int(seq), serde_json::to_string(&event)?, now],
    )
    .await?;
    conn.execute(
        "UPDATE runs SET status = 'failed', error_code = $2, acked_seq = $3, completed_at = $4, \
         updated_at = $4 WHERE id = $1",
        params![run.id, code, int(seq), now],
    )
    .await?;
    project_event(conn, run, &event, now).await
}

/// Ends a queued run nobody will execute: dropped, with a `run_dropped` event.
pub async fn drop_run(conn: &Connection, run: &Run, now: i64) -> Result<(), StoreError> {
    let seq = run.acked_seq + 1;
    let event = CanonicalEvent::RunDropped {};
    conn.execute(
        "INSERT INTO run_events (run_id, seq, event, created_at) VALUES ($1, $2, $3::json, $4)",
        params![run.id, int(seq), serde_json::to_string(&event)?, now],
    )
    .await?;
    conn.execute(
        "UPDATE runs SET status = 'dropped', acked_seq = $2, completed_at = $3, updated_at = $3 \
         WHERE id = $1",
        params![run.id, int(seq), now],
    )
    .await?;
    project_event(conn, run, &event, now).await
}
