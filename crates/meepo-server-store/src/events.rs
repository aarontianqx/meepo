//! Plugin transitions and session delivery share one serializable commit. Only an
//! administrator-installed routine can access plugin tables. Guests never send SQL.
use crate::{
    PgStore,
    db::{Connection, OptionalExtension, params},
    error::StoreError,
    rows::{load_run, load_session, queue_turn},
};
use async_trait::async_trait;
use meepo_core::{DomainError, Run, RunStatus};
use meepo_server_domain::{Turn, check_owner, events::*};
use serde_json::{Value, json};
type Db<T> = std::result::Result<T, StoreError>;

fn invalid() -> DomainError {
    DomainError::Validation("Invalid event contract".into())
}
fn routine(namespace: &str) -> Db<String> {
    if !namespace.starts_with("plugin_")
        || namespace.len() > 63
        || !namespace
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c == b'_' || c.is_ascii_digit())
    {
        return Err(invalid().into());
    }
    Ok(format!("{namespace}.handle"))
}
async fn call(db: &Connection, source: &Source, action: &str, body: &Value, now: i64) -> Db<Value> {
    let sql = format!("SELECT {}($1,$2,$3::jsonb,$4)", routine(&source.namespace)?);
    let raw: String = db
        .one(
            &sql,
            params![source.id, action, body.to_string(), now],
            |r| r.get(0),
        )
        .await?;
    if raw.len() > 262144 {
        return Err(invalid().into());
    }
    let value: Value = serde_json::from_str(&raw)?;
    if !value.is_object() || value.get("error").is_some() {
        return Err(invalid().into());
    }
    Ok(value)
}
#[async_trait]
impl EventStore for PgStore {
    async fn install(&self, s: Source) -> Result<()> {
        let id = s.id.clone();
        self.write(move |db| Box::pin(install(db, s))).await?;
        self.installed_sources.write().await.insert(id);
        Ok(())
    }
    async fn sources(
        &self,
        space: &str,
        update: Option<(String, EventUpdate)>,
    ) -> Result<Vec<EventSource>> {
        let space = space.to_owned();
        self.write(move |db| Box::pin(sources(db, space, update)))
            .await
    }
    async fn grant(&self, source: Source, run: &Run) -> Result<Option<Grant>> {
        let run = run.clone();
        self.read(move |db| Box::pin(async move { grant(db, source, &run).await }))
            .await
    }
    async fn apply(&self, op: Operation) -> Result<Value> {
        self.write(move |db| Box::pin(apply(db, op))).await
    }
}
async fn state(db: &Connection, s: &Source) -> Db<(String, String, i64)> {
    Ok(db
        .one(
            "SELECT mode,audience,revision FROM event_sources
         WHERE id=$1 AND space_id=$2 AND namespace=$3",
            params![s.id, s.space, s.namespace],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .await
        .optional()?
        .ok_or_else(invalid)?)
}

async fn grant(db: &Connection, s: Source, run: &Run) -> Db<Option<Grant>> {
    if run.space_id != s.space {
        return Ok(None);
    }
    let (mode, audience, revision) = state(db, &s).await?;
    if mode == "disabled" {
        return Ok(None);
    }
    let route = db
        .one(
            "SELECT route FROM event_deliveries WHERE source_id=$1 AND run_id=$2",
            params![s.id, run.id],
            |r| r.get::<_, String>(0),
        )
        .await
        .optional()?;
    let scope = if route.is_some() {
        Audience::Assigned
    } else {
        let (scopes, _) = crate::retrieval::access(db, &run.id).await?;
        let assigned_mail = scopes.is_empty() && audience=="references" && db.one(
            "SELECT EXISTS(SELECT FROM session_mail m JOIN event_deliveries d ON d.run_id=m.sender_run
             WHERE m.recipient_run=$1 AND d.source_id=$2)",
            params![run.id,s.id],|r|r.get::<_,bool>(0),
        ).await?;
        if assigned_mail {
            Audience::Reference
        } else if scopes.is_empty() {
            return Ok(None);
        } else if scopes.contains(&"space") || audience == "all" {
            Audience::Member
        } else if audience == "references" {
            Audience::Reference
        } else {
            return Ok(None);
        }
    };
    Ok(Some(Grant {
        source: s,
        revision,
        audience: scope,
        route,
    }))
}
async fn deliveries(db: &Connection, s: &Source, run: &str) -> Db<Vec<String>> {
    let rows = db.statement(
        "SELECT d.delivery FROM event_deliveries d JOIN runs r ON r.id=d.run_id
         WHERE d.source_id=$1 AND (r.id=$2 OR r.merged_into_run_id=$2) ORDER BY d.ordinal",
    );
    Ok(rows
        .map(params![s.id, run], |r| r.get(0))
        .await?
        .collect::<crate::db::Result<_>>()?)
}

async fn drain(db: &Connection, s: &Source, now: i64) -> Db<()> {
    let pending = db.statement(
        "SELECT delivery,route,busy,merge_key,prompt,memory_paths FROM event_deliveries WHERE source_id=$1 AND
            run_id IS NULL AND outcome IS NULL ORDER BY ordinal LIMIT 100",
    );
    for row in pending.rows(params![s.id]).await? {
        let delivery: String = row.get(0)?;
        let route: String = row.get(1)?;
        let busy: String = row.get(2)?;
        let merge: Option<String> = row.get(3)?;
        let text: String = row.get(4)?;
        let paths: Vec<String> = row.get(5)?;
        let Some(session_id) = session_for(db, s, &route, now).await? else {
            call(db,s,"settle",&json!({"delivery":delivery,"route":route,"status":"dropped","error":"archived","started":false}),now).await?;
            db.execute(
                "UPDATE event_deliveries SET outcome='archived' WHERE source_id=$1 AND delivery=$2",
                params![s.id, delivery],
            )
            .await?;
            continue;
        };
        if busy == "if_idle"
            && db
                .one(
                    "SELECT EXISTS(SELECT FROM runs WHERE session_id=$1
              AND status IN ('running','dispatched','queued'))",
                    params![session_id],
                    |r| r.get::<_, bool>(0),
                )
                .await?
        {
            db.execute(
                "UPDATE event_deliveries SET outcome='skipped' WHERE source_id=$1 AND delivery=$2",
                params![s.id, delivery],
            )
            .await?;
            continue;
        }
        let queued = db
            .one(
                "SELECT r.id FROM event_deliveries d JOIN runs r ON r.id=d.run_id
             WHERE d.source_id=$1 AND d.merge_key=$2 AND r.session_id=$3
               AND r.status='queued' AND d.busy=$4 AND d.memory_paths=$5 LIMIT 1",
                params![s.id, merge, session_id, busy, paths],
                |r| r.get::<_, String>(0),
            )
            .await
            .optional()?;
        let id = match queued {
            Some(id) => id,
            None => {
                queue_turn(
                    db,
                    &load_session(db, &session_id).await?,
                    &Turn::System { text },
                    now,
                )
                .await?
                .1
                .id
            }
        };
        db.execute(
            "UPDATE event_deliveries SET run_id=$3 WHERE source_id=$1 AND delivery=$2",
            params![s.id, delivery, id],
        )
        .await?;
    }
    Ok(())
}
async fn settle(db: &Connection, s: &Source, now: i64) -> Db<()> {
    let stmt = db.statement(
        "SELECT d.delivery,d.route,t.status,t.error_code,t.id,t.started_at IS NOT NULL
         FROM event_deliveries d JOIN runs r ON r.id=d.run_id
         JOIN runs t ON t.id=coalesce(r.merged_into_run_id,r.id)
         WHERE d.source_id=$1 AND d.outcome IS NULL AND t.status IN ('completed','failed','dropped')
         ORDER BY d.ordinal LIMIT 100",
    );
    for row in stmt.rows(params![s.id]).await? {
        let id: String = row.get(0)?;
        let body = json!({
            "delivery":id,
            "route":row.get::<_,String>(1)?,
            "status":row.get::<_,String>(2)?,
            "error":row.get::<_,Option<String>>(3)?,
            "runId":row.get::<_,String>(4)?,
            "started":row.get::<_,bool>(5)?
        });
        let v = call(db, s, "settle", &body, now).await?;
        let outcome = if v["complete"].as_bool() == Some(true) {
            "complete"
        } else {
            "incomplete"
        };
        db.execute(
            "UPDATE event_deliveries SET outcome=$3 WHERE source_id=$1 AND delivery=$2",
            params![s.id, id, outcome],
        )
        .await?;
    }
    Ok(())
}
pub(crate) async fn steer(db: &Connection, run: &str, next: &str) -> Db<bool> {
    Ok(db
        .one(
            "SELECT EXISTS(SELECT FROM event_deliveries a JOIN event_deliveries b
         ON a.source_id=b.source_id AND a.route=b.route JOIN event_sources s ON s.id=a.source_id
         WHERE a.run_id=$1 AND b.run_id=$2 AND a.memory_paths=b.memory_paths AND b.busy='steer' AND s.mode='active')",
            params![run, next],
            |r| r.get(0),
        )
        .await?)
}

pub(crate) async fn correction(
    db: &Connection,
    run: &Run,
    batch: &str,
    now: i64,
) -> Db<Option<String>> {
    let source = db.one(
        "SELECT s.id,s.namespace FROM event_deliveries d JOIN event_sources s ON s.id=d.source_id
         JOIN runs r ON r.id=d.run_id WHERE (r.id=$1 OR r.merged_into_run_id=$1)
         AND d.check_completion AND s.mode='active'
         AND NOT EXISTS(SELECT FROM event_corrections WHERE run_id=$1) LIMIT 1",
        params![run.id], |r|Ok((r.get(0)?,r.get(1)?))
    ).await.optional()?;
    let Some((id, namespace)) = source else {
        return Ok(None);
    };
    let source = Source {
        id,
        space: run.space_id.clone(),
        namespace,
    };
    let keys = deliveries(db, &source, &run.id).await?;
    db.execute("SET LOCAL statement_timeout='3s'", &[]).await?;
    let v = call(
        db,
        &source,
        "check",
        &json!({"runId":run.id,"deliveries":keys}),
        now,
    )
    .await?;
    let Some(text) = v["correction"]
        .as_str()
        .filter(|t| !t.is_empty() && t.len() <= 4096)
    else {
        return Ok(None);
    };
    db.execute(
        "INSERT INTO event_corrections VALUES($1,$2,$3)",
        params![run.id, batch, text],
    )
    .await?;
    Ok(Some(text.into()))
}

async fn install(db: &Connection, s: Source) -> Db<()> {
    let func = format!("{}(text,text,jsonb,bigint)", routine(&s.namespace)?);
    let ready: bool = db
        .one(
            "SELECT coalesce(has_function_privilege(to_regprocedure($1),'EXECUTE'),false)",
            params![func],
            |r| r.get(0),
        )
        .await?;
    if !ready {
        return Err(invalid().into());
    }
    db.execute("INSERT INTO event_sources(id,space_id,namespace) VALUES($1,$2,$3) ON CONFLICT(id) DO NOTHING",params![s.id,s.space,s.namespace]).await?;
    state(db, &s).await?;
    Ok(())
}

async fn sources(
    db: &Connection,
    space: String,
    update: Option<(String, EventUpdate)>,
) -> Db<Vec<EventSource>> {
    if let Some((user, u)) = update {
        if !matches!(u.mode.as_str(), "active" | "paused" | "disabled")
            || !matches!(u.audience.as_str(), "members" | "references" | "all")
        {
            return Err(invalid().into());
        }
        let changed = db
            .execute(
                "UPDATE event_sources SET mode=$3,audience=$4,revision=revision+1
             WHERE space_id=$1 AND id=$2 AND revision=$5 AND EXISTS(
                 SELECT FROM space_members WHERE space_id=$1 AND user_id=$6 AND role='owner')",
                params![space, u.id, u.mode, u.audience, u.revision, user],
            )
            .await?;
        if changed != 1 {
            return Err(DomainError::Conflict("Source changed or owner required".into()).into());
        }
    }
    let list = db.statement(
        "SELECT id,mode,audience,revision,
          (SELECT count(*) FROM event_deliveries WHERE source_id=s.id AND outcome IS NULL),
          (SELECT count(*) FROM event_deliveries WHERE source_id=s.id AND outcome='incomplete')
         FROM event_sources s WHERE space_id=$1 ORDER BY id",
    );
    let mut items = list
        .map(params![space], |r| {
            Ok(EventSource {
                id: r.get(0)?,
                mode: r.get(1)?,
                audience: r.get(2)?,
                revision: r.get(3)?,
                pending: r.get(4)?,
                incomplete: r.get(5)?,
                recent: vec![],
            })
        })
        .await?
        .collect::<crate::db::Result<Vec<_>>>()?;
    let recent = db.statement(
        "SELECT d.route,r.session_id,coalesce(r.merged_into_run_id,r.id),
                coalesce(d.outcome,t.status,'pending'),d.created_at
         FROM event_deliveries d LEFT JOIN runs r ON d.run_id=r.id
         LEFT JOIN runs t ON t.id=coalesce(r.merged_into_run_id,r.id)
         WHERE d.source_id=$1 ORDER BY d.ordinal DESC LIMIT 10",
    );
    for item in &mut items {
        item.recent = recent
            .map(params![item.id], |r| {
                Ok(DeliveryView {
                    route: r.get(0)?,
                    session_id: r.get(1)?,
                    run_id: r.get(2)?,
                    status: r.get(3)?,
                    created_at: r.get(4)?,
                })
            })
            .await?
            .collect::<crate::db::Result<_>>()?;
    }
    Ok(items)
}

async fn apply(db: &Connection, op: Operation) -> Db<Value> {
    db.execute("SET LOCAL statement_timeout='3s'", &[]).await?;
    let Operation {
        source: s,
        input,
        now,
        request,
    } = op;
    let (mode, _, _) = state(db, &s).await?;
    if mode == "disabled" {
        return match request {
            Request::Tick => Ok(Value::Null),
            _ => Err(DomainError::Fenced("Source disabled".into()).into()),
        };
    }
    let output = match request {
        Request::Tool {
            worker,
            export,
            params: p,
            grant: g,
        } => {
            let run = load_run(db, &p.run_id).await?;
            check_owner(&run, &worker, p.dispatch_epoch, now)?;
            let fresh = grant(db, s.clone(), &run).await?;
            if run.status != RunStatus::Running
                || fresh.is_none_or(|a| {
                    a.revision != g.revision || !a.permits(g.audience) || a.route != g.route
                })
            {
                return Err(DomainError::Fenced("Source grant expired".into()).into());
            }
            crate::extensions::verify_call(db, &p).await?;
            if g.audience == Audience::Reference {
                let reference = input["ref"]
                    .as_str()
                    .filter(|r| !r.is_empty() && r.len() <= 256)
                    .ok_or_else(invalid)?;
                let visible=db.one(
                    "SELECT EXISTS (SELECT FROM session_events e JOIN runs r ON e.run_id=r.id
                     WHERE (r.id=$1 OR r.merged_into_run_id=$1) AND e.type='user_message'
                     AND strpos(event_fields(e.payload)->>'content',$2)>0
                     UNION ALL SELECT FROM session_mail m JOIN event_deliveries d ON d.run_id=m.sender_run WHERE m.recipient_run=$1 AND d.source_id=$3 AND strpos(m.body,$2)>0)",
                    params![run.id,reference,s.id],|r|r.get::<_,bool>(0)
                ).await?;
                if !visible {
                    return Err(
                        DomainError::Fenced("Reference missing from current input".into()).into(),
                    );
                }
            }
            let binding = p.binding_id.as_deref().ok_or_else(invalid)?;
            if let Some((b, result)) = db
                .one(
                    "SELECT binding,result FROM event_calls WHERE run_id=$1 AND call_id=$2",
                    params![run.id, p.idempotency_key],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
                )
                .await
                .optional()?
            {
                if b != binding {
                    return Err(invalid().into());
                }
                return Ok(serde_json::from_str(&result)?);
            }
            let keys = deliveries(db, &s, &run.id).await?;
            let payload = json!({
                "name":export,"args":input,"referenceOnly":g.audience==Audience::Reference,
                "route":g.route,"deliveries":keys,"runId":run.id
            });
            let v = call(db, &s, "tool", &payload, now).await?;
            let result = v.get("result").ok_or_else(invalid)?;
            if result.to_string().len() > 64000 {
                return Err(invalid().into());
            }
            db.execute(
                "INSERT INTO event_calls VALUES($1,$2,$3,$4::jsonb)",
                params![run.id, p.idempotency_key, binding, result.to_string()],
            )
            .await?;
            v
        }
        Request::Tick => {
            if mode == "active" {
                settle(db, &s, now).await?;
            }
            call(
                db,
                &s,
                "tick",
                &json!({"paused":mode=="paused","config":input}),
                now,
            )
            .await?
        }
        Request::Ingress { path } => {
            call(db, &s, "ingress", &json!({"path":path,"body":input}), now).await?
        }
    };
    if let Some(list) = output.get("deliveries") {
        for d in list
            .as_array()
            .filter(|a| a.len() <= 100)
            .ok_or_else(invalid)?
        {
            let field = |k: &str, max| {
                d[k].as_str()
                    .filter(|s| !s.trim().is_empty() && s.len() <= max)
                    .ok_or_else(invalid)
            };
            let busy = d.get("busy").map_or(Ok("wait"), |_| field("busy", 10))?;
            if !matches!(busy, "wait" | "steer" | "if_idle") {
                return Err(invalid().into());
            }
            let merge = d.get("merge").map(|_| field("merge", 256)).transpose()?;
            // Only the plugin's static instructions can declare dependencies. The
            // payload-bearing prompt must never opt itself into additional context.
            let instructions = d
                .get("instructions")
                .map(|_| field("instructions", 16384))
                .transpose()?
                .unwrap_or_default();
            let payload = field("prompt", 65536)?;
            let text = if instructions.is_empty() {
                payload.to_owned()
            } else {
                format!("{instructions}\n{payload}")
            };
            if text.len() > 65536 {
                return Err(invalid().into());
            }
            db.execute(
                "INSERT INTO event_deliveries
                 (source_id,delivery,route,busy,merge_key,prompt,check_completion,created_at,memory_paths)
                 VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9) ON CONFLICT(source_id,delivery) DO NOTHING",
                params![
                    s.id,
                    field("id", 256)?,
                    field("route", 256)?,
                    busy,
                    merge,
                    text,
                    d["check"].as_bool().unwrap_or(false),
                    now,
                    meepo_server_domain::memory_paths(instructions)
                ],
            )
            .await?;
        }
    }
    if mode == "active" {
        drain(db, &s, now).await?
    }
    Ok(output["result"].clone())
}

async fn session_for(db: &Connection, s: &Source, route: &str, now: i64) -> Db<Option<String>> {
    let existing = db
        .one(
            "SELECT window_id FROM event_routes WHERE source_id=$1 AND route=$2",
            params![s.id, route],
            |r| r.get::<_, String>(0),
        )
        .await
        .optional()?;
    let window = if let Some(id) = existing {
        id
    } else {
        let title = format!("{} · {}", s.id, route)
            .chars()
            .take(160)
            .collect::<String>();
        let id = crate::windows::create(db, &s.space, &title, now).await?;
        db.execute(
            "INSERT INTO event_routes VALUES($1,$2,$3)",
            params![s.id, route, id],
        )
        .await?;
        id
    };
    crate::windows::open(db, &s.space, &window, now).await
}
