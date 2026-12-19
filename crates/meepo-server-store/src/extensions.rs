//! A reserved call without a receipt may already have reached its destination.
use crate::{rows::load_run, store::SqliteStore};
use async_trait::async_trait;
use meepo_core::{DomainError, RunStatus};
use meepo_protocol::tool::ToolCallParams;
use meepo_server_domain::{
    check_owner,
    extensions::{BindingInput, BindingView, ExtensionStore, Reservation, Selection},
};
use rusqlite::{OptionalExtension, params};
use serde_json::Value;

const STATS: &str = "WITH history AS (
    SELECT c.error, c.elapsed_ms, c.started_at, c.queued_ms, c.truncated FROM extension_calls c
    JOIN runs r ON r.id=c.run_id WHERE r.space_id=?1 AND c.alias=?2
)
SELECT count(*), count(error), CAST(coalesce(avg(elapsed_ms),0) AS INTEGER),
    (SELECT error FROM history WHERE error IS NOT NULL ORDER BY started_at DESC LIMIT 1),
    CAST(coalesce(avg(queued_ms),0) AS INTEGER),coalesce(sum(truncated),0)
FROM history";

#[async_trait]
impl ExtensionStore for SqliteStore {
    async fn recover_calls(&self) -> Result<(), DomainError> {
        self.write(|tx|{
            tx.execute("UPDATE extension_calls SET error='outcome_unknown' WHERE result IS NULL AND error IS NULL",[])?;
            Ok(())
        }).await
    }

    async fn selections(
        &self,
        space: &str,
        for_dispatch: bool,
    ) -> Result<Vec<Selection>, DomainError> {
        let space = space.to_owned();
        let secrets = self.secrets.clone();
        self.read(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT alias,revision,installation,export,credential \
                 FROM extension_bindings \
                 WHERE space_id=? ORDER BY alias",
            )?;
            let mut rows = stmt.query([&space])?;
            let mut out = Vec::new();
            while let Some(row) = rows.next()? {
                let alias: String = row.get(0)?;
                let sealed: Option<Vec<u8>> = row.get(4)?;
                let key = if for_dispatch {
                    sealed
                        .as_ref()
                        .map(|v| secrets.open(&format!("extension/{space}/{alias}"), v))
                        .transpose()?
                } else {
                    None
                };
                let (calls, failures, average_ms, last_error, average_queue_ms, truncated) =
                    if for_dispatch {
                        (0, 0, 0, None, 0, 0)
                    } else {
                        conn.query_row(STATS, params![space, alias], |r| {
                            Ok((
                                r.get(0)?,
                                r.get(1)?,
                                r.get(2)?,
                                r.get(3)?,
                                r.get(4)?,
                                r.get(5)?,
                            ))
                        })?
                    };
                out.push(Selection {
                    view: BindingView {
                        alias,
                        revision: row.get(1)?,
                        installation_id: row.get(2)?,
                        export_name: row.get(3)?,
                        has_key: sealed.is_some(),
                        calls,
                        failures,
                        average_ms,
                        average_queue_ms,
                        truncated,
                        last_error,
                    },
                    key,
                });
            }
            Ok(out)
        })
        .await
    }
    async fn select(
        &self,
        space: &str,
        user: &str,
        input: BindingInput,
        now: i64,
    ) -> Result<(), DomainError> {
        let space = space.to_owned();
        let user = user.to_owned();
        let secrets = self.secrets.clone();
        self.write(move |tx| {
            let owner: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 \
                 FROM space_members \
                 WHERE space_id=? \
                 AND user_id=? \
                 AND role='owner')",
                params![space, user],
                |r| r.get(0),
            )?;
            if !owner {
                return Err(DomainError::Unauthorized("space owner required".into()).into());
            }
            let BindingInput {
                alias,
                revision,
                installation_id,
                export_name,
                credential,
                clear_credential,
            } = input;
            let old = tx
                .query_row(
                    "SELECT revision,installation,export,credential \
                 FROM extension_bindings \
                 WHERE space_id=? \
                 AND alias=?",
                    params![space, alias],
                    |r| {
                        Ok((
                            r.get::<_, u32>(0)?,
                            r.get::<_, Option<String>>(1)?,
                            r.get::<_, Option<String>>(2)?,
                            r.get::<_, Option<Vec<u8>>>(3)?,
                        ))
                    },
                )
                .optional()?
                .unwrap_or_default();
            if old.0 != revision {
                return Err(
                    DomainError::Conflict("extension settings changed; reload".into()).into(),
                );
            }
            let next = revision
                .checked_add(1)
                .ok_or_else(|| DomainError::Conflict("revision exhausted".into()))?;
            let sealed = if let Some(value) = credential {
                Some(secrets.seal(&format!("extension/{space}/{alias}"), &value)?)
            } else if clear_credential || installation_id != old.1 || export_name != old.2 {
                None
            } else {
                old.3
            };
            tx.execute(
                "INSERT OR REPLACE INTO extension_bindings VALUES(?,?,?,?,?,?)",
                params![space, alias, next, installation_id, export_name, sealed],
            )?;
            tx.execute(
                "INSERT INTO extension_changes VALUES(?,?,?,?,?,?,?)",
                params![space, alias, next, user, now, installation_id, export_name],
            )?;
            Ok(())
        })
        .await
    }
    async fn reserve(
        &self,
        worker: &str,
        p: &ToolCallParams,
        now: i64,
    ) -> Result<Reservation, DomainError> {
        let worker = worker.to_owned();
        let p = p.clone();
        self.write(move |tx| {
            let run = load_run(tx, &p.run_id)?;
            check_owner(&run, &worker, p.dispatch_epoch, now)?;
            if run.status != RunStatus::Running {
                return Err(DomainError::Fenced("inactive run".into()).into());
            }
            let mut events = tx.prepare(
                "SELECT event \
                 FROM run_events \
                 WHERE run_id=? \
                 AND ((json_extract(event,'$.type')='tool_call' AND json_extract(event,'$.toolCallId')=?2)
                   OR (json_extract(event,'$.type')='subagent' AND json_extract(event,'$.progress.state')='tool_call'
                   AND json_extract(event,'$.progress.toolCallId')=?2))
                 LIMIT 2",
            )?;
            let mut rows = events.query(params![p.run_id, p.idempotency_key])?;
            let event = rows
                .next()?
                .map(|r| r.get::<_, String>(0))
                .transpose()?
                .unwrap_or_default();
            let e: Value = serde_json::from_str(&event).unwrap_or_default();
            use sha2::Digest;
            let matches=if e["type"]=="subagent"{
                let progress=&e["progress"];
                progress["toolName"]==p.name && progress["argsDigest"]==format!("{:x}",sha2::Sha256::digest(p.args.to_string()))
            }else{e["toolName"]==p.name && e["args"]==p.args};
            if rows.next()?.is_some() || !matches {
                return Err(DomainError::Validation(
                    "call does not match a unique acknowledged event".into(),
                )
                .into());
            }
            if tx.execute(
                "INSERT OR IGNORE INTO extension_calls(run_id,call_id,binding,alias,started_at) \
                 VALUES(?,?,?,?,?)",
                params![p.run_id, p.idempotency_key, p.binding_id, p.name, now],
            )? == 1
            {
                return Ok(Reservation::New);
            }
            let (binding, result, error): (String, Option<String>, Option<String>) = tx.query_row(
                "SELECT binding,result,error \
                 FROM extension_calls \
                 WHERE run_id=? \
                 AND call_id=?",
                params![p.run_id, p.idempotency_key],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
            if Some(binding) != p.binding_id {
                return Err(DomainError::Conflict("binding changed".into()).into());
            }
            Ok(Reservation::Completed(match result {
                Some(v) => Ok(serde_json::from_str(&v)?),
                None => Err(DomainError::Conflict(
                    error.unwrap_or_else(|| "outcome_unknown".into()),
                )),
            }))
        })
        .await
    }
    async fn finish_call(
        &self,
        p: &ToolCallParams,
        outcome: &Result<Value, &'static str>,
        ms: i64,
        queued_ms: i64,
    ) -> Result<(), DomainError> {
        let p = p.clone();
        let truncated = outcome.as_ref().is_ok_and(|v| v["truncated"] == true);
        let result = outcome.as_ref().ok().map(Value::to_string);
        let error = outcome.as_ref().err().copied();
        self.write(move |tx| {
            tx.execute(
                "UPDATE extension_calls \
                 SET result=?,error=?,elapsed_ms=?,queued_ms=?,truncated=? \
                 WHERE run_id=? \
                 AND call_id=? \
                 AND binding=?",
                params![
                    result,
                    error,
                    ms,
                    queued_ms,
                    truncated,
                    p.run_id,
                    p.idempotency_key,
                    p.binding_id
                ],
            )?;
            Ok(())
        })
        .await
    }
    async fn active_runs(&self) -> Result<Vec<(String, u32)>, DomainError> {
        self.read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id,dispatch_epoch \
                 FROM runs \
                 WHERE status IN ('dispatched','running')",
            )?;
            Ok(stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<Vec<_>, _>>()?)
        })
        .await
    }
}
