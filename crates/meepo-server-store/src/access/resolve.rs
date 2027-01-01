use super::*;
use crate::{
    SecretKey,
    rows::{load_session, queue_turn},
};
use meepo_protocol::tool::Operation;
use meepo_server_domain::Turn;

pub(super) async fn current(db: &Db, w: &Window) -> Tx<Option<String>> {
    let channel = crate::channel::load_channel(db, &w.channel).await?;
    let admitted = channel.space_id == w.space
        && channel.app_id == w.app
        && if w.direct {
            channel.allowed_open_ids.is_empty() || channel.allowed_open_ids.contains(&w.sender)
        } else {
            channel.bound_chat_ids.contains(&w.chat)
        };
    Ok(admitted.then(|| format!("im/{}/{}", channel.kind.as_str(), w.app)))
}

pub(super) async fn authorize(
    db: &Db,
    key: &SecretKey,
    worker: &str,
    r: &AccessRequest,
    spaces: &[String],
    channel: Option<meepo_server_domain::ChannelKind>,
    now: i64,
) -> Tx<Decision> {
    if crate::retrieval::isolated(db, &r.run_id).await? {
        return Err(denied().into());
    }
    let (space, person, interactive): (String, Option<String>, bool) = db
        .one(
            "SELECT r.space_id, o.principal, a.mode IN ('dm','group') AND NOT o.resumed AND
             r.session_id IS NOT NULL AND NOT EXISTS(SELECT 1 FROM runs n
             WHERE n.session_id=r.session_id AND n.ordinal>r.ordinal) FROM runs r
             LEFT JOIN access_origins o ON o.subject_id=r.id
             LEFT JOIN search_authority a ON a.subject_id=r.id
             WHERE (o.subject_id IS NULL OR EXISTS(SELECT FROM external_identities i
               WHERE i.generation=o.identity_generation AND i.principal=o.principal AND NOT i.disabled AND NOT EXISTS(SELECT FROM space_suspensions b WHERE b.space_id=r.space_id AND b.principal=o.principal)))
             AND r.id=$1 AND r.worker_id=$2 AND r.dispatch_epoch=$3 AND r.status='running' AND
             r.lease_expires_at>$4 AND (r.deadline_at IS NULL OR r.deadline_at>$5)",
            params![r.run_id, worker, r.dispatch_epoch, now, now],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get::<_, Option<bool>>(2)?.unwrap_or(false),
                ))
            },
        )
        .await
        .optional()?
        .ok_or_else(|| DomainError::Fenced("Execution expired".into()))?;

    let p = &r.provider;
    let personal = person.as_deref().unwrap_or("");
    let shared = format!("space:{space}");
    let status = matches!(
        r.operation,
        Operation::Status | Operation::ApplicationStatus
    );
    let audit = async |outcome: &str| -> Tx<()> {
        if status {
            return Ok(());
        }
        db.execute(
            "INSERT INTO access_audit(space_id, owner, provider_key, worker_id, command, operation, outcome, recorded_at)
             VALUES($1,$2,$3,$4,$5,$6,$7,$8)",
            params![
                space,
                personal,
                p,
                worker,
                r.command,
                format!("{:?}", r.operation),
                outcome,
                now
            ],
        ).await?;
        Ok(())
    };
    if !spaces.is_empty() && !spaces.contains(&space) {
        audit("out_of_scope").await?;
        return Ok(Decision::Block("provider unavailable in this space"));
    }
    let Some(v) = db
        .one(
            "SELECT * FROM access_policy WHERE space_id=$1 AND provider_key=$2 AND enabled",
            params![space, p],
            policy,
        )
        .await
        .optional()?
    else {
        audit("disabled").await?;
        return Ok(Decision::Block("provider disabled in this space"));
    };
    let application = if let Some(kind) = channel {
        // A removed IM origin cannot silently acquire a replacement bot. Console
        // and webhook runs have no origin and resolve the target in their own space.
        let binding = db
            .one(
                "SELECT c.id,c.app_id FROM run_applications a
            JOIN channels c ON c.id=a.channel_id AND c.app_id=a.app_id AND c.space_id=$1 AND c.kind=a.kind
            LEFT JOIN access_origins o ON o.subject_id=a.run_id
            WHERE a.run_id=$2 AND a.kind=$3 AND (o.channel_id IS NULL OR EXISTS(
              SELECT 1 FROM channels src WHERE src.id=o.channel_id AND src.space_id=c.space_id))",
                params![space, r.run_id, kind.as_str()],
                |row| {
                    Ok(Application {
                        channel: row.get(0)?,
                        app: row.get(1)?,
                        space: space.clone(),
                    })
                },
            )
            .await
            .optional()?;
        let Some(binding) = binding else {
            audit("channel_unavailable").await?;
            return Ok(Decision::Block(
                "channel missing or changed during this run",
            ));
        };
        Some(binding)
    } else {
        None
    };
    if matches!(
        r.operation,
        Operation::Application | Operation::ApplicationStatus
    ) {
        return if let Some(binding) = application {
            audit("application").await?;
            Ok(Decision::Application(binding))
        } else {
            Ok(Decision::Block("provider has no application identity"))
        };
    }
    if r.operation == Operation::Wait {
        let armed = interactive
            && db
                .execute(
                    "UPDATE access_pending SET armed = TRUE
                 WHERE run_id=$1 AND provider_key=$2 AND principal=$3 AND expires_at>$4",
                    params![r.run_id, p, personal, now],
                )
                .await?
                == 1;
        return Ok(if armed {
            Decision::Missing
        } else {
            Decision::Block("no pending request")
        });
    }
    if r.operation == Operation::Exec && !v.allow_exec {
        audit("forbidden").await?;
        return Ok(Decision::Block("custom execution disabled in this space"));
    }
    let grant = db
        .one(
            "SELECT g.id, g.owner, g.connection_id, g.allow_exec, pin.grant_id
             FROM access_grants g
             LEFT JOIN access_pins pin ON pin.run_id=$1 AND pin.provider_key=g.provider_key
             WHERE g.space_id=$2 AND g.provider_key=$3 AND g.owner IN ($4,$5)
             ORDER BY g.owner=$4 DESC LIMIT 1",
            params![r.run_id, space, p, personal, shared],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, bool>(3)?,
                    row.get::<_, Option<String>>(4)?,
                ))
            },
        )
        .await
        .optional()?;
    // An IM turn cannot acquire the service account by losing its personal grant.
    let delegated = person.is_some()
        && db
            .one(
                "SELECT EXISTS(SELECT FROM runs r WHERE r.id=$1 AND
            (r.ticket_id IS NOT NULL OR EXISTS(SELECT FROM session_mail WHERE recipient_run=r.id)
             OR EXISTS(SELECT FROM schedule_fires f WHERE f.work_id=r.id)))",
                params![r.run_id],
                |row| row.get::<_, bool>(0),
            )
            .await?;
    let automated = person.is_none()
        && db
            .one(
                "SELECT EXISTS(SELECT FROM event_deliveries WHERE run_id=$1) OR
            EXISTS(SELECT FROM runs r JOIN sessions s ON s.id=r.session_id
                   WHERE r.id=$1 AND s.channel_id IS NULL AND
                       (EXISTS(SELECT FROM event_routes e WHERE e.window_id=s.window_id) OR
                        EXISTS(SELECT FROM schedules sc WHERE sc.window_id=s.window_id AND sc.team))) OR
            EXISTS(SELECT FROM
            schedule_fires f JOIN runs r ON r.id=$1 WHERE f.work_id IN (r.id,r.ticket_id)) OR
            EXISTS(SELECT FROM search_authority WHERE subject_id=$1 AND service IS NOT NULL)",
                params![r.run_id],
                |row| row.get::<_, bool>(0),
            )
            .await?;
    if let Some((grant, owner, Some(connection), exec, pin)) = grant
        && (owner != shared
            || (!delegated
                && channel.is_none()
                && v.allow_shared
                && (!v.automation_only || automated)))
        && (r.operation != Operation::Exec || exec)
    {
        if pin.as_ref() != Some(&grant) {
            audit("changed").await?;
            return Ok(Decision::Block(
                "account changed during this run. Start a new request",
            ));
        }
        // A status probe must never open, renew or deliver a credential.
        if status {
            return Ok(Decision::Binding {
                shared: owner == shared,
                exec: exec && v.allow_exec,
            });
        }
        let (sealed, revision): (Vec<u8>, i64) = db
            .one(
                "SELECT sealed, revision FROM access_connections
             WHERE id=$1 AND provider_key=$2 AND owner=$3",
                params![connection, p, owner],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .await?;
        let account: Account = serde_json::from_str(&key.open(&connection, &sealed)?)?;
        if let Some(app) = application
            && account.fields.get("client_id") != Some(&app.app)
        {
            audit("changed").await?;
            return Ok(Decision::Block(
                "OAuth application changed. Reconnect via /auth",
            ));
        }
        if account.expires.is_none_or(|expiry| expiry > now + 60_000) {
            audit(if owner == shared {
                "shared"
            } else {
                "personal"
            })
            .await?;
        }
        db.execute(
            "DELETE FROM access_pending WHERE run_id=$1 AND provider_key=$2",
            params![r.run_id, p],
        )
        .await?;
        return Ok(Decision::Allow(Permit {
            space,
            grant,
            connection,
            revision,
            account,
        }));
    }
    audit("missing").await?;
    if person.is_none() {
        return Ok(Decision::Block("this task has no personal identity"));
    }
    if !status && interactive {
        db.execute(
            "INSERT INTO access_pending(run_id, provider_key, principal, requires_exec, expires_at)
             VALUES($1,$2,$3,$4,$5)
             ON CONFLICT(run_id) DO UPDATE
             SET provider_key=excluded.provider_key, requires_exec=excluded.requires_exec
             WHERE NOT access_pending.armed",
            params![
                r.run_id,
                p,
                personal,
                r.operation == Operation::Exec,
                now + 1800000
            ],
        )
        .await?;
    }
    Ok(Decision::Missing)
}

pub(super) async fn advance(db: &Db, now: i64) -> Tx<Vec<Pending>> {
    db.execute(
        "DELETE FROM access_pending
         WHERE expires_at<=$1 OR EXISTS(SELECT 1 FROM runs r
         JOIN sessions s ON r.session_id=s.id
         WHERE r.id=access_pending.run_id AND (s.closed_at IS NOT NULL OR r.status NOT IN
         ('running','completed') OR (r.status='completed' AND NOT armed)))",
        params![now],
    )
    .await?;
    let stmt = db.statement(
        "SELECT a.run_id, a.provider_key, r.session_id, o.channel_id, o.sender, c.app_id, r.space_id,
         a.principal, a.notified, EXISTS(SELECT 1 FROM access_grants g
         JOIN access_policy p USING(space_id, provider_key)
         WHERE g.space_id=r.space_id AND g.owner=a.principal AND g.provider_key=a.provider_key AND
         g.connection_id IS NOT NULL AND p.enabled AND (NOT a.requires_exec OR (g.allow_exec AND
         p.allow_exec))) FROM access_pending a
         JOIN runs r ON a.run_id=r.id
         JOIN access_origins o ON o.subject_id=r.id
         JOIN channels c ON o.channel_id=c.id
         JOIN external_identities i ON i.generation=o.identity_generation AND i.principal=o.principal
           AND i.issuer='im/'||c.kind||'/'||c.app_id AND i.subject=o.sender AND NOT i.disabled
         WHERE r.status='completed' AND a.armed ORDER BY r.completed_at",
    );
    let mut rows = stmt.rows(&[]).await?;
    let mut due = vec![];
    for r in rows.by_ref() {
        let run: String = r.get(0)?;
        let provider: String = r.get(1)?;
        let sid: String = r.get(2)?;
        let s = load_session(db, &sid).await?;
        let Some(anchor) = crate::im::turn_target(db, &run).await?.anchor_message_id else {
            continue;
        };
        let sender: String = r.get(4)?;
        let w = Window {
            channel: r.get(3)?,
            space: r.get(6)?,
            app: r.get(5)?,
            direct: s.thread_id == sender,
            sender,
            chat: s.chat_id.clone(),
            thread: s.kind == meepo_core::SessionKind::Thread,
            anchor,
        };
        if current(db, &w).await?.is_none() {
            continue;
        }
        if r.get::<_, bool>(9)? {
            due.push((run, provider, w, Some(s)))
        } else if !r.get::<_, bool>(8)? {
            due.push((run, provider, w, None))
        }
    }
    drop(rows);
    let mut notices = vec![];
    for (run, provider, window, session) in due {
        if let Some(s) = session {
            if db
                .execute("DELETE FROM access_pending WHERE run_id=$1", params![&run])
                .await?
                != 1
            {
                continue;
            }
            let turn = Turn::System {
                text: format!(
                    "Authorization for {provider} is now available. Check prior results and current state, then continue only the unfinished user request. Never repeat completed actions."
                ),
            };
            let (_, next) = queue_turn(db, &s, &turn, now).await?;
            crate::retrieval::resume(db, &run, &next.id).await?;
        } else {
            notices.push(Pending {
                run,
                provider,
                window,
            })
        }
    }
    Ok(notices)
}
