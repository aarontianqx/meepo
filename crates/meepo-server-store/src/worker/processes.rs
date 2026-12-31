//! Validate each owner against durable state. The only input a finished
//! command can contribute to a new turn is its identifier and outcome.
use super::*;
use meepo_protocol::process::{Report, Status, Verdict};
use meepo_server_domain::Turn;

pub(super) async fn sync(
    db: &Connection,
    worker: &str,
    report: Report,
    now: i64,
) -> Result<Verdict, StoreError> {
    let mut verdict = Verdict::default();
    let spaces = crate::enrollment::worker_spaces(db, worker, now).await?;
    let mut records = Vec::new();
    let mut wakes = BTreeMap::<String, Vec<String>>::new();
    let mut seen = HashSet::new();
    let owner = db.statement(
        "SELECT r.status FROM runs r LEFT JOIN sessions s ON s.id=r.session_id
        WHERE r.id=$1 AND r.space_id=$2 AND r.worker_id=$3 AND r.started_at IS NOT NULL
        AND (($4 IS NULL AND r.ticket_id IS NOT NULL AND r.status='running')
        OR (s.id=$4 AND s.closed_at IS NULL AND s.bound_worker_id=$3 AND s.workspace_epoch=$5
            AND r.status IN ('running','completed')))",
    );
    for p in report.processes {
        if !seen.insert(p.process_id.clone()) {
            continue;
        }
        let status = owner
            .one(
                params![
                    p.run_id,
                    p.space_id,
                    worker,
                    p.session_id,
                    int(p.workspace_epoch)
                ],
                |r| r.get::<_, String>(0),
            )
            .await
            .optional()?;
        if status.is_none()
            || !spaces.contains(&p.space_id)
            || crate::retrieval::isolated(db, &p.run_id).await?
        {
            verdict.retire.push(p.process_id);
            continue;
        }
        if let Some(session) = &p.session_id
            && report.notify.contains(&p.process_id)
            && status.as_deref() == Some("completed")
            && !p.status.live()
            && p.status != Status::Stopped
        {
            verdict.acknowledged.push(p.process_id.clone());
            // Never recursively wake a turn that was itself caused by a process.
            let handled: bool = db
                .one(
                    "SELECT EXISTS(SELECT 1 FROM process_receipts
                 WHERE (worker_id=$1 AND process_id=$2) OR wake_id=$3)",
                    params![worker, p.process_id, p.run_id],
                    |r| r.get(0),
                )
                .await?;
            if !handled {
                wakes
                    .entry(session.clone())
                    .or_default()
                    .push(p.process_id.clone());
            }
        }
        records.push(p);
    }
    for (id, ids) in wakes {
        let session = load_session(db, &id).await?;
        let results = records
            .iter()
            .filter(|p| ids.contains(&p.process_id))
            .map(|p| {
                serde_json::json!({
                  "processId":p.process_id,"status":p.status,"exitCode":p.exit_code
                })
            })
            .collect::<Vec<_>>();
        let text = format!(
            "<process-update>{}</process-update> Background commands ended. Inspect process_output if needed. Continue the original request or report a relevant outcome once. No new user instruction.",
            serde_json::Value::Array(results)
        );
        let (_, run) = crate::rows::queue_turn(db, &session, &Turn::System { text }, now).await?;
        for process in ids {
            db.execute(
                "INSERT INTO process_receipts(worker_id,process_id,wake_id) VALUES ($1,$2,$3)",
                params![worker, process, run.id],
            )
            .await?;
        }
    }
    let snapshot = serde_json::to_string(&records)?;
    db.execute(
        "UPDATE workers SET processes=$1::jsonb WHERE id=$2 AND processes<>$1::jsonb",
        params![snapshot, worker],
    )
    .await?;
    Ok(verdict)
}
