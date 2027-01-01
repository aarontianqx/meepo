//! Pause sources compose independently. Authorization and cancellation use the same snapshot.
use crate::db::{Connection, params};
use meepo_core::{DomainError, RunStatus, WorkerNode, WorkerPhase, WorkerTask};
use meepo_server_domain::{
    Fallout, MaintenanceAction, MaintenanceChange, PauseScope, WorkerViewer,
};

use crate::enrollment::{is_manager, worker_spaces};
use crate::error::StoreError;
use crate::worker::held_runs;

async fn owns(
    db: &Connection,
    id: &str,
    viewer: &WorkerViewer,
    now: i64,
) -> Result<bool, StoreError> {
    Ok(db
        .one(
            "SELECT EXISTS(SELECT 1 FROM enrollments e WHERE worker_id=$1 AND issued_by_user_id=$2
        AND revoked_at IS NULL AND (expires_at IS NULL OR expires_at>$3))",
            params![id, viewer.user_id, now],
            |r| r.get(0),
        )
        .await?)
}

pub(crate) async fn project(
    db: &Connection,
    node: &mut WorkerNode,
    viewer: &WorkerViewer,
    now: i64,
) -> Result<bool, StoreError> {
    let view = &mut node.maintenance;
    view.admin = viewer.admin;
    view.owner = owns(db, &node.id, viewer, now).await?;
    for space in worker_spaces(db, &node.id, now).await? {
        if view.admin || view.owner || is_manager(db, &space, &viewer.user_id).await? {
            node.space_ids.push(space);
        }
    }
    if node.space_ids.is_empty() {
        return Ok(false);
    }
    let pauses = db
        .statement("SELECT scope,space_id FROM worker_pauses WHERE worker_id=$1 ORDER BY space_id");
    for row in pauses
        .map(params![&node.id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })
        .await?
    {
        let (scope, id) = row?;
        match scope.as_str() {
            "owner" => view.owner_paused = true,
            "admin" => view.admin_paused = true,
            _ if node.space_ids.contains(&id) => view.paused_spaces.push(id),
            _ => {}
        }
    }
    let runs = held_runs(db, &node.id).await?;
    view.idle_confirmed = (view.owner_paused || view.admin_paused)
        && runs.is_empty()
        && db
            .one(
                "SELECT idle_confirmed FROM workers WHERE id=$1",
                params![&node.id],
                |r| r.get::<_, bool>(0),
            )
            .await?;
    let raw: String = db
        .one(
            "SELECT processes FROM workers WHERE id=$1",
            params![&node.id],
            |r| r.get(0),
        )
        .await?;
    let processes: Vec<meepo_protocol::process::Process> = serde_json::from_str(&raw)?;
    let mut managers = std::collections::HashMap::new();
    for p in processes {
        view.idle_confirmed &= !p.status.live();
        if !node.space_ids.contains(&p.space_id) {
            continue;
        }
        if let Some(sid)=&p.session_id && !db.one("SELECT NOT EXISTS(SELECT FROM sessions s JOIN windows w ON w.id=s.window_id WHERE s.id=$1 AND window_audience(w)='private' AND NOT window_visible(w.id,$2))",params![sid,viewer.user_id],|r| r.get::<_,bool>(0)).await? {continue}
        let manager = match managers.get(&p.space_id) {
            Some(v) => *v,
            None => {
                let v = is_manager(db, &p.space_id, &viewer.user_id).await?;
                managers.insert(p.space_id.clone(), v);
                v
            }
        };
        view.processes.push(meepo_core::WorkerProcess {
            process_id: p.process_id,
            run_id: p.run_id,
            space_id: p.space_id,
            session_id: p.session_id.filter(|_| manager),
            description: manager.then_some(p.description),
            started_at: p.started_at,
            deadline: p.deadline,
            ended_at: p.ended_at,
            status: serde_json::to_value(p.status)?
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            exit_code: p.exit_code,
        });
    }
    view.processes
        .sort_by_key(|p| (p.ended_at.is_some(), std::cmp::Reverse(p.started_at)));
    for run in runs {
        if !node.space_ids.contains(&run.space_id) {
            continue;
        }
        view.tasks.push(WorkerTask {
            run_id: run.id,
            space_id: run.space_id,
            ticket: run.ticket_id.is_some(),
            since: run.started_at.unwrap_or(run.updated_at),
            phase: if run.status == RunStatus::Dispatched {
                WorkerPhase::Dispatched
            } else if run.lease_expires_at <= now {
                WorkerPhase::Recovering
            } else {
                WorkerPhase::Running
            },
        });
    }
    view.tasks.sort_by_key(|r| r.since);
    Ok(true)
}

pub(crate) async fn apply(
    db: &Connection,
    id: &str,
    viewer: &WorkerViewer,
    change: MaintenanceChange,
    now: i64,
) -> Result<Fallout, StoreError> {
    let spaces = worker_spaces(db, id, now).await?;
    let denied = || DomainError::Unauthorized("worker maintenance scope denied".into());
    if spaces.is_empty() {
        return Err(denied().into());
    }
    let (scope, space) = match (change.scope, change.space_id.as_deref()) {
        (PauseScope::Admin, None) if viewer.admin => ("admin", ""),
        (PauseScope::Owner, None) if owns(db, id, viewer, now).await? => ("owner", ""),
        (PauseScope::Space, Some(s))
            if !s.is_empty()
                && spaces.iter().any(|x| x == s)
                && is_manager(db, s, &viewer.user_id).await? =>
        {
            ("space", s)
        }
        _ => return Err(denied().into()),
    };
    if change.run_id.is_some() != (change.action == MaintenanceAction::Cancel) {
        return Err(DomainError::Validation("only cancel requires runId".into()).into());
    }
    let key = params![id, scope, space];
    let mut fallout = Fallout::default();
    match change.action {
        MaintenanceAction::Pause => {
            if db.execute(
                "INSERT INTO worker_pauses(worker_id,scope,space_id) VALUES ($1,$2,$3) ON CONFLICT DO NOTHING",
                key,
            ).await? > 0
                && space.is_empty()
            {
                db.execute("UPDATE workers SET idle_confirmed = FALSE WHERE id=$1", params![id]).await?;
            }
        }
        MaintenanceAction::Resume => {
            db.execute(
                "DELETE FROM worker_pauses WHERE worker_id=$1 AND scope=$2 AND space_id=$3",
                key,
            ).await?;
        }
        MaintenanceAction::Cancel | MaintenanceAction::CancelAll => {
            let paused = db.one(
                "SELECT EXISTS(SELECT 1 FROM worker_pauses WHERE worker_id=$1 AND scope=$2 AND space_id=$3)",
                key,|r|r.get::<_,bool>(0),
            ).await?;
            if !paused {
                return Err(
                    DomainError::Conflict("pause this scope before cancellation".into()).into(),
                );
            }
            for run in held_runs(db, id).await? {
                if (!space.is_empty() && run.space_id != space)
                    || change.run_id.as_ref().is_some_and(|r| *r != run.id)
                {
                    continue;
                }
                if let Some(ticket) = &run.ticket_id {
                    let (_, stopped) = crate::tickets::cancel_tx(db, ticket, now).await?;
                    fallout.interrupted.extend(stopped.interrupted);
                } else {
                    fallout.interrupted.extend(crate::session::end_run(
                        db,
                        &run,
                        "aborted",
                        "cancelled for maintenance",
                        now,
                    ).await?);
                }
            }
            if change.run_id.is_some() && fallout.interrupted.is_empty() {
                return Err(
                    DomainError::Conflict("run no longer active in this scope".into()).into(),
                );
            }
        }
    }
    Ok(fallout)
}
