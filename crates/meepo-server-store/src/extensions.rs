//! A reserved call without a receipt may already have reached its destination.
use crate::db::{OptionalExtension, params};
use crate::{rows::load_run, store::PgStore};
use async_trait::async_trait;
use meepo_core::{DomainError, RunStatus};
use meepo_protocol::tool::ToolCallParams;
use meepo_server_domain::{
    check_owner,
    extensions::{BindingInput, BindingView, ExtensionStore, Reservation, Selection},
};
use serde_json::Value;

const STATS: &str = "WITH history AS (
    SELECT c.error, c.elapsed_ms, c.started_at, c.queued_ms, c.truncated FROM extension_calls c
    JOIN runs r ON r.id=c.run_id WHERE r.space_id=$1 AND c.alias=$2
)
SELECT count(*), count(error), CAST(coalesce(avg(elapsed_ms),0) AS INTEGER),
    (SELECT error FROM history WHERE error IS NOT NULL ORDER BY started_at DESC LIMIT 1),
    CAST(coalesce(avg(queued_ms),0) AS INTEGER),coalesce(count(*) FILTER(WHERE truncated),0)
FROM history";

#[async_trait]
impl ExtensionStore for PgStore {
    async fn recover_calls(&self) -> Result<(), DomainError> {
        self.write(|tx|Box::pin(async move {
            tx.execute("UPDATE extension_calls SET error='outcome_unknown' WHERE result IS NULL AND error IS NULL",&[]).await?;
            Ok(())
        })).await
    }

    async fn selections(
        &self,
        space: &str,
        for_dispatch: bool,
    ) -> Result<Vec<Selection>, DomainError> {
        let space = space.to_owned();
        let secrets = self.secrets.clone();
        self.read(move |conn| {
            Box::pin(async move {
                let stmt = conn.statement(
                    "SELECT alias,revision,installation,export,credential \
                 FROM extension_bindings \
                 WHERE space_id=$1 ORDER BY alias",
                );
                let rows = stmt.rows(params![&space]).await?;
                let mut out = Vec::new();
                for row in rows {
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
                            conn.one(STATS, params![space, alias], |r| {
                                Ok((
                                    r.get(0)?,
                                    r.get(1)?,
                                    r.get(2)?,
                                    r.get(3)?,
                                    r.get(4)?,
                                    r.get(5)?,
                                ))
                            })
                            .await?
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
        self.write(move |tx| Box::pin(async move {
            let owner: bool = tx.one(
                "SELECT EXISTS(SELECT 1 \
                 FROM space_members \
                 WHERE space_id=$1 \
                 AND user_id=$2 \
                 AND role='owner')",
                params![space, user],
                |r| r.get(0),
            ).await?;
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
                .one(
                    "SELECT revision,installation,export,credential \
                 FROM extension_bindings \
                 WHERE space_id=$1 \
                 AND alias=$2",
                    params![space, alias],
                    |r| {
                        Ok((
                            r.get::<_, u32>(0)?,
                            r.get::<_, Option<String>>(1)?,
                            r.get::<_, Option<String>>(2)?,
                            r.get::<_, Option<Vec<u8>>>(3)?,
                        ))
                    },
                ).await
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
                "INSERT INTO extension_bindings VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT(space_id,alias) DO UPDATE SET revision=excluded.revision,installation=excluded.installation,export=excluded.export,credential=excluded.credential",
                params![space, alias, next, installation_id, export_name, sealed],
            ).await?;
            tx.execute(
                "INSERT INTO extension_changes VALUES($1,$2,$3,$4,$5,$6,$7)",
                params![space, alias, next, user, now, installation_id, export_name],
            ).await?;
            Ok(())
        }))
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
            Box::pin(async move {
                let run = load_run(tx, &p.run_id).await?;
                check_owner(&run, &worker, p.dispatch_epoch, now)?;
                if run.status != RunStatus::Running {
                    return Err(DomainError::Fenced("inactive run".into()).into());
                }
                verify_call(tx, &p).await?;
                if tx
                    .execute(
                        "INSERT INTO extension_calls(run_id,call_id,binding,alias,started_at)
                 VALUES($1,$2,$3,$4,$5) ON CONFLICT DO NOTHING",
                        params![p.run_id, p.idempotency_key, p.binding_id, p.name, now],
                    )
                    .await?
                    == 1
                {
                    return Ok(Reservation::New);
                }
                let (binding, result, error): (String, Option<String>, Option<String>) = tx
                    .one(
                        "SELECT binding,result,error \
                 FROM extension_calls \
                 WHERE run_id=$1 \
                 AND call_id=$2",
                        params![p.run_id, p.idempotency_key],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .await?;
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
            Box::pin(async move {
                tx.execute(
                    "UPDATE extension_calls \
                 SET result=$1,error=$2,elapsed_ms=$3,queued_ms=$4,truncated=$5 \
                 WHERE run_id=$6 \
                 AND call_id=$7 \
                 AND binding=$8",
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
                )
                .await?;
                Ok(())
            })
        })
        .await
    }
    async fn active_runs(&self) -> Result<Vec<(String, u32)>, DomainError> {
        self.read(|conn| {
            Box::pin(async move {
                let stmt = conn.statement(
                    "SELECT id,dispatch_epoch \
                 FROM runs \
                 WHERE status IN ('dispatched','running')",
                );
                Ok(stmt
                    .map(&[], |r| Ok((r.get(0)?, r.get(1)?)))
                    .await?
                    .collect::<Result<Vec<_>, _>>()?)
            })
        })
        .await
    }
}

pub(crate) async fn verify_call(
    tx: &crate::db::Connection,
    p: &ToolCallParams,
) -> Result<(), crate::error::StoreError> {
    let events = tx.statement(
                "SELECT event \
                 FROM run_events \
                 WHERE run_id=$1 \
                 AND (((event_fields(event) #>> '{type}')='tool_call' AND (event_fields(event) #>> '{toolCallId}')=$2)
                   OR ((event_fields(event) #>> '{type}')='subagent' AND (event_fields(event) #>> '{progress,state}')='tool_call'
                   AND (event_fields(event) #>> '{progress,toolCallId}')=$2))
                 LIMIT 2",
            );
    let mut rows = events.rows(params![p.run_id, p.idempotency_key]).await?;
    let event = rows
        .next()
        .map(|r| r.get::<_, String>(0))
        .transpose()?
        .unwrap_or_default();
    let e: Value = serde_json::from_str(&event).unwrap_or_default();
    if rows.next().is_some() || !matches_call(&e, &p.name, &p.args) {
        return Err(DomainError::Validation(
            "call does not match a unique acknowledged event".into(),
        )
        .into());
    }
    Ok(())
}

// The journal preserves the actual model call. Only the adapter unwraps deferred arguments.
fn matches_call(event: &Value, name: &str, args: &Value) -> bool {
    use sha2::Digest;
    let child = event["type"] == "subagent";
    let call = if child { &event["progress"] } else { event };
    let expected = if call["toolName"] == name {
        args
    } else if call["toolName"] == "tool_call" {
        &serde_json::json!({"name":name,"arguments":args})
    } else {
        return false;
    };
    if child {
        call["argsDigest"] == format!("{:x}", sha2::Sha256::digest(expected.to_string()))
    } else {
        call["args"] == *expected
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use sha2::Digest;
    #[test]
    fn deferred_receipts_bind_both_the_inner_tool_and_its_arguments() {
        let args = json!({"query":"queues"});
        let wrapped = json!({"name":"lookup","arguments":args});
        let digest = format!("{:x}", sha2::Sha256::digest(wrapped.to_string()));
        for e in [
            json!({"toolName":"tool_call","args":wrapped}),
            json!({"type":"subagent","progress":{"toolName":"tool_call","argsDigest":digest}}),
        ] {
            assert!(matches_call(&e, "lookup", &args));
            assert!(!matches_call(&e, "other", &args));
            assert!(!matches_call(&e, "lookup", &json!({})));
        }
    }
}
