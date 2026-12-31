//! Schedules: creation, listing and the atomic fire.

use crate::db::{Connection, OptionalExtension, params};
use async_trait::async_trait;
use meepo_core::{
    BusyPolicy, DomainError, MAX_SCHEDULES_PER_SESSION, Notification, Schedule, ScheduleAction,
    ScheduleStatus, SessionStatus, new_id,
};
use meepo_server_domain::{
    Fire, Fired, NewSchedule, NewTicket, ScheduleStore, Turn, derived_title, schedule_fire_text,
};

use crate::error::StoreError;
use crate::rows::{load_session, load_space, queue_turn};
use crate::store::PgStore;
use crate::tickets::insert_ticket;

const SCHEDULE_COLUMNS: &str = "id, space_id, timing, action, status, created_by_user_id, \
     created_at, last_fired_at, owner_session_id,revision,policy,cursor,fire_count,last_scheduled_at,last_outcome";

fn schedule_from_row(row: &crate::db::Row) -> crate::db::Result<Schedule> {
    let timing: String = row.get(2)?;
    let action: String = row.get(3)?;
    let status: String = row.get(4)?;
    let bad = |index: usize, error: serde_json::Error| sqlx::Error::ColumnDecode {
        index: index.to_string(),
        source: Box::new(error),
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
        owner_session_id: row.get(8)?,
        revision: row.get::<_, u32>(9)?,
        policy: serde_json::from_str(&row.get::<_, String>(10)?).map_err(|e| bad(10, e))?,
        cursor: row.get(11)?,
        fire_count: row.get(12)?,
        last_scheduled_at: row.get(13)?,
        last_outcome: row.get(14)?,
    })
}

async fn load_schedule(conn: &Connection, schedule_id: &str) -> Result<Schedule, StoreError> {
    conn.one(
        &format!("SELECT {SCHEDULE_COLUMNS} FROM schedules WHERE id = $1"),
        params![schedule_id],
        schedule_from_row,
    )
    .await
    .optional()?
    .ok_or_else(|| DomainError::NotFound(format!("schedule {schedule_id}")).into())
}

async fn query(
    conn: &Connection,
    condition: &str,
    arg: Option<&str>,
) -> Result<Vec<Schedule>, StoreError> {
    let statement = conn.statement(&format!(
        "SELECT {SCHEDULE_COLUMNS} FROM schedules WHERE {condition} ORDER BY created_at, ordinal"
    ));
    let rows = match arg {
        Some(arg) => statement.map(params![arg], schedule_from_row).await?,
        None => statement.map(&[], schedule_from_row).await?,
    };
    Ok(rows.collect::<crate::db::Result<Vec<_>>>()?)
}

#[async_trait]
impl ScheduleStore for PgStore {
    async fn create_schedule_as(
        &self,
        schedule: NewSchedule,
        now: i64,
        actor: meepo_server_domain::Initiator,
    ) -> Result<Schedule, DomainError> {
        self.write(move |tx| {
            Box::pin(async move { create_schedule_as(tx, schedule, now, actor).await })
        })
        .await
    }

    async fn get_schedule(&self, schedule_id: &str) -> Result<Schedule, DomainError> {
        let schedule_id = schedule_id.to_owned();
        self.read(move |conn| Box::pin(async move { load_schedule(conn, &schedule_id).await }))
            .await
    }

    async fn list_schedules(&self, space_id: &str) -> Result<Vec<Schedule>, DomainError> {
        let space_id = space_id.to_owned();
        self.read(move |conn| {
            Box::pin(async move { query(conn, "space_id = $1", Some(&space_id)).await })
        })
        .await
    }

    async fn session_schedules(&self, session_id: &str) -> Result<Vec<Schedule>, DomainError> {
        let session_id = session_id.to_owned();
        self.read(move |conn| {
            Box::pin(async move {
                query(
                    conn,
                    "owner_session_id = $1 AND status IN ('active','paused')",
                    Some(&session_id),
                )
                .await
            })
        })
        .await
    }

    async fn active_schedules(&self) -> Result<Vec<Schedule>, DomainError> {
        self.read(|conn| Box::pin(async move { query(conn, "status = 'active'", None).await }))
            .await
    }

    async fn revise_schedule(
        &self,
        s: Schedule,
        editor: Option<meepo_server_domain::Initiator>,
    ) -> Result<Schedule, DomainError> {
        self.write(move |tx| Box::pin(async move { revise_schedule(tx, s, editor).await }))
            .await
    }

    async fn cancel_schedule(&self, schedule_id: &str) -> Result<Schedule, DomainError> {
        let schedule_id = schedule_id.to_owned();
        self.write(move |tx| Box::pin(async move {
            tx.execute(
                "UPDATE schedules SET status = 'deleted',revision=revision+1 WHERE id = $1 AND status IN ('active','paused')",
                params![&schedule_id],
            ).await?;
            load_schedule(tx, &schedule_id).await
        }))
        .await
    }

    async fn fire_schedule(&self, fire: Fire) -> Result<Fired, DomainError> {
        self.write(move |tx| Box::pin(async move { fire_schedule(tx, fire).await }))
            .await
    }
}

async fn managed_count(conn: &Connection, session_id: &str) -> Result<usize, StoreError> {
    let count: i64 = conn.one(
        "SELECT COUNT(*) FROM schedules WHERE (owner_session_id = $1 OR session_id = $1) AND status IN ('active','paused')",
        params![session_id],
        |row| row.get(0),
    ).await?;
    Ok(usize::try_from(count).unwrap_or(usize::MAX))
}

/// The notification policy follows the emitted work, even if its rule is edited or cancelled.
pub(crate) async fn conditional(
    db: &Connection,
    run: &meepo_core::Run,
) -> Result<bool, StoreError> {
    Ok(db.one(
        "SELECT EXISTS(SELECT 1 FROM schedule_fires WHERE work_id=$1 AND conditional = TRUE UNION ALL SELECT 1 FROM process_receipts WHERE wake_id=$1)",
        params![run.ticket_id.as_ref().unwrap_or(&run.id)],
        |r| r.get(0),
    ).await?)
}

async fn create_schedule_as(
    tx: &Connection,
    schedule: NewSchedule,
    now: i64,
    actor: meepo_server_domain::Initiator,
) -> Result<Schedule, StoreError> {
    let space = load_space(tx, &schedule.space_id).await?;
    let in_space = async |session_id: &str| -> Result<_, StoreError> {
        let session = load_session(tx, session_id).await?;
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
                in_space(origin).await?;
            }
            None
        }
        ScheduleAction::ResumeSession { session_id, .. } => {
            if in_space(session_id).await?.status == SessionStatus::Closed {
                return Err(
                    DomainError::Validation(format!("session {session_id} is closed")).into(),
                );
            }
            Some(session_id.clone())
        }
    };
    // Agent ownership is derived from the stored run, independent of the execution target.
    let owner = match &actor {
        meepo_server_domain::Initiator::Run(id) => {
            let run = crate::rows::load_run(tx, id).await?;
            let session = run
                .session_id
                .ok_or_else(|| DomainError::Validation("Only sessions may schedule work".into()))?;
            if in_space(&session).await?.status == SessionStatus::Closed
                || target.as_ref().is_some_and(|t| t != &session)
            {
                return Err(DomainError::Validation("Invalid scheduling session".into()).into());
            }
            Some(session)
        }
        _ => None,
    };
    if let Some(session_id) = owner.as_ref().or(target.as_ref())
        && managed_count(tx, session_id).await? >= MAX_SCHEDULES_PER_SESSION
    {
        return Err(DomainError::Validation(format!(
            "A conversation can manage at most {MAX_SCHEDULES_PER_SESSION} schedules"
        ))
        .into());
    }
    let id = new_id("sch");
    tx.execute(
        "INSERT INTO schedules (id, space_id, timing, action, status, created_by_user_id,
         created_at, session_id, owner_session_id, policy, cursor)
         VALUES ($1, $2, $3::jsonb, $4::jsonb, 'active', $5, $6, $7, $8, $9::jsonb, $6)",
        params![
            id,
            space.id,
            serde_json::to_string(&schedule.timing)?,
            serde_json::to_string(&schedule.action)?,
            schedule.created_by_user_id,
            now,
            target,
            owner,
            serde_json::to_string(&schedule.policy)?
        ],
    )
    .await?;
    crate::retrieval::delegate(tx, &space.id, &id, actor).await?;
    load_schedule(tx, &id).await
}

async fn revise_schedule(
    tx: &Connection,
    s: Schedule,
    editor: Option<meepo_server_domain::Initiator>,
) -> Result<Schedule, StoreError> {
    let changed = tx.execute(
        "UPDATE schedules SET status=$2, timing=$3::jsonb, action=$4::jsonb, policy=$5::jsonb, cursor=$6,
         revision=revision+1 WHERE id=$1 AND revision=$7 AND status IN ('active','paused')",
        params![
            s.id,
            s.status.as_str(),
            serde_json::to_string(&s.timing)?,
            serde_json::to_string(&s.action)?,
            serde_json::to_string(&s.policy)?,
            s.cursor,
            s.revision
        ],
    ).await?;
    if changed != 1 {
        return Err(DomainError::Conflict("Schedule changed, refresh and retry".into()).into());
    }
    // Replacing the task must never borrow the previous author's retrieval permissions.
    if let Some(editor) = editor {
        tx.execute(
            "DELETE FROM search_authority WHERE subject_id=$1",
            params![&s.id],
        )
        .await?;
        tx.execute(
            "DELETE FROM access_origins WHERE subject_id=$1",
            params![&s.id],
        )
        .await?;
        crate::retrieval::delegate(tx, &s.space_id, &s.id, editor).await?;
    }
    load_schedule(tx, &s.id).await
}

async fn fire_schedule(tx: &Connection, fire: Fire) -> Result<Fired, StoreError> {
    let schedule = load_schedule(tx, &fire.schedule_id).await?;
    if schedule.status != ScheduleStatus::Active
        || schedule.revision != fire.revision
        || schedule.last_fired_at != fire.expected_last_fired_at
    {
        return Ok(Fired::Skipped);
    }
    let session = match &schedule.action {
        ScheduleAction::ResumeSession { session_id, .. } => {
            let session = load_session(tx, session_id).await?;
            if session.status == SessionStatus::Closed {
                tx.execute(
                    "UPDATE schedules SET status = 'deleted',revision=revision+1 WHERE id = $1",
                    params![&schedule.id],
                )
                .await?;
                return Ok(Fired::Skipped);
            }
            Some(session)
        }
        ScheduleAction::CreateTicket { .. } => None,
    };
    let busy = schedule.policy.busy(&schedule.timing);
    let skip = match busy {
        BusyPolicy::Wait => false,
        BusyPolicy::IfIdle => match &session {
            Some(s) => {
                tx.one(
                    "SELECT EXISTS(SELECT 1 FROM runs WHERE session_id=$1
                 AND status IN ('queued','dispatched','running'))",
                    params![&s.id],
                    |r| r.get::<_, bool>(0),
                )
                .await?
            }
            None => {
                tx.one(
                    "SELECT EXISTS(SELECT 1 FROM schedule_fires f JOIN tickets t ON t.id=f.work_id
                 WHERE f.schedule_id=$1 AND t.status IN ('pending','claimed','running'))",
                    params![&schedule.id],
                    |r| r.get(0),
                )
                .await?
            }
        },
        BusyPolicy::Coalesce => {
            tx.one(
                "SELECT EXISTS(SELECT 1 FROM schedule_fires f
             LEFT JOIN runs r ON r.id=f.work_id LEFT JOIN tickets t ON t.id=f.work_id
             WHERE f.schedule_id=$1 AND (r.status='queued' OR t.status='pending'))",
                params![&schedule.id],
                |r| r.get(0),
            )
            .await?
        }
    };
    let result = if skip {
        Fired::Skipped
    } else {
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
                let space = load_space(tx, &schedule.space_id).await?;
                let request = NewTicket {
                    space_id: space.id.clone(),
                    title: derived_title(&objective),
                    objective,
                    context_summary,
                    required_tags,
                    origin_session_id,
                    idempotent: false,
                };
                let ticket = insert_ticket(tx, &request, &space, fire.fired_at).await?;
                crate::retrieval::inherit(tx, &space.id, &schedule.id, &ticket.id).await?;
                Fired::Ticket(ticket)
            }
            (ScheduleAction::ResumeSession { prompt, .. }, Some(session)) => {
                let text = schedule_fire_text(&schedule.id, fire.coalesced_count, &prompt);
                let (_, run) =
                    queue_turn(tx, &session, &Turn::System { text }, fire.fired_at).await?;
                crate::retrieval::inherit(tx, &schedule.space_id, &schedule.id, &run.id).await?;
                Fired::Turn(run)
            }
            (ScheduleAction::ResumeSession { .. }, None) => Fired::Skipped,
        }
    };
    let (outcome, work) = match &result {
        Fired::Turn(r) => ("queued", Some(&r.id)),
        Fired::Ticket(t) => ("created", Some(&t.id)),
        Fired::Skipped if busy == BusyPolicy::IfIdle => ("skipped_busy", None),
        Fired::Skipped => ("coalesced", None),
    };
    tx.execute(
        "UPDATE schedules SET last_fired_at=$2,status=$3,cursor=$4,last_scheduled_at=$5,
                last_outcome=$6,fire_count=fire_count+1,revision=revision+1 WHERE id=$1",
        params![
            schedule.id,
            fire.fired_at,
            fire.status_after.as_str(),
            fire.cursor,
            fire.scheduled_at,
            outcome
        ],
    )
    .await?;
    tx.execute(
        "INSERT INTO schedule_fires
         (schedule_id,fired_at,coalesced_count,scheduled_at,work_id,outcome,conditional)
         VALUES($1,$2,$3,$4,$5,$6,$7)",
        params![
            schedule.id,
            fire.fired_at,
            fire.coalesced_count,
            fire.scheduled_at,
            work,
            outcome,
            schedule.policy.notification == Notification::WhenNeeded
        ],
    )
    .await?;
    Ok(result)
}
