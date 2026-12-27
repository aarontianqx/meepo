//! Tickets: creation, the operator's controls, and the transitions the run lifecycle causes.

use async_trait::async_trait;
use meepo_core::{
    DomainError, MAX_TICKET_ATTEMPTS, Run, RunStatus, SessionEvent, SessionStatus, Space,
    StoredEvent, TICKET_UNCLAIMED_MS, Ticket, TicketResult, TicketStatus, new_id,
};
use meepo_server_domain::{
    Fallout, Interrupted, NewTicket, Retry, TicketAttempt, TicketStore, Turn, WebhookKey,
    is_reported, normalize_new_ticket, receipt_text, retry_decision,
};
use rusqlite::{Connection, OptionalExtension, params, params_from_iter};

use crate::error::StoreError;
use crate::rows::{
    RUN_COLUMNS, append_session_event, fail_run, load_session, load_space, queue_turn,
    run_from_row, uint,
};
use crate::store::SqliteStore;

const TICKET_COLUMNS: &str = "id, space_id, title, objective, context_summary, required_tags, \
     origin_session_id, idempotent, status, attempt, terminal_reason, assigned_worker_id, \
     result_summary, pending_since, created_at, updated_at, completed_at";

fn ticket_from_row(row: &rusqlite::Row) -> rusqlite::Result<Ticket> {
    let tags: String = row.get(5)?;
    let status: String = row.get(8)?;
    let summary: Option<String> = row.get(12)?;
    Ok(Ticket {
        id: row.get(0)?,
        space_id: row.get(1)?,
        title: row.get(2)?,
        objective: row.get(3)?,
        context_summary: row.get(4)?,
        required_tags: serde_json::from_str(&tags).unwrap_or_default(),
        origin_session_id: row.get(6)?,
        idempotent: row.get(7)?,
        status: TicketStatus::parse(&status).unwrap_or(TicketStatus::Failed),
        attempt: row.get(9)?,
        terminal_reason: row.get(10)?,
        assigned_worker_id: row.get(11)?,
        result: summary.map(|summary| TicketResult { summary }),
        pending_since: row.get(13)?,
        created_at: row.get(14)?,
        updated_at: row.get(15)?,
        completed_at: row.get(16)?,
    })
}

pub(crate) fn load_ticket(conn: &Connection, ticket_id: &str) -> Result<Ticket, StoreError> {
    conn.query_row(
        &format!("SELECT {TICKET_COLUMNS} FROM tickets WHERE id = ?1"),
        [ticket_id],
        ticket_from_row,
    )
    .optional()?
    .ok_or_else(|| DomainError::NotFound(format!("ticket {ticket_id}")).into())
}

/// Inserts a `pending` ticket; its origin session, if any, must belong to the space.
pub(crate) fn insert_ticket(
    conn: &Connection,
    new: &NewTicket,
    space: &Space,
    now: i64,
) -> Result<Ticket, StoreError> {
    if let Some(origin) = &new.origin_session_id
        && load_session(conn, origin)?.space_id != space.id
    {
        return Err(DomainError::Validation(
            "the origin session belongs to another space".to_owned(),
        )
        .into());
    }
    let tags = new
        .required_tags
        .clone()
        .unwrap_or_else(|| space.required_tags.clone());
    let id = new_id("tkt");
    conn.execute(
        "INSERT INTO tickets (id, space_id, title, objective, context_summary, required_tags, \
         origin_session_id, idempotent, status, attempt, pending_since, created_at, updated_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'pending', 0, ?9, ?9, ?9)",
        params![
            id,
            space.id,
            new.title,
            new.objective,
            new.context_summary,
            serde_json::to_string(&tags)?,
            new.origin_session_id,
            new.idempotent,
            now
        ],
    )?;
    load_ticket(conn, &id)
}

#[async_trait]
impl TicketStore for SqliteStore {
    async fn create_ticket_as(
        &self,
        ticket: NewTicket,
        webhook: Option<WebhookKey>,
        now: i64,
        actor: meepo_server_domain::Initiator,
    ) -> Result<Ticket, DomainError> {
        let ticket = normalize_new_ticket(ticket)?;
        self.write(move |tx| {
            let space = load_space(tx, &ticket.space_id)?;
            if let Some(webhook) = &webhook {
                let seen: Option<(String, String)> = tx
                    .query_row(
                        "SELECT fingerprint, ticket_id FROM webhook_requests \
                         WHERE space_id = ?1 AND key = ?2",
                        params![space.id, webhook.key],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .optional()?;
                if let Some((fingerprint, ticket_id)) = seen {
                    if fingerprint != webhook.fingerprint {
                        return Err(DomainError::Conflict(
                            "the Idempotency-Key was used with a different payload".to_owned(),
                        )
                        .into());
                    }
                    return load_ticket(tx, &ticket_id);
                }
            }
            let created = insert_ticket(tx, &ticket, &space, now)?;
            crate::retrieval::delegate(tx,&space.id,&created.id,actor)?;
            if let Some(webhook) = webhook {
                tx.execute(
                    "INSERT INTO webhook_requests (space_id, key, fingerprint, ticket_id, created_at) \
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![space.id, webhook.key, webhook.fingerprint, created.id, now],
                )?;
            }
            Ok(created)
        })
        .await
    }

    async fn get_ticket(&self, ticket_id: &str) -> Result<Ticket, DomainError> {
        let ticket_id = ticket_id.to_owned();
        self.read(move |conn| load_ticket(conn, &ticket_id)).await
    }

    async fn list_tickets(&self, space_ids: &[String]) -> Result<Vec<Ticket>, DomainError> {
        if space_ids.is_empty() {
            return Ok(vec![]);
        }
        let space_ids = space_ids.to_vec();
        self.read(move |conn| {
            let marks = vec!["?"; space_ids.len()].join(", ");
            let mut statement = conn.prepare(&format!(
                "SELECT {TICKET_COLUMNS} FROM tickets WHERE space_id IN ({marks}) \
                 ORDER BY created_at DESC, rowid DESC"
            ))?;
            let rows = statement.query_map(params_from_iter(&space_ids), ticket_from_row)?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .await
    }

    async fn ticket_attempts(&self, ticket_id: &str) -> Result<Vec<TicketAttempt>, DomainError> {
        let ticket_id = ticket_id.to_owned();
        self.read(move |conn| {
            load_ticket(conn, &ticket_id)?;
            let mut statement = conn.prepare(&format!(
                "SELECT {RUN_COLUMNS} FROM runs WHERE ticket_id = ?1 ORDER BY attempt, rowid"
            ))?;
            let runs = statement
                .query_map([&ticket_id], run_from_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            runs.into_iter()
                .map(|run| {
                    let events = attempt_events(conn, &run.id)?;
                    Ok(TicketAttempt {
                        run: run.into(),
                        events,
                    })
                })
                .collect()
        })
        .await
    }

    async fn requeue_ticket(&self, ticket_id: &str, now: i64) -> Result<Ticket, DomainError> {
        let ticket_id = ticket_id.to_owned();
        self.write(move |tx| {
            let ticket = load_ticket(tx, &ticket_id)?;
            if ticket.status != TicketStatus::ManualReview {
                return Err(DomainError::Conflict(
                    "only manual_review tickets may be retried".to_owned(),
                )
                .into());
            }
            if ticket.attempt >= MAX_TICKET_ATTEMPTS {
                return Err(DomainError::Conflict("maximum attempts exhausted".to_owned()).into());
            }
            back_to_pending(tx, &ticket_id, now)?;
            load_ticket(tx, &ticket_id)
        })
        .await
    }

    async fn abandon_ticket(&self, ticket_id: &str, now: i64) -> Result<Ticket, DomainError> {
        let ticket_id = ticket_id.to_owned();
        self.write(move |tx| {
            let ticket = load_ticket(tx, &ticket_id)?;
            if ticket.status != TicketStatus::ManualReview {
                return Err(DomainError::Conflict(
                    "only manual_review tickets may be abandoned".to_owned(),
                )
                .into());
            }
            finish(tx, &ticket_id, TicketStatus::Failed, "abandoned", None, now)
        })
        .await
    }

    async fn cancel_ticket(
        &self,
        ticket_id: &str,
        now: i64,
    ) -> Result<(Ticket, Fallout), DomainError> {
        let ticket_id = ticket_id.to_owned();
        self.write(move |tx| cancel_tx(tx, &ticket_id, now)).await
    }

    async fn expire_unclaimed_tickets(&self, now: i64) -> Result<u32, DomainError> {
        self.write(move |tx| {
            let mut statement = tx.prepare(
                "SELECT id FROM tickets WHERE status = 'pending' AND pending_since <= ?1",
            )?;
            let ids = statement
                .query_map([now - TICKET_UNCLAIMED_MS], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            drop(statement);
            for id in &ids {
                finish(tx, id, TicketStatus::Failed, "unclaimed", None, now)?;
            }
            Ok(u32::try_from(ids.len()).unwrap_or(u32::MAX))
        })
        .await
    }

    async fn purge_webhook_requests(&self, before: i64) -> Result<u32, DomainError> {
        self.write(move |tx| {
            let purged = tx.execute(
                "DELETE FROM webhook_requests WHERE created_at < ?1",
                [before],
            )?;
            Ok(u32::try_from(purged).unwrap_or(u32::MAX))
        })
        .await
    }
}

/// The events an attempt recorded, in the shape of a transcript entry.
fn attempt_events(conn: &Connection, run_id: &str) -> Result<Vec<SessionEvent>, StoreError> {
    let mut statement = conn
        .prepare("SELECT seq, event, created_at FROM run_events WHERE run_id = ?1 ORDER BY seq")?;
    let rows = statement
        .query_map([run_id], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    rows.into_iter()
        .map(|(seq, event, created_at)| {
            Ok(SessionEvent::from_run_event(StoredEvent {
                run_id: run_id.to_owned(),
                seq: uint(seq),
                event: serde_json::from_str(&event)?,
                created_at,
            }))
        })
        .collect()
}

fn unfinished_runs(conn: &Connection, ticket_id: &str) -> Result<Vec<Run>, StoreError> {
    let mut statement = conn.prepare(&format!(
        "SELECT {RUN_COLUMNS} FROM runs WHERE ticket_id = ?1 \
         AND status IN ('queued', 'dispatched', 'running')"
    ))?;
    let rows = statement.query_map([ticket_id], run_from_row)?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// The cancelled runs of the ticket a worker may still be executing.
fn to_stop(conn: &Connection, ticket_id: &str) -> Result<Fallout, StoreError> {
    let mut statement = conn.prepare(
        "SELECT id, worker_id FROM runs WHERE ticket_id = ?1 AND error_code = 'cancelled' \
         AND worker_id IS NOT NULL ORDER BY attempt",
    )?;
    let interrupted = statement
        .query_map([ticket_id], |row| {
            Ok(Interrupted {
                run_id: row.get(0)?,
                worker_id: row.get(1)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(Fallout {
        interrupted,
        closed_sessions: vec![],
    })
}

/// The tools an attempt called, as recorded.
fn tool_names(conn: &Connection, run_id: &str) -> Result<Vec<String>, StoreError> {
    let mut statement = conn.prepare(
        "SELECT json_extract(event, '$.toolName') FROM run_events \
         WHERE run_id = ?1 AND json_extract(event, '$.type') = 'tool_call'",
    )?;
    let rows = statement.query_map([run_id], |row| row.get::<_, Option<String>>(0))?;
    Ok(rows
        .collect::<rusqlite::Result<Vec<_>>>()?
        .into_iter()
        .flatten()
        .collect())
}

fn back_to_pending(conn: &Connection, ticket_id: &str, now: i64) -> Result<(), StoreError> {
    conn.execute(
        "UPDATE tickets SET status = 'pending', assigned_worker_id = NULL, pending_since = ?2, \
         updated_at = ?2 WHERE id = ?1",
        params![ticket_id, now],
    )?;
    Ok(())
}

/// Ends the ticket in `status` and reports it to its origin session.
fn finish(
    conn: &Connection,
    ticket_id: &str,
    status: TicketStatus,
    reason: &str,
    summary: Option<&str>,
    now: i64,
) -> Result<Ticket, StoreError> {
    conn.execute(
        "UPDATE tickets SET status = ?2, terminal_reason = ?3, result_summary = ?4, \
         updated_at = ?5, completed_at = ?5 WHERE id = ?1",
        params![ticket_id, status.as_str(), reason, summary, now],
    )?;
    report(conn, ticket_id, now)
}

/// Tells the origin session how the ticket stands, once per attempt and status.
fn report(conn: &Connection, ticket_id: &str, now: i64) -> Result<Ticket, StoreError> {
    let ticket = load_ticket(conn, ticket_id)?;
    let Some(origin) = &ticket.origin_session_id else {
        return Ok(ticket);
    };
    if !is_reported(ticket.status) {
        return Ok(ticket);
    }
    let fresh = conn.execute(
        "INSERT OR IGNORE INTO ticket_receipts (ticket_id, attempt, status, created_at) \
         VALUES (?1, ?2, ?3, ?4)",
        params![ticket.id, ticket.attempt, ticket.status.as_str(), now],
    )?;
    if fresh == 0 {
        return Ok(ticket);
    }
    if ticket.status == TicketStatus::Completed
        && conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM runs WHERE ticket_id=?1 AND attempt=?2 AND silent=1)",
            params![ticket.id, ticket.attempt],
            |r| r.get::<_, bool>(0),
        )?
    {
        return Ok(ticket);
    }
    let session = load_session(conn, origin)?;
    let text = receipt_text(&ticket);
    if session.status == SessionStatus::Closed {
        // A closed session is told in its transcript only: nothing is woken.
        let note = serde_json::json!({ "content": text });
        append_session_event(conn, &session.id, "system_note", &note, None, now)?;
    } else {
        queue_turn(conn, &session, &Turn::System { text }, now)?;
    }
    Ok(ticket)
}

/// A worker accepted the attempt: `claimed` becomes `running`.
pub(crate) fn attempt_started(
    conn: &Connection,
    ticket_id: &str,
    now: i64,
) -> Result<(), StoreError> {
    conn.execute(
        "UPDATE tickets SET status = 'running', updated_at = ?2 \
         WHERE id = ?1 AND status = 'claimed'",
        params![ticket_id, now],
    )?;
    Ok(())
}

/// The agent finished the attempt.
pub(crate) fn attempt_completed(
    conn: &Connection,
    run: &Run,
    summary: Option<&str>,
    now: i64,
) -> Result<(), StoreError> {
    settle(
        conn,
        run,
        TicketStatus::Completed,
        "",
        Some(summary.unwrap_or_default()),
        now,
    )
}

/// The agent or its model failed the attempt.
pub(crate) fn attempt_errored(
    conn: &Connection,
    run: &Run,
    error: &str,
    now: i64,
) -> Result<(), StoreError> {
    settle(conn, run, TicketStatus::Failed, "error", Some(error), now)
}

fn settle(
    conn: &Connection,
    run: &Run,
    status: TicketStatus,
    reason: &str,
    summary: Option<&str>,
    now: i64,
) -> Result<(), StoreError> {
    let Some(ticket_id) = &run.ticket_id else {
        return Ok(());
    };
    let ticket = load_ticket(conn, ticket_id)?;
    if !matches!(ticket.status, TicketStatus::Claimed | TicketStatus::Running)
        || ticket.attempt != run.attempt
    {
        return Ok(()); // cancelled or superseded: the first committed state wins
    }
    let reason = (!reason.is_empty()).then_some(reason);
    conn.execute(
        "UPDATE tickets SET status = ?2, terminal_reason = ?3, result_summary = ?4, \
         updated_at = ?5, completed_at = ?5 WHERE id = ?1",
        params![ticket_id, status.as_str(), reason, summary, now],
    )?;
    report(conn, ticket_id, now)?;
    Ok(())
}

/// Ends a held run on the server's authority. For a ticket attempt this also decides the
/// ticket's fate: another attempt, an operator's review, or failure.
pub(crate) fn fail_held_run(
    conn: &Connection,
    run: &Run,
    code: &str,
    message: &str,
    now: i64,
) -> Result<(), StoreError> {
    if crate::rows::deadline_passed(conn, run, now)? {
        fail_run(conn, run, "timeout", "Run deadline exceeded", now)?;
        return attempt_timeout(conn, run, now);
    }
    fail_run(conn, run, code, message, now)?;
    let Some(ticket_id) = &run.ticket_id else {
        return Ok(());
    };
    let ticket = load_ticket(conn, ticket_id)?;
    if !matches!(ticket.status, TicketStatus::Claimed | TicketStatus::Running)
        || ticket.attempt != run.attempt
    {
        return Ok(());
    }
    let tools = tool_names(conn, &run.id)?;
    let decision = retry_decision(
        ticket.attempt,
        ticket.idempotent,
        run.started_at.is_some(),
        tools.iter().map(String::as_str),
    );
    match decision {
        Retry::Automatic => back_to_pending(conn, ticket_id, now)?,
        Retry::Review => {
            conn.execute(
                "UPDATE tickets SET status = 'manual_review', assigned_worker_id = NULL, \
                 updated_at = ?2 WHERE id = ?1",
                params![ticket_id, now],
            )?;
            report(conn, ticket_id, now)?;
        }
        Retry::GiveUp => {
            finish(
                conn,
                ticket_id,
                TicketStatus::Failed,
                "max_attempts",
                None,
                now,
            )?;
        }
    }
    Ok(())
}

/// A deadline never starts an automatic retry. Only unresolved writes need review.
pub(crate) fn attempt_timeout(conn: &Connection, run: &Run, now: i64) -> Result<(), StoreError> {
    let Some(id) = &run.ticket_id else {
        return Ok(());
    };
    let mut calls = conn.prepare(
        "SELECT json_extract(c.event,'$.toolName') FROM run_events c
        WHERE c.run_id=?1 AND json_extract(c.event,'$.type')='tool_call'
        AND NOT EXISTS(SELECT 1 FROM run_events r WHERE r.run_id=c.run_id AND r.seq>c.seq
          AND json_extract(r.event,'$.type')='tool_result'
          AND json_extract(r.event,'$.toolCallId')=json_extract(c.event,'$.toolCallId'))",
    )?;
    let mut unknown = false;
    for name in calls.query_map([&run.id], |r| r.get::<_, String>(0))? {
        if !meepo_server_domain::is_read_only_ticket_tool(&name?) {
            unknown = true;
            break;
        }
    }
    let message = if unknown {
        "Run timed out. A tool outcome is unknown."
    } else {
        "Run timed out."
    };
    if unknown && run.attempt < meepo_core::MAX_TICKET_ATTEMPTS {
        if conn.execute(
            "UPDATE tickets SET status='manual_review',assigned_worker_id=NULL,
                    result_summary=?2,updated_at=?3
             WHERE id=?1 AND status IN ('claimed','running') AND attempt=?4",
            params![id, message, now, run.attempt],
        )? > 0
        {
            report(conn, id, now)?;
        }
        Ok(())
    } else {
        settle(
            conn,
            run,
            TicketStatus::Failed,
            "timeout",
            Some(message),
            now,
        )
    }
}

pub(crate) fn cancel_tx(
    tx: &Connection,
    ticket_id: &str,
    now: i64,
) -> Result<(Ticket, Fallout), StoreError> {
    let ticket = load_ticket(tx, ticket_id)?;
    let ticket = match ticket.status {
        TicketStatus::Cancelled => ticket,
        TicketStatus::Completed | TicketStatus::Failed => {
            return Err(DomainError::Conflict(
                "the ticket has finished and cannot be cancelled".to_owned(),
            )
            .into());
        }
        _ => {
            let runs = unfinished_runs(tx, ticket_id)?;
            for run in &runs {
                if crate::rows::deadline_passed(tx, run, now)? {
                    fail_held_run(tx, run, "timeout", "Run deadline exceeded", now)?;
                    return Ok((load_ticket(tx, ticket_id)?, to_stop(tx, ticket_id)?));
                }
            }
            // The ticket moves first, so failing its runs does not look like a lost attempt.
            let cancelled = finish(
                tx,
                ticket_id,
                TicketStatus::Cancelled,
                "cancelled",
                None,
                now,
            )?;
            for run in runs {
                match run.status {
                    RunStatus::Queued => crate::rows::drop_run(tx, &run, now)?,
                    _ => fail_run(tx, &run, "cancelled", "the ticket was cancelled", now)?,
                }
            }
            cancelled
        }
    };
    Ok((ticket, to_stop(tx, ticket_id)?))
}
