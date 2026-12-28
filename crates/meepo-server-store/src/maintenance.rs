//! Pause sources compose independently. Authorization and cancellation use the same snapshot.
use meepo_core::{DomainError, RunStatus, WorkerNode, WorkerPhase, WorkerTask};
use meepo_server_domain::{
    Fallout, MaintenanceAction, MaintenanceChange, PauseScope, WorkerViewer,
};
use rusqlite::{Connection, params};

use crate::enrollment::{is_manager, worker_spaces};
use crate::error::StoreError;
use crate::worker::held_runs;

fn owns(db: &Connection, id: &str, viewer: &WorkerViewer, now: i64) -> Result<bool, StoreError> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM enrollments e WHERE worker_id=?1 AND issued_by_user_id=?2
        AND revoked_at IS NULL AND (expires_at IS NULL OR expires_at>?3))",
        params![id, viewer.user_id, now],
        |r| r.get(0),
    )?)
}

pub(crate) fn project(
    db: &Connection,
    node: &mut WorkerNode,
    viewer: &WorkerViewer,
    now: i64,
) -> Result<bool, StoreError> {
    let view = &mut node.maintenance;
    view.admin = viewer.admin;
    view.owner = owns(db, &node.id, viewer, now)?;
    for space in worker_spaces(db, &node.id, now)? {
        if view.admin || view.owner || is_manager(db, &space, &viewer.user_id)? {
            node.space_ids.push(space);
        }
    }
    if node.space_ids.is_empty() {
        return Ok(false);
    }
    let mut pauses = db
        .prepare("SELECT scope,space_id FROM worker_pauses WHERE worker_id=?1 ORDER BY space_id")?;
    for row in pauses.query_map([&node.id], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })? {
        let (scope, id) = row?;
        match scope.as_str() {
            "owner" => view.owner_paused = true,
            "admin" => view.admin_paused = true,
            _ if node.space_ids.contains(&id) => view.paused_spaces.push(id),
            _ => {}
        }
    }
    let runs = held_runs(db, &node.id)?;
    view.idle_confirmed = (view.owner_paused || view.admin_paused)
        && runs.is_empty()
        && db.query_row(
            "SELECT idle_confirmed FROM workers WHERE id=?1",
            [&node.id],
            |r| r.get::<_, bool>(0),
        )?;
    let raw: String = db.query_row(
        "SELECT processes FROM workers WHERE id=?1",
        [&node.id],
        |r| r.get(0),
    )?;
    let processes: Vec<meepo_protocol::process::Process> = serde_json::from_str(&raw)?;
    let mut managers = std::collections::HashMap::new();
    for p in processes {
        view.idle_confirmed &= !p.status.live();
        if !node.space_ids.contains(&p.space_id) {
            continue;
        }
        let manager = match managers.get(&p.space_id) {
            Some(v) => *v,
            None => {
                let v = is_manager(db, &p.space_id, &viewer.user_id)?;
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

pub(crate) fn apply(
    db: &Connection,
    id: &str,
    viewer: &WorkerViewer,
    change: MaintenanceChange,
    now: i64,
) -> Result<Fallout, StoreError> {
    let spaces = worker_spaces(db, id, now)?;
    let denied = || DomainError::Unauthorized("worker maintenance scope denied".into());
    if spaces.is_empty() {
        return Err(denied().into());
    }
    let (scope, space) = match (change.scope, change.space_id.as_deref()) {
        (PauseScope::Admin, None) if viewer.admin => ("admin", ""),
        (PauseScope::Owner, None) if owns(db, id, viewer, now)? => ("owner", ""),
        (PauseScope::Space, Some(s))
            if !s.is_empty()
                && spaces.iter().any(|x| x == s)
                && is_manager(db, s, &viewer.user_id)? =>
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
                "INSERT OR IGNORE INTO worker_pauses(worker_id,scope,space_id) VALUES (?1,?2,?3)",
                key,
            )? > 0
                && space.is_empty()
            {
                db.execute("UPDATE workers SET idle_confirmed=0 WHERE id=?1", [id])?;
            }
        }
        MaintenanceAction::Resume => {
            db.execute(
                "DELETE FROM worker_pauses WHERE worker_id=?1 AND scope=?2 AND space_id=?3",
                key,
            )?;
        }
        MaintenanceAction::Cancel | MaintenanceAction::CancelAll => {
            let paused=db.query_row(
                "SELECT EXISTS(SELECT 1 FROM worker_pauses WHERE worker_id=?1 AND scope=?2 AND space_id=?3)",
                key,|r|r.get::<_,bool>(0),
            )?;
            if !paused {
                return Err(
                    DomainError::Conflict("pause this scope before cancellation".into()).into(),
                );
            }
            for run in held_runs(db, id)? {
                if (!space.is_empty() && run.space_id != space)
                    || change.run_id.as_ref().is_some_and(|r| *r != run.id)
                {
                    continue;
                }
                if let Some(ticket) = &run.ticket_id {
                    let (_, stopped) = crate::tickets::cancel_tx(db, ticket, now)?;
                    fallout.interrupted.extend(stopped.interrupted);
                } else {
                    fallout.interrupted.extend(crate::session::end_run(
                        db,
                        &run,
                        "aborted",
                        "cancelled for maintenance",
                        now,
                    )?);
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
