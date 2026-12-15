//! Sessions, their transcript, turns and run aborts.

use async_trait::async_trait;
use meepo_core::{
    DomainError, Run, RunStatus, Session, SessionEvent, SessionStatus, StoredEvent, new_id,
};
use meepo_server_domain::{
    AbortOutcome, Fallout, Interrupted, SessionItem, SessionStore, Turn, validate_message_text,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;

use crate::error::StoreError;
use crate::rows::{
    RUN_COLUMNS, SESSION_COLUMNS, drop_run, fail_run, int, load_run, load_session, load_space,
    queue_turn, run_from_row, session_event_from_row, session_from_row, uint,
};
use crate::space::open_sessions;
use crate::store::SqliteStore;

/// The longest title the session list shows.
const TITLE_CHARS: usize = 120;
const CONSOLE_NOTE_PREFIX: &str = "[Console message from ";

#[async_trait]
impl SessionStore for SqliteStore {
    async fn create_session(
        &self,
        space_id: &str,
        user_id: &str,
        now: i64,
    ) -> Result<Session, DomainError> {
        let (space_id, user_id) = (space_id.to_owned(), user_id.to_owned());
        self.write(move |tx| {
            load_space(tx, &space_id)?;
            let id = new_id("ses");
            tx.execute(
                "INSERT INTO sessions (id, space_id, kind, chat_id, thread_id, created_at, \
                 last_active_at) VALUES (?1, ?2, 'main', ?3, ?4, ?5, ?5)",
                params![
                    id,
                    space_id,
                    format!("console:{user_id}"),
                    new_id("th"),
                    now
                ],
            )?;
            load_session(tx, &id)
        })
        .await
    }

    async fn list_sessions(&self, space_id: &str) -> Result<Vec<SessionItem>, DomainError> {
        let space_id = space_id.to_owned();
        self.read(move |conn| {
            load_space(conn, &space_id)?;
            let mut statement = conn.prepare(&format!(
                "SELECT {SESSION_COLUMNS} FROM sessions WHERE space_id = ?1 \
                 ORDER BY last_active_at DESC, id"
            ))?;
            let sessions = statement
                .query_map([&space_id], session_from_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            sessions
                .into_iter()
                .map(|session| describe(conn, session))
                .collect()
        })
        .await
    }

    async fn get_session(&self, session_id: &str) -> Result<Session, DomainError> {
        let session_id = session_id.to_owned();
        self.read(move |conn| load_session(conn, &session_id)).await
    }

    async fn close_session(
        &self,
        session_id: &str,
        now: i64,
    ) -> Result<(Session, Fallout), DomainError> {
        let session_id = session_id.to_owned();
        self.write(move |tx| close_session_tx(tx, &session_id, now))
            .await
    }

    async fn session_events(
        &self,
        session_id: &str,
        after_seq: u64,
        limit: u32,
    ) -> Result<Vec<SessionEvent>, DomainError> {
        let session_id = session_id.to_owned();
        self.read(move |conn| {
            load_session(conn, &session_id)?;
            let mut statement = conn.prepare(
                "SELECT seq, type, payload, created_at, run_id FROM session_events \
                 WHERE session_id = ?1 AND seq > ?2 ORDER BY seq LIMIT ?3",
            )?;
            let rows = statement.query_map(
                params![session_id, int(after_seq), i64::from(limit)],
                session_event_from_row,
            )?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .await
    }

    async fn session_runs(&self, session_id: &str) -> Result<Vec<Run>, DomainError> {
        let session_id = session_id.to_owned();
        self.read(move |conn| {
            load_session(conn, &session_id)?;
            let mut statement = conn.prepare(&format!(
                "SELECT {RUN_COLUMNS} FROM runs WHERE session_id = ?1 ORDER BY created_at, rowid"
            ))?;
            let rows = statement.query_map([session_id], run_from_row)?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .await
    }

    async fn post_turn(
        &self,
        session_id: &str,
        turn: Turn,
        now: i64,
    ) -> Result<(SessionEvent, Run), DomainError> {
        validate_message_text(turn.text())?;
        let session_id = session_id.to_owned();
        self.write(move |tx| {
            let session = load_session(tx, &session_id)?;
            if session.status == SessionStatus::Closed {
                return Err(DomainError::Conflict("the session is closed".to_owned()).into());
            }
            queue_turn(tx, &session, &turn, now)
        })
        .await
    }

    async fn get_run(&self, run_id: &str) -> Result<Run, DomainError> {
        let run_id = run_id.to_owned();
        self.read(move |conn| load_run(conn, &run_id)).await
    }

    async fn run_events(&self, run_id: &str) -> Result<Vec<StoredEvent>, DomainError> {
        let run_id = run_id.to_owned();
        self.read(move |conn| {
            load_run(conn, &run_id)?;
            let mut statement = conn.prepare(
                "SELECT seq, event, created_at FROM run_events WHERE run_id = ?1 ORDER BY seq",
            )?;
            let rows = statement
                .query_map([&run_id], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows.into_iter()
                .map(|(seq, event, created_at)| {
                    Ok(StoredEvent {
                        run_id: run_id.clone(),
                        seq: uint(seq),
                        event: serde_json::from_str(&event)?,
                        created_at,
                    })
                })
                .collect()
        })
        .await
    }

    async fn abort_run(
        &self,
        session_id: &str,
        run_id: &str,
        now: i64,
    ) -> Result<AbortOutcome, DomainError> {
        let (session_id, run_id) = (session_id.to_owned(), run_id.to_owned());
        self.write(move |tx| {
            let run = load_run(tx, &run_id)?;
            if run.session_id.as_deref() != Some(session_id.as_str()) {
                return Err(DomainError::Validation(
                    "the run belongs to another session".to_owned(),
                )
                .into());
            }
            if run.status.is_terminal() {
                return Ok(AbortOutcome {
                    interrupted: false,
                    worker_id: None,
                });
            }
            let held = end_run(tx, &run, "aborted", "aborted by an operator", now)?;
            Ok(AbortOutcome {
                interrupted: true,
                worker_id: held.map(|h| h.worker_id),
            })
        })
        .await
    }
}

/// Closes the session and ends its queued and running runs, within the caller's transaction.
pub(crate) fn close_session_tx(
    tx: &Connection,
    session_id: &str,
    now: i64,
) -> Result<(Session, Fallout), StoreError> {
    let session = load_session(tx, session_id)?;
    if session.status == SessionStatus::Closed {
        return Ok((session, Fallout::default()));
    }
    let mut fallout = Fallout {
        interrupted: Vec::new(),
        closed_sessions: open_sessions(tx, "id = ?1", session_id)?,
    };
    for run in unfinished_runs(tx, session_id)? {
        let held = end_run(tx, &run, "interrupted", "the session was closed", now)?;
        fallout.interrupted.extend(held);
    }
    tx.execute(
        "UPDATE sessions SET closed_at = ?2 WHERE id = ?1",
        params![session_id, now],
    )?;
    // A closed session has nobody to wake.
    tx.execute(
        "UPDATE schedules SET status = 'deleted' WHERE session_id = ?1 AND status = 'active'",
        [session_id],
    )?;
    Ok((load_session(tx, session_id)?, fallout))
}

/// The session's runs that have not ended.
fn unfinished_runs(conn: &Connection, session_id: &str) -> Result<Vec<Run>, StoreError> {
    let mut statement = conn.prepare(&format!(
        "SELECT {RUN_COLUMNS} FROM runs WHERE session_id = ?1 \
         AND status IN ('queued', 'dispatched', 'running') ORDER BY created_at, rowid"
    ))?;
    let rows = statement.query_map([session_id], run_from_row)?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// Ends an unfinished run on the server's authority. A queued run is dropped; a held one fails
/// and its worker is returned so the transport can tell it to stop.
fn end_run(
    conn: &Connection,
    run: &Run,
    code: &str,
    message: &str,
    now: i64,
) -> Result<Option<Interrupted>, StoreError> {
    match (&run.status, &run.worker_id) {
        (RunStatus::Queued, _) => {
            drop_run(conn, run, now)?;
            Ok(None)
        }
        (_, worker) => {
            fail_run(conn, run, code, message, now)?;
            Ok(worker.clone().map(|worker_id| Interrupted {
                run_id: run.id.clone(),
                worker_id,
            }))
        }
    }
}

/// A session with the title, chat label and author its opening message gives it.
fn describe(conn: &Connection, session: Session) -> Result<SessionItem, StoreError> {
    let first_user: Option<String> = conn
        .query_row(
            "SELECT payload FROM session_events WHERE session_id = ?1 AND type = 'user_message' \
             ORDER BY seq LIMIT 1",
            [&session.id],
            |row| row.get(0),
        )
        .optional()?;
    let mut item = SessionItem {
        session,
        title: None,
        chat_label: None,
        author: None,
    };
    if let Some(payload) = first_user {
        let payload: Value = serde_json::from_str(&payload)?;
        item.title = payload["content"].as_str().and_then(title_of);
        item.chat_label = payload["chatLabel"].as_str().map(str::to_owned);
        item.author = payload["author"].as_str().map(str::to_owned);
        return Ok(item);
    }
    // A session started from the console may open with a note instead.
    let mut statement = conn.prepare(
        "SELECT payload FROM session_events WHERE session_id = ?1 AND type = 'system_note' \
         ORDER BY seq LIMIT 20",
    )?;
    let payloads = statement
        .query_map([&item.session.id], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for payload in payloads {
        let payload: Value = serde_json::from_str(&payload)?;
        let Some(content) = payload["content"].as_str() else {
            continue;
        };
        let Some(rest) = content.strip_prefix(CONSOLE_NOTE_PREFIX) else {
            continue;
        };
        if let Some((from, body)) = rest.split_once("]\n") {
            item.author = Some(from.to_owned());
            item.title = title_of(body);
        }
        break;
    }
    Ok(item)
}

/// The text collapsed to one line and cut to the title limit.
fn title_of(text: &str) -> Option<String> {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.is_empty() {
        return None;
    }
    if line.chars().count() <= TITLE_CHARS {
        return Some(line);
    }
    let cut: String = line.chars().take(TITLE_CHARS - 1).collect();
    Some(format!("{cut}…"))
}
