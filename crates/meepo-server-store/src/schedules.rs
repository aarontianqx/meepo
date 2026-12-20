//! Schedules: creation, listing and the atomic fire.

use async_trait::async_trait;
use meepo_core::{
    DomainError, MAX_SCHEDULES_PER_SESSION, Schedule, ScheduleAction, ScheduleStatus,
    SessionStatus, new_id,
};
use meepo_server_domain::{
    Fire, Fired, NewSchedule, NewTicket, ScheduleStore, Turn, derived_title, schedule_fire_text,
};
use rusqlite::{Connection, OptionalExtension, params};

use crate::error::StoreError;
use crate::rows::{load_session, load_space, queue_turn};
use crate::store::SqliteStore;
use crate::tickets::insert_ticket;

const SCHEDULE_COLUMNS: &str = "id, space_id, timing, action, status, created_by_user_id, \
     created_at, last_fired_at";

fn schedule_from_row(row: &rusqlite::Row) -> rusqlite::Result<Schedule> {
    let timing: String = row.get(2)?;
    let action: String = row.get(3)?;
    let status: String = row.get(4)?;
    let bad = |index: usize, error: serde_json::Error| {
        rusqlite::Error::FromSqlConversionFailure(
            index,
            rusqlite::types::Type::Text,
            Box::new(error),
        )
    };
    Ok(Schedule {
        id: row.get(0)?,
        space_id: row.get(1)?,
        timing: serde_json::from_str(&timing).map_err(|e| bad(2, e))?,
        action: serde_json::from_str(&action).map_err(|e| bad(3, e))?,
        status: ScheduleStatus::parse(&status).unwrap_or(ScheduleStatus::Deleted),
        created_by_user_id: row.get(5)?,
        created_at: row.get(6)?,
        last_fired_at: row.get(7)?,
    })
}

fn load_schedule(conn: &Connection, schedule_id: &str) -> Result<Schedule, StoreError> {
    conn.query_row(
        &format!("SELECT {SCHEDULE_COLUMNS} FROM schedules WHERE id = ?1"),
        [schedule_id],
        schedule_from_row,
    )
    .optional()?
    .ok_or_else(|| DomainError::NotFound(format!("schedule {schedule_id}")).into())
}

fn query(
    conn: &Connection,
    condition: &str,
    arg: Option<&str>,
) -> Result<Vec<Schedule>, StoreError> {
    let mut statement = conn.prepare(&format!(
        "SELECT {SCHEDULE_COLUMNS} FROM schedules WHERE {condition} ORDER BY created_at, rowid"
    ))?;
    let rows = match arg {
        Some(arg) => statement.query_map([arg], schedule_from_row)?,
        None => statement.query_map([], schedule_from_row)?,
    };
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

#[async_trait]
impl ScheduleStore for SqliteStore {
    async fn create_schedule_as(
        &self,
        schedule: NewSchedule,
        now: i64,
        actor: meepo_server_domain::Initiator,
    ) -> Result<Schedule, DomainError> {
        self.write(move |tx| {
            let space = load_space(tx, &schedule.space_id)?;
            let in_space = |session_id: &str| -> Result<_, StoreError> {
                let session = load_session(tx, session_id)?;
                if session.space_id != space.id {
                    return Err(DomainError::Validation(format!(
                        "session {session_id} belongs to another space"
                    ))
                    .into());
                }
                Ok(session)
            };
            let target = match &schedule.action {
                ScheduleAction::CreateTicket {
                    origin_session_id, ..
                } => {
                    if let Some(origin) = origin_session_id {
                        in_space(origin)?;
                    }
                    None
                }
                ScheduleAction::ResumeSession { session_id, .. } => {
                    if in_space(session_id)?.status == SessionStatus::Closed {
                        return Err(DomainError::Validation(format!(
                            "session {session_id} is closed"
                        ))
                        .into());
                    }
                    let existing = active_for_session(tx, session_id)?;
                    if existing >= MAX_SCHEDULES_PER_SESSION {
                        return Err(DomainError::Validation(format!(
                            "session {session_id} already has {MAX_SCHEDULES_PER_SESSION} schedules"
                        ))
                        .into());
                    }
                    Some(session_id.clone())
                }
            };
            let id = new_id("sch");
            tx.execute(
                "INSERT INTO schedules (id, space_id, timing, action, status, created_by_user_id, \
                 created_at, session_id) VALUES (?1, ?2, ?3, ?4, 'active', ?5, ?6, ?7)",
                params![
                    id,
                    space.id,
                    serde_json::to_string(&schedule.timing)?,
                    serde_json::to_string(&schedule.action)?,
                    schedule.created_by_user_id,
                    now,
                    target
                ],
            )?;
            crate::retrieval::delegate(tx, &space.id, &id, actor)?;
            load_schedule(tx, &id)
        })
        .await
    }

    async fn get_schedule(&self, schedule_id: &str) -> Result<Schedule, DomainError> {
        let schedule_id = schedule_id.to_owned();
        self.read(move |conn| load_schedule(conn, &schedule_id))
            .await
    }

    async fn list_schedules(&self, space_id: &str) -> Result<Vec<Schedule>, DomainError> {
        let space_id = space_id.to_owned();
        self.read(move |conn| query(conn, "space_id = ?1", Some(&space_id)))
            .await
    }

    async fn session_schedules(&self, session_id: &str) -> Result<Vec<Schedule>, DomainError> {
        let session_id = session_id.to_owned();
        self.read(move |conn| {
            query(
                conn,
                "session_id = ?1 AND status = 'active'",
                Some(&session_id),
            )
        })
        .await
    }

    async fn active_schedules(&self) -> Result<Vec<Schedule>, DomainError> {
        self.read(|conn| query(conn, "status = 'active'", None))
            .await
    }

    async fn cancel_schedule(&self, schedule_id: &str) -> Result<Schedule, DomainError> {
        let schedule_id = schedule_id.to_owned();
        self.write(move |tx| {
            tx.execute(
                "UPDATE schedules SET status = 'deleted' WHERE id = ?1 AND status = 'active'",
                [&schedule_id],
            )?;
            load_schedule(tx, &schedule_id)
        })
        .await
    }

    async fn fire_schedule(&self, fire: Fire) -> Result<Fired, DomainError> {
        self.write(move |tx| {
            let schedule = load_schedule(tx, &fire.schedule_id)?;
            if schedule.status != ScheduleStatus::Active
                || schedule.last_fired_at != fire.expected_last_fired_at
            {
                return Ok(Fired::Skipped);
            }
            let session = match &schedule.action {
                ScheduleAction::ResumeSession { session_id, .. } => {
                    let session = load_session(tx, session_id)?;
                    if session.status == SessionStatus::Closed {
                        tx.execute(
                            "UPDATE schedules SET status = 'deleted' WHERE id = ?1",
                            [&schedule.id],
                        )?;
                        return Ok(Fired::Skipped);
                    }
                    Some(session)
                }
                ScheduleAction::CreateTicket { .. } => None,
            };
            tx.execute(
                "UPDATE schedules SET last_fired_at = ?2, status = ?3 WHERE id = ?1",
                params![schedule.id, fire.fired_at, fire.status_after.as_str()],
            )?;
            tx.execute(
                "INSERT OR IGNORE INTO schedule_fires (schedule_id, fired_at, coalesced_count, stale) \
                 VALUES (?1, ?2, ?3, ?4)",
                params![schedule.id, fire.fired_at, fire.coalesced_count, fire.stale],
            )?;
            match (schedule.action, session) {
                (
                    ScheduleAction::CreateTicket {
                        objective,
                        context_summary,
                        required_tags,
                        origin_session_id,
                    },
                    _,
                ) => {
                    let space = load_space(tx, &schedule.space_id)?;
                    let request = NewTicket {
                        space_id: space.id.clone(),
                        title: derived_title(&objective),
                        objective,
                        context_summary,
                        required_tags,
                        origin_session_id,
                        idempotent: false,
                    };
                    let ticket=insert_ticket(tx,&request,&space,fire.fired_at)?;
                    crate::retrieval::inherit(tx,&space.id,&schedule.id,&ticket.id)?;
                    Ok(Fired::Ticket(ticket))
                }
                (ScheduleAction::ResumeSession { prompt, .. }, Some(session)) => {
                    let text = schedule_fire_text(
                        &schedule.id,
                        fire.coalesced_count,
                        fire.stale,
                        &prompt,
                    );
                    let (_, run) = queue_turn(tx, &session, &Turn::System { text }, fire.fired_at)?;
                    crate::retrieval::inherit(tx,&schedule.space_id,&schedule.id,&run.id)?;
                    Ok(Fired::Turn(run))
                }
                (ScheduleAction::ResumeSession { .. }, None) => Ok(Fired::Skipped),
            }
        })
        .await
    }
}

/// How many active `resume_session` schedules wake the session.
fn active_for_session(conn: &Connection, session_id: &str) -> Result<usize, StoreError> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM schedules WHERE session_id = ?1 AND status = 'active'",
        [session_id],
        |row| row.get(0),
    )?;
    Ok(usize::try_from(count).unwrap_or(usize::MAX))
}
