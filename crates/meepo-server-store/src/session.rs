//! Sessions, their transcript, turns and run aborts.

pub(crate) mod index;
use crate::db::{Connection, params};
use async_trait::async_trait;
use meepo_core::{
    DomainError, Run, RunStatus, Session, SessionEvent, SessionStatus, StoredEvent, new_id,
};
use meepo_server_domain::{
    AbortOutcome, Fallout, Interrupted, SessionItem, SessionStore, Turn, validate_message_text,
};
use meepo_server_domain::{SessionFilter, SessionPage, SpaceOverview};
use serde_json::Value;

use crate::error::StoreError;
use crate::rows::{
    RUN_COLUMNS, SESSION_COLUMNS, drop_run, fail_run, int, load_run, load_session, load_space,
    queue_turn, run_from_row, session_event_from_row, session_from_row, uint,
};
use crate::space::open_sessions;
use crate::store::PgStore;

/// The longest title the session list shows.
const TITLE_CHARS: usize = 120;
const CONSOLE_NOTE_PREFIX: &str = "[Console message from ";

#[async_trait]
impl SessionStore for PgStore {
    async fn windows(
        &self,
        viewer: String,
        space: &str,
        change: Option<(String, i64, meepo_server_domain::windows::WindowChange)>,
        now: i64,
    ) -> Result<(Vec<meepo_server_domain::windows::WindowInfo>, Fallout), DomainError> {
        let space = space.to_owned();
        self.write(move |db| Box::pin(crate::windows::manage(db, viewer, space, change, now)))
            .await
    }
    async fn send_letter(
        &self,
        ctx: &meepo_server_domain::RunContext,
        letter: meepo_server_domain::windows::Letter,
        now: i64,
    ) -> Result<Value, DomainError> {
        let ctx = ctx.clone();
        self.write(move |db| Box::pin(crate::windows::send(db, ctx, letter, now)))
            .await
    }
    async fn destinations(
        &self,
        ctx: &meepo_server_domain::RunContext,
        query: String,
    ) -> Result<Value, DomainError> {
        let ctx = ctx.clone();
        self.read(move |db| Box::pin(crate::windows::destinations(db, ctx, query)))
            .await
    }
    async fn im_destination(
        &self,
        ctx: &meepo_server_domain::RunContext,
        id: &str,
    ) -> Result<Session, DomainError> {
        let (ctx, id) = (ctx.clone(), id.to_owned());
        self.read(move |db| Box::pin(crate::windows::im(db, ctx, id)))
            .await
    }
    async fn owns_private(&self, viewer: &str, window: &str) -> Result<bool, DomainError> {
        let (viewer, window) = (viewer.to_owned(), window.to_owned());
        self.read(move|db|Box::pin(async move{Ok(db.one("SELECT EXISTS(SELECT FROM windows WHERE id=$1 AND private_owner=$2 AND window_visible(id,$2))",params![window,viewer],|r|r.get(0)).await?)})).await
    }
    async fn can_manage_rule(&self, viewer: &str, id: &str) -> Result<bool, DomainError> {
        let (viewer, id) = (viewer.to_owned(), id.to_owned());
        self.read(move |db| {
            Box::pin(async move {
                Ok(db.one(
                    "SELECT EXISTS(SELECT FROM schedules sc WHERE id=$1 AND schedule_visible(sc,$2))",
                    params![id, viewer],
                    |r| r.get(0),
                ).await?)
            })
        }).await
    }
    async fn visible(&self, viewer: &str, window: &str) -> Result<bool, DomainError> {
        let (viewer, window) = (viewer.to_owned(), window.to_owned());
        self.read(move |db| {
            Box::pin(async move {
                Ok(db
                    .one(
                        "SELECT window_visible($1,$2)",
                        params![window, viewer],
                        |r| r.get(0),
                    )
                    .await?)
            })
        })
        .await
    }
    async fn create_private(
        &self,
        space: &str,
        user: &str,
        now: i64,
    ) -> Result<Session, DomainError> {
        let (space, user) = (space.to_owned(), user.to_owned());
        self.write(move|tx|Box::pin(async move{
            let id=new_id("ses");
            let inserted=tx.execute("WITH created AS (INSERT INTO windows(space_id,private_owner,created_at)
            SELECT space_id,user_id,$3 FROM space_members WHERE space_id=$1 AND user_id=$2 RETURNING id)
            INSERT INTO sessions(id,space_id,window_id,created_at,last_active_at) SELECT $4,$1,id,$3,$3 FROM created",params![space,user,now,id]).await?;
            if inserted==0{return Err(DomainError::Unauthorized("membership required".into()).into())}
            load_session(tx,&id).await
        })).await
    }
    async fn create_session(
        &self,
        space_id: &str,
        _user_id: &str,
        now: i64,
    ) -> Result<Session, DomainError> {
        let space_id = space_id.to_owned();
        self.write(move |tx| {
            Box::pin(async move {
                load_space(tx, &space_id).await?;
                let id = new_id("ses");
                tx.execute(
                    "INSERT INTO sessions(id,space_id,created_at,last_active_at) VALUES($1,$2,$3,$3)", params![id, space_id,now])
                .await?;
                load_session(tx, &id).await
            })
        })
        .await
    }

    async fn list_sessions(
        &self,
        viewer: String,
        space_id: &str,
        filter: SessionFilter,
    ) -> Result<SessionPage, DomainError> {
        let id = space_id.to_owned();
        self.read(move |db| Box::pin(async move { index::list(db, &viewer, &id, filter).await }))
            .await
    }
    async fn session_changes(
        &self,
        viewer: String,
        space_id: &str,
        after: i64,
    ) -> Result<Vec<SessionItem>, DomainError> {
        let id = space_id.to_owned();
        self.read(move |db| {
            Box::pin(async move {
                index::items(
                    db,
                    "space_id=$1 AND revision>$2 AND window_visible(window_id,$3) ORDER BY revision LIMIT 100",
                    params![id, after,viewer],
                )
                .await
            })
        })
        .await
    }
    async fn session_item(&self, id: &str) -> Result<SessionItem, DomainError> {
        let id = id.to_owned();
        self.read(move |db| {
            Box::pin(async move {
                index::items(db, "id=$1", params![id])
                    .await?
                    .pop()
                    .ok_or_else(|| DomainError::NotFound("session".into()).into())
            })
        })
        .await
    }
    async fn overview(&self, viewer: String, space_id: &str) -> Result<SpaceOverview, DomainError> {
        let id = space_id.to_owned();
        let secrets = self.secrets.clone();
        self.read(move |db| {
            Box::pin(async move {
                let ready = crate::registry::space_model(db, &secrets, &id)
                    .await
                    .is_ok_and(|m| m.is_some());
                index::overview(db, &viewer, &id, ready).await
            })
        })
        .await
    }
    async fn channel_connected(&self, id: &str, connected: bool) -> Result<(), DomainError> {
        let id = id.to_owned();
        self.write(move |db| {
            Box::pin(async move {
                db.execute(
                    "UPDATE channels SET connected=$2 WHERE id=$1",
                    params![id, connected],
                )
                .await?;
                Ok(())
            })
        })
        .await
    }

    async fn get_session(&self, session_id: &str) -> Result<Session, DomainError> {
        let session_id = session_id.to_owned();
        self.read(move |conn| Box::pin(async move { load_session(conn, &session_id).await }))
            .await
    }

    async fn close_session(
        &self,
        session_id: &str,
        now: i64,
    ) -> Result<(Session, Fallout), DomainError> {
        let session_id = session_id.to_owned();
        self.write(move |tx| Box::pin(async move { close_session_tx(tx, &session_id, now).await }))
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
            Box::pin(async move {
                load_session(conn, &session_id).await?;
                let statement = conn.statement(
                    "SELECT seq, type, payload, created_at, run_id FROM session_events \
                 WHERE session_id = $1 AND seq > $2 ORDER BY seq LIMIT $3",
                );
                let rows = statement
                    .map(
                        params![session_id, int(after_seq), i64::from(limit)],
                        session_event_from_row,
                    )
                    .await?;
                Ok(rows.collect::<crate::db::Result<Vec<_>>>()?)
            })
        })
        .await
    }

    async fn session_runs(&self, session_id: &str) -> Result<Vec<Run>, DomainError> {
        let session_id = session_id.to_owned();
        self.read(move |conn| {
            Box::pin(async move {
                load_session(conn, &session_id).await?;
                let statement = conn.statement(&format!(
                "SELECT {RUN_COLUMNS} FROM runs WHERE session_id = $1 ORDER BY created_at, ordinal"
            ));
                let rows = statement.map(params![session_id], run_from_row).await?;
                Ok(rows.collect::<crate::db::Result<Vec<_>>>()?)
            })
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
            Box::pin(async move {
                let session = load_session(tx, &session_id).await?;
                if session.status == SessionStatus::Closed {
                    return Err(DomainError::Conflict("the session is closed".to_owned()).into());
                }
                queue_turn(tx, &session, &turn, now).await
            })
        })
        .await
    }

    async fn get_run(&self, run_id: &str) -> Result<Run, DomainError> {
        let run_id = run_id.to_owned();
        self.read(move |conn| Box::pin(async move { load_run(conn, &run_id).await }))
            .await
    }

    async fn run_events(&self, run_id: &str) -> Result<Vec<StoredEvent>, DomainError> {
        let run_id = run_id.to_owned();
        self.read(move |conn| {
            Box::pin(async move {
                load_run(conn, &run_id).await?;
                let statement = conn.statement(
                    "SELECT seq, event, created_at FROM run_events WHERE run_id = $1 ORDER BY seq",
                );
                let rows = statement
                    .map(params![&run_id], |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, i64>(2)?,
                        ))
                    })
                    .await?
                    .collect::<crate::db::Result<Vec<_>>>()?;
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
            Box::pin(async move {
                let run = load_run(tx, &run_id).await?;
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
                let held = end_run(tx, &run, "aborted", "aborted by an operator", now).await?;
                Ok(AbortOutcome {
                    interrupted: true,
                    worker_id: held.map(|h| h.worker_id),
                })
            })
        })
        .await
    }
}

/// Closes the session and ends its queued and running runs, within the caller's transaction.
pub(crate) async fn close_session_tx(
    tx: &Connection,
    session_id: &str,
    now: i64,
) -> Result<(Session, Fallout), StoreError> {
    let session = load_session(tx, session_id).await?;
    if session.status == SessionStatus::Closed {
        return Ok((session, Fallout::default()));
    }
    let mut fallout = Fallout {
        interrupted: Vec::new(),
        closed_sessions: open_sessions(tx, "id = $1", session_id).await?,
    };
    for run in unfinished_runs(tx, session_id).await? {
        let held = end_run(tx, &run, "interrupted", "the session was closed", now).await?;
        fallout.interrupted.extend(held);
    }
    tx.execute(
        "UPDATE sessions SET closed_at = $2 WHERE id = $1",
        params![session_id, now],
    )
    .await?;
    // A closed session has nobody to wake.
    tx.execute(
        "UPDATE schedules SET status = 'deleted', revision=revision+1 WHERE session_id = $1 AND status IN ('active','paused')",
        params![session_id],
    ).await?;
    Ok((load_session(tx, session_id).await?, fallout))
}

/// The session's runs that have not ended.
async fn unfinished_runs(conn: &Connection, session_id: &str) -> Result<Vec<Run>, StoreError> {
    let statement = conn.statement(&format!(
        "SELECT {RUN_COLUMNS} FROM runs WHERE session_id = $1 \
         AND status IN ('queued', 'dispatched', 'running') ORDER BY created_at, ordinal"
    ));
    let rows = statement.map(params![session_id], run_from_row).await?;
    Ok(rows.collect::<crate::db::Result<Vec<_>>>()?)
}

/// Ends an unfinished run on the server's authority. A queued run is dropped; a held one fails
/// and its worker is returned so the transport can tell it to stop.
pub(crate) async fn end_run(
    conn: &Connection,
    run: &Run,
    code: &str,
    message: &str,
    now: i64,
) -> Result<Option<Interrupted>, StoreError> {
    match (&run.status, &run.worker_id) {
        (RunStatus::Queued, _) => {
            drop_run(conn, run, now).await?;
            Ok(None)
        }
        (_, worker) => {
            fail_run(conn, run, code, message, now).await?;
            Ok(worker.clone().map(|worker_id| Interrupted {
                run_id: run.id.clone(),
                worker_id,
            }))
        }
    }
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
