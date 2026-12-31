//! The writer serializes grant replacement, run pinning and authorization receipts.
mod mutations;
mod resolve;
use crate::{SqliteStore, error::StoreError};
use async_trait::async_trait;
use meepo_core::{DomainError, new_id};
use meepo_protocol::tool::{AccessCheck, AccessRequest};
use meepo_server_domain::access::*;
use rusqlite::{Connection as Db, OptionalExtension, params};

type Tx<T> = std::result::Result<T, StoreError>;

pub(crate) fn origin(db: &Db, id: &str, person: &str) -> Tx<()> {
    let (app, channel, sender): (String, String, String) = db.query_row(
        "SELECT c.app_id, c.id, p.sender FROM im_people p
         JOIN channels c ON c.id=p.channel_id WHERE p.id=?",
        [person],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    db.execute(
        "INSERT
         OR IGNORE INTO access_origins(subject,principal,channel,sender)
         VALUES(?,?,?,?)",
        params![id, principal(&app, &sender), channel, sender],
    )?;
    Ok(())
}

fn policy(row: &rusqlite::Row) -> rusqlite::Result<Policy> {
    Ok(Policy {
        enabled: row.get("enabled")?,
        allow_shared: row.get("allow_shared")?,
        allow_exec: row.get("allow_exec")?,
    })
}

fn dashboard(db: &Db, a: Actor, now: i64) -> Tx<Dashboard> {
    let args = params![a.space, a.owner];
    let space = db.query_row("SELECT name FROM spaces WHERE id=?", [&a.space], |r| {
        r.get(0)
    })?;
    let connections = db
        .prepare("SELECT id,provider,label FROM access_connections WHERE owner=? ORDER BY label")?
        .query_map([&a.owner], |r| {
            Ok(Connection {
                id: r.get(0)?,
                provider: r.get(1)?,
                label: r.get(2)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    let bindings = db
        .prepare(
            "SELECT p.*, g.connection, COALESCE(g.allow_exec,0) AS granted
             FROM access_policy p
             LEFT JOIN access_grants g ON g.space=p.space AND g.provider=p.provider AND g.owner=?2
             WHERE p.space=?1",
        )?
        .query_map(args, |r| {
            Ok(Binding {
                provider: r.get("provider")?,
                policy: policy(r)?,
                connection: r.get("connection")?,
                exec: r.get("granted")?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    let audit = db
        .prepare(
            "SELECT provider, command, operation, outcome, worker, at FROM access_audit
             WHERE space=?1 AND (owner=?2 OR ?3)
             ORDER BY id DESC LIMIT 60",
        )?
        .query_map(params![a.space, a.owner, a.admin], |r| {
            Ok(Entry {
                provider: r.get(0)?,
                command: r.get(1)?,
                operation: r.get(2)?,
                outcome: r.get(3)?,
                worker: r.get(4)?,
                at: r.get(5)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    let workers = db
        .prepare(
            "SELECT w.hostname, i.inventory FROM workers w
             JOIN enrollments e ON e.worker_id=w.id
             JOIN enrollment_spaces s ON s.enrollment_id=e.id
             LEFT JOIN access_adapters i ON i.worker=w.id
             WHERE e.revoked_at IS NULL AND s.space_id=?",
        )?
        .query_map([&a.space], |r| {
            Ok(Machine {
                name: r.get(0)?,
                adapters: r
                    .get::<_, Option<String>>(1)?
                    .and_then(|s| serde_json::from_str(&s).ok())
                    .unwrap_or_default(),
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    let pending = db
        .prepare(
            "SELECT DISTINCT provider FROM access_pending a
             JOIN runs r ON r.id=a.run
             WHERE space_id=? AND principal=? AND armed AND expires>?",
        )?
        .query_map(params![a.space, a.owner, now], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(Dashboard {
        space,
        connections,
        bindings,
        audit,
        workers,
        pending,
        providers: vec![],
    })
}

#[async_trait]
impl Accounts for SqliteStore {
    async fn client(
        &self,
        space: String,
        kind: meepo_server_domain::ChannelKind,
    ) -> Result<ClientCredentials> {
        let key = self.secrets.clone();
        self.read(move |db| {
            let (channel, app, sealed): (String, String, Vec<u8>) = db
                .query_row(
                    "SELECT id,app_id,app_secret FROM channels WHERE space_id=? AND kind=?",
                    params![space, kind.as_str()],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?
                .ok_or_else(denied)?;
            Ok(ClientCredentials {
                secret: key.open(&channel, &sealed)?,
                application: Application {
                    channel,
                    app,
                    space,
                },
            })
        })
        .await
    }

    async fn dashboard(&self, a: Actor, now: i64) -> Result<Dashboard> {
        self.read(move |db| dashboard(db, a, now)).await
    }
    async fn change(&self, a: Actor, p: String, change: Mutation, now: i64) -> Result<()> {
        let key = self.secrets.clone();
        self.write(move |db| mutations::apply(db, &key, a, p, change, now))
            .await
    }
    async fn authorize(
        &self,
        w: String,
        r: AccessRequest,
        spaces: Vec<String>,
        channel: Option<meepo_server_domain::ChannelKind>,
        now: i64,
    ) -> Result<Decision> {
        let key = self.secrets.clone();
        self.write(move |db| resolve::authorize(db, &key, &w, &r, &spaces, channel, now))
            .await
    }
    async fn refresh(&self, p: Permit, _now: i64) -> Result<()> {
        let key = self.secrets.clone();
        self.write(move |db| {
            let sealed = key.seal(&p.connection, &serde_json::to_string(&p.account)?)?;
            if db.execute(
                "UPDATE access_connections
                 SET sealed=?, revision=revision+1
                 WHERE id=? AND revision=? AND account=?",
                params![sealed, p.connection, p.revision, p.account.id],
            )? != 1
            {
                return Err(denied().into());
            }
            Ok(())
        })
        .await
    }
    async fn check(&self, w: String, report: AccessCheck) -> Result<Vec<LiveGrant>> {
        self.write(move |db| report_grants(db, w, report)).await
    }
    async fn advance(&self, now: i64) -> Result<Vec<Pending>> {
        self.write(move |db| resolve::advance(db, now)).await
    }
    async fn notified(&self, run: String) -> Result<bool> {
        self.write(move |db| {
            Ok(db.execute(
                "UPDATE access_pending SET notified=1 WHERE run=? AND NOT notified",
                [run],
            )? == 1)
        })
        .await
    }
    async fn current(&self, w: Window) -> Result<bool> {
        self.read(move |db| resolve::current(db, &w)).await
    }
}

fn report_grants(db: &Db, w: String, report: AccessCheck) -> Tx<Vec<LiveGrant>> {
    let inventory = serde_json::to_string(&report.adapters)?;
    if inventory.len() > 16384 || report.grants.len() > 1024 {
        return Err(invalid().into());
    }
    db.execute(
        "INSERT INTO access_adapters VALUES(?,?)
         ON CONFLICT(worker) DO UPDATE
         SET inventory=excluded.inventory
         WHERE inventory<>excluded.inventory",
        params![w, inventory],
    )?;
    let mut live = Vec::new();
    let mut valid = db.prepare(
        "SELECT g.space, g.provider FROM access_grants g
         JOIN access_policy p USING(space,provider)
         JOIN enrollment_spaces s ON s.space_id=g.space
         JOIN enrollments e ON e.id=s.enrollment_id
         JOIN runs r ON r.id=? AND r.space_id=g.space
         LEFT JOIN access_origins o ON o.subject=r.id
         WHERE g.id=? AND p.enabled AND g.connection IS NOT NULL
         AND e.worker_id=? AND e.revoked_at IS NULL
         AND (g.owner=o.principal OR (g.owner='space:'||g.space AND p.allow_shared AND NOT EXISTS(
         SELECT 1 FROM access_grants other WHERE other.space=g.space
         AND other.provider=g.provider AND other.owner=o.principal)))",
    )?;
    let mut applications = db.prepare(
        "SELECT c.id,c.app_id,c.space_id FROM channels c
         JOIN runs r ON r.id=? AND r.space_id=c.space_id AND r.worker_id=?
         JOIN access_policy p ON p.space=c.space_id AND p.provider=? AND p.enabled
         JOIN enrollment_spaces es ON es.space_id=c.space_id
         JOIN enrollments e ON e.id=es.enrollment_id AND e.revoked_at IS NULL AND e.worker_id=r.worker_id",
    )?;
    for handle in report.grants {
        let Some((grant, run)) = handle.split_once('/') else {
            continue;
        };
        if let Some((provider, _)) = grant.strip_prefix("app:").and_then(|s| s.split_once(':')) {
            for app in applications.query_map(params![run, w, provider], |r| {
                Ok(Application {
                    channel: r.get(0)?,
                    app: r.get(1)?,
                    space: r.get(2)?,
                })
            })? {
                let app = app?;
                if app.handle(provider, run) == handle {
                    live.push(LiveGrant {
                        space: app.space,
                        provider: provider.to_owned(),
                        handle: handle.clone(),
                    });
                    break;
                }
            }
            continue;
        }
        if let Some((space, provider)) = valid
            .query_row(params![run, grant, w], |row| Ok((row.get(0)?, row.get(1)?)))
            .optional()?
        {
            live.push(LiveGrant {
                handle,
                space,
                provider,
            });
        }
    }
    Ok(live)
}
