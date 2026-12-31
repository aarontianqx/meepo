use super::*;
use crate::{
    SecretKey,
    rows::{load_session, queue_turn},
};
use meepo_protocol::tool::Operation;
use meepo_server_domain::Turn;

pub(super) fn current(db: &Db, w: &Window) -> Tx<bool> {
    let channel = crate::channel::load_channel(db, &w.channel)?;
    Ok(channel.space_id == w.space
        && channel.app_id == w.app
        && if w.direct {
            channel.allowed_open_ids.is_empty() || channel.allowed_open_ids.contains(&w.sender)
        } else {
            channel.bound_chat_ids.contains(&w.chat)
        })
}

pub(super) fn authorize(
    db: &Db,
    key: &SecretKey,
    worker: &str,
    r: &AccessRequest,
    spaces: &[String],
    channel: Option<meepo_server_domain::ChannelKind>,
    now: i64,
) -> Tx<Decision> {
    if crate::retrieval::isolated(db, &r.run_id)? {
        return Err(denied().into());
    }
    let (space, person, interactive): (String, Option<String>, bool) = db
        .query_row(
            "SELECT r.space_id, o.principal, a.mode IN ('dm','group') AND NOT o.resumed AND
             r.session_id IS NOT NULL AND NOT EXISTS(SELECT 1 FROM runs n
             WHERE n.session_id=r.session_id AND n.rowid>r.rowid) FROM runs r
             LEFT JOIN access_origins o ON o.subject=r.id
             LEFT JOIN search_authority a ON a.subject=r.id
             WHERE r.id=? AND r.worker_id=? AND r.dispatch_epoch=? AND r.status='running' AND
             r.lease_expires_at>? AND (r.deadline_at IS NULL OR r.deadline_at>?)",
            params![r.run_id, worker, r.dispatch_epoch, now, now],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get::<_, Option<bool>>(2)?.unwrap_or(false),
                ))
            },
        )
        .optional()?
        .ok_or_else(|| DomainError::Fenced("Execution expired".into()))?;

    let p = &r.provider;
    let personal = person.as_deref().unwrap_or("");
    let shared = format!("space:{space}");
    let status = matches!(
        r.operation,
        Operation::Status | Operation::ApplicationStatus
    );
    let audit = |outcome: &str| -> Tx<()> {
        if status {
            return Ok(());
        }
        db.execute(
            "INSERT INTO access_audit(space, owner, provider, worker, command, operation, outcome, at)
             VALUES(?,?,?,?,?,?,?,?)",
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
        )?;
        Ok(())
    };
    if !spaces.is_empty() && !spaces.contains(&space) {
        audit("out_of_scope")?;
        return Ok(Decision::Block("provider unavailable in this space"));
    }
    let Some(v) = db
        .query_row(
            "SELECT * FROM access_policy WHERE space=? AND provider=? AND enabled",
            params![space, p],
            policy,
        )
        .optional()?
    else {
        audit("disabled")?;
        return Ok(Decision::Block("provider disabled in this space"));
    };
    let application = if let Some(kind) = channel {
        // A removed IM origin cannot silently acquire a replacement bot. Console
        // and webhook runs have no origin and resolve the target in their own space.
        let binding = db
            .query_row(
                "SELECT c.id,c.app_id FROM run_applications a
            JOIN channels c ON c.id=a.channel AND c.app_id=a.app AND c.space_id=? AND c.kind=a.kind
            LEFT JOIN access_origins o ON o.subject=a.run
            WHERE a.run=? AND a.kind=? AND (o.channel IS NULL OR EXISTS(
              SELECT 1 FROM channels src WHERE src.id=o.channel AND src.space_id=c.space_id))",
                params![space, r.run_id, kind.as_str()],
                |row| {
                    Ok(Application {
                        channel: row.get(0)?,
                        app: row.get(1)?,
                        space: space.clone(),
                    })
                },
            )
            .optional()?;
        let Some(binding) = binding else {
            audit("channel_unavailable")?;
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
            audit("application")?;
            Ok(Decision::Application(binding))
        } else {
            Ok(Decision::Block("provider has no application identity"))
        };
    }
    if r.operation == Operation::Wait {
        let armed = interactive
            && db.execute(
                "UPDATE access_pending SET armed=1
                 WHERE run=? AND provider=? AND principal=? AND expires>?",
                params![r.run_id, p, personal, now],
            )? == 1;
        return Ok(if armed {
            Decision::Missing
        } else {
            Decision::Block("no pending request")
        });
    }
    if r.operation == Operation::Exec && !v.allow_exec {
        audit("forbidden")?;
        return Ok(Decision::Block("custom execution disabled in this space"));
    }
    let grant = db
        .query_row(
            "SELECT g.id, g.owner, g.connection, g.allow_exec, pin.grant_id
             FROM access_grants g
             LEFT JOIN access_pins pin ON pin.run=?1 AND pin.provider=g.provider
             WHERE g.space=?2 AND g.provider=?3 AND g.owner IN (?4,?5)
             ORDER BY g.owner=?4 DESC LIMIT 1",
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
        .optional()?;
    if let Some((grant, owner, Some(connection), exec, pin)) = grant
        && (owner != shared
            || (channel.is_none() && v.allow_shared && r.operation != Operation::Exec))
        && (r.operation != Operation::Exec || exec)
    {
        if pin.as_ref() != Some(&grant) {
            audit("changed")?;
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
        let (sealed, revision): (Vec<u8>, i64) = db.query_row(
            "SELECT sealed, revision FROM access_connections
             WHERE id=? AND provider=? AND owner=?",
            params![connection, p, owner],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let account: Account = serde_json::from_str(&key.open(&connection, &sealed)?)?;
        if let Some(app) = application
            && account.fields.get("client_id") != Some(&app.app)
        {
            audit("changed")?;
            return Ok(Decision::Block(
                "OAuth application changed. Reconnect via /auth",
            ));
        }
        if account.expires.is_none_or(|expiry| expiry > now + 60_000) {
            audit(if owner == shared {
                "shared"
            } else {
                "personal"
            })?;
        }
        db.execute(
            "DELETE FROM access_pending WHERE run=? AND provider=?",
            params![r.run_id, p],
        )?;
        return Ok(Decision::Allow(Permit {
            space,
            grant,
            connection,
            revision,
            account,
        }));
    }
    audit("missing")?;
    if person.is_none() {
        return Ok(Decision::Block("this task has no personal identity"));
    }
    if !status && interactive {
        db.execute(
            "INSERT INTO access_pending(run, provider, principal, requires_exec, expires)
             VALUES(?,?,?,?,?)
             ON CONFLICT(run) DO UPDATE
             SET provider=excluded.provider, requires_exec=excluded.requires_exec
             WHERE NOT armed",
            params![
                r.run_id,
                p,
                personal,
                r.operation == Operation::Exec,
                now + 1800000
            ],
        )?;
    }
    Ok(Decision::Missing)
}

pub(super) fn advance(db: &Db, now: i64) -> Tx<Vec<Pending>> {
    db.execute(
        "DELETE FROM access_pending
         WHERE expires<=? OR EXISTS(SELECT 1 FROM runs r
         JOIN sessions s ON r.session_id=s.id
         WHERE r.id=access_pending.run AND (s.closed_at IS NOT NULL OR r.status NOT IN
         ('running','completed') OR (r.status='completed' AND NOT armed)))",
        [now],
    )?;
    let mut stmt = db.prepare(
        "SELECT a.run, a.provider, r.session_id, o.channel, o.sender, c.app_id, r.space_id,
         a.principal, a.notified, EXISTS(SELECT 1 FROM access_grants g
         JOIN access_policy p USING(space, provider)
         WHERE g.space=r.space_id AND g.owner=a.principal AND g.provider=a.provider AND
         g.connection IS NOT NULL AND p.enabled AND (NOT a.requires_exec OR (g.allow_exec AND
         p.allow_exec))) FROM access_pending a
         JOIN runs r ON a.run=r.id
         JOIN access_origins o ON o.subject=r.id
         JOIN channels c ON o.channel=c.id
         WHERE r.status='completed' AND a.armed ORDER BY r.completed_at",
    )?;
    let mut rows = stmt.query([])?;
    let mut due = vec![];
    while let Some(r) = rows.next()? {
        let run: String = r.get(0)?;
        let provider: String = r.get(1)?;
        let sid: String = r.get(2)?;
        let s = load_session(db, &sid)?;
        let Some(anchor) = s.anchor_message_id.clone() else {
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
        if w.actor().owner != r.get::<_, String>(7)? || !current(db, &w)? {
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
            if db.execute("DELETE FROM access_pending WHERE run=?", [&run])? != 1 {
                continue;
            }
            let turn = Turn::System {
                text: format!(
                    "Authorization for {provider} is now available. Check prior results and current state, then continue only the unfinished user request. Never repeat completed actions."
                ),
            };
            let (_, next) = queue_turn(db, &s, &turn, now)?;
            crate::retrieval::resume(db, &run, &next.id)?;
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
