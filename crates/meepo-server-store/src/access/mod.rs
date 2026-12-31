//! Serializable transitions bind authorization receipts to the grants pinned by a Run.
mod mutations;
mod resolve;
use crate::db::{Connection as Db, OptionalExtension, params};
use crate::{PgStore, error::StoreError};
use async_trait::async_trait;
use meepo_core::{DomainError, new_id};
use meepo_protocol::tool::{AccessCheck, AccessRequest};
use meepo_server_domain::access::*;

type Tx<T> = std::result::Result<T, StoreError>;

pub(crate) async fn origin(db: &Db, id: &str, person: &str) -> Tx<()> {
    let (app, channel, sender): (String, String, String) = db
        .one(
            "SELECT c.app_id, c.id, p.sender FROM im_people p
         JOIN channels c ON c.id=p.channel_id WHERE p.id=$1",
            params![person],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .await?;
    db.execute(
        "INSERT INTO access_origins(subject_id,principal,channel_id,sender)
         VALUES($1,$2,$3,$4) ON CONFLICT DO NOTHING",
        params![id, principal(&app, &sender), channel, sender],
    )
    .await?;
    Ok(())
}

fn policy(row: &crate::db::Row) -> crate::db::Result<Policy> {
    Ok(Policy {
        enabled: row.get("enabled")?,
        allow_shared: row.get("allow_shared")?,
        automation_only: row.get("automation_only")?,
        allow_exec: row.get("allow_exec")?,
    })
}

async fn dashboard(db: &Db, a: Actor, now: i64) -> Tx<Dashboard> {
    let args = params![a.space, a.owner];
    let space = db
        .one(
            "SELECT name FROM spaces WHERE id=$1",
            params![&a.space],
            |r| r.get(0),
        )
        .await?;
    let connections = db
        .statement(
            "SELECT id,provider_key,label FROM access_connections WHERE owner=$1 ORDER BY label",
        )
        .map(params![&a.owner], |r| {
            Ok(Connection {
                id: r.get(0)?,
                provider: r.get(1)?,
                label: r.get(2)?,
            })
        })
        .await?
        .collect::<crate::db::Result<_>>()?;
    let bindings = db
        .statement(
            "SELECT p.*, g.connection_id, COALESCE(g.allow_exec,false) AS granted
             FROM access_policy p
             LEFT JOIN access_grants g ON g.space_id=p.space_id AND g.provider_key=p.provider_key AND g.owner=$2
             WHERE p.space_id=$1",
        )
        .map(args, |r| {
            Ok(Binding {
                provider: r.get("provider_key")?,
                policy: policy(r)?,
                connection: r.get("connection_id")?,
                exec: r.get("granted")?,
            })
        })
        .await?
        .collect::<crate::db::Result<_>>()?;
    let audit = db
        .statement(
            "SELECT provider_key, command, operation, outcome, worker_id, recorded_at FROM access_audit
             WHERE space_id=$1 AND (owner=$2 OR $3)
             ORDER BY id DESC LIMIT 60",
        )
        .map(params![a.space, a.owner, a.admin], |r| {
            Ok(Entry {
                provider: r.get(0)?,
                command: r.get(1)?,
                operation: r.get(2)?,
                outcome: r.get(3)?,
                worker: r.get(4)?,
                at: r.get(5)?,
            })
        })
        .await?
        .collect::<crate::db::Result<_>>()?;
    let workers = db
        .statement(
            "SELECT w.hostname, i.inventory FROM workers w
             JOIN enrollments e ON e.worker_id=w.id
             JOIN enrollment_spaces s ON s.enrollment_id=e.id
             LEFT JOIN access_adapters i ON i.worker_id=w.id
             WHERE e.revoked_at IS NULL AND s.space_id=$1",
        )
        .map(params![&a.space], |r| {
            Ok(Machine {
                name: r.get(0)?,
                adapters: r
                    .get::<_, Option<String>>(1)?
                    .and_then(|s| serde_json::from_str(&s).ok())
                    .unwrap_or_default(),
            })
        })
        .await?
        .collect::<crate::db::Result<_>>()?;
    let pending = db
        .statement(
            "SELECT DISTINCT provider_key FROM access_pending a
             JOIN runs r ON r.id=a.run_id
             WHERE space_id=$1 AND principal=$2 AND armed AND expires_at>$3",
        )
        .map(params![a.space, a.owner, now], |r| r.get(0))
        .await?
        .collect::<crate::db::Result<_>>()?;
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
impl Accounts for PgStore {
    async fn client(
        &self,
        space: String,
        kind: meepo_server_domain::ChannelKind,
    ) -> Result<ClientCredentials> {
        let key = self.secrets.clone();
        self.read(move |db| {
            Box::pin(async move {
                let (channel, app, sealed): (String, String, Vec<u8>) = db
                    .one(
                        "SELECT id,app_id,app_secret FROM channels WHERE space_id=$1 AND kind=$2",
                        params![space, kind.as_str()],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .await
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
        })
        .await
    }

    async fn dashboard(&self, a: Actor, now: i64) -> Result<Dashboard> {
        self.read(move |db| Box::pin(async move { dashboard(db, a, now).await }))
            .await
    }
    async fn change(&self, a: Actor, p: String, change: Mutation, now: i64) -> Result<()> {
        let key = self.secrets.clone();
        self.write(move |db| {
            Box::pin(async move { mutations::apply(db, &key, a, p, change, now).await })
        })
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
        self.write(move |db| {
            Box::pin(
                async move { resolve::authorize(db, &key, &w, &r, &spaces, channel, now).await },
            )
        })
        .await
    }
    async fn refresh(&self, p: Permit, _now: i64) -> Result<()> {
        let key = self.secrets.clone();
        self.write(move |db| {
            Box::pin(async move {
                let sealed = key.seal(&p.connection, &serde_json::to_string(&p.account)?)?;
                if db
                    .execute(
                        "UPDATE access_connections
                 SET sealed=$1, revision=revision+1
                 WHERE id=$2 AND revision=$3 AND account=$4",
                        params![sealed, p.connection, p.revision, p.account.id],
                    )
                    .await?
                    != 1
                {
                    return Err(denied().into());
                }
                Ok(())
            })
        })
        .await
    }
    async fn check(&self, w: String, report: AccessCheck) -> Result<Vec<LiveGrant>> {
        self.write(move |db| Box::pin(async move { report_grants(db, w, report).await }))
            .await
    }
    async fn advance(&self, now: i64) -> Result<Vec<Pending>> {
        self.write(move |db| Box::pin(async move { resolve::advance(db, now).await }))
            .await
    }
    async fn notified(&self, run: String) -> Result<bool> {
        self.write(move |db| {
            Box::pin(async move {
                Ok(db
                    .execute(
                        "UPDATE access_pending SET notified = TRUE WHERE run_id=$1 AND NOT notified",
                        params![run],
                    )
                    .await?
                    == 1)
            })
        })
        .await
    }
    async fn current(&self, w: Window) -> Result<bool> {
        self.read(move |db| Box::pin(async move { resolve::current(db, &w).await }))
            .await
    }
}

async fn report_grants(db: &Db, w: String, report: AccessCheck) -> Tx<Vec<LiveGrant>> {
    let inventory = serde_json::to_string(&report.adapters)?;
    if inventory.len() > 16384 || report.grants.len() > 1024 {
        return Err(invalid().into());
    }
    db.execute(
        "INSERT INTO access_adapters VALUES($1,$2::jsonb)
         ON CONFLICT(worker_id) DO UPDATE
         SET inventory=excluded.inventory
         WHERE access_adapters.inventory<>excluded.inventory",
        params![w, inventory],
    )
    .await?;
    let mut live = Vec::new();
    let valid = db.statement(
        "SELECT g.space_id, g.provider_key FROM access_grants g
         JOIN access_policy p USING(space_id,provider_key)
         JOIN enrollment_spaces s ON s.space_id=g.space_id
         JOIN enrollments e ON e.id=s.enrollment_id
         JOIN runs r ON r.id=$1 AND r.space_id=g.space_id
         LEFT JOIN access_origins o ON o.subject_id=r.id
         WHERE g.id=$2 AND p.enabled AND g.connection_id IS NOT NULL
         AND e.worker_id=$3 AND e.revoked_at IS NULL
         AND (g.owner=o.principal OR (g.owner='space:'||g.space_id AND p.allow_shared AND NOT EXISTS(
         SELECT 1 FROM access_grants other WHERE other.space_id=g.space_id
         AND other.provider_key=g.provider_key AND other.owner=o.principal)))",
    );
    let applications = db.statement(
        "SELECT c.id,c.app_id,c.space_id FROM channels c
         JOIN runs r ON r.id=$1 AND r.space_id=c.space_id AND r.worker_id=$2
         JOIN access_policy p ON p.space_id=c.space_id AND p.provider_key=$3 AND p.enabled
         JOIN enrollment_spaces es ON es.space_id=c.space_id
         JOIN enrollments e ON e.id=es.enrollment_id AND e.revoked_at IS NULL AND e.worker_id=r.worker_id",
    );
    for handle in report.grants {
        let Some((grant, run)) = handle.split_once('/') else {
            continue;
        };
        if let Some((provider, _)) = grant.strip_prefix("app:").and_then(|s| s.split_once(':')) {
            for app in applications
                .map(params![run, w, provider], |r| {
                    Ok(Application {
                        channel: r.get(0)?,
                        app: r.get(1)?,
                        space: r.get(2)?,
                    })
                })
                .await?
            {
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
            .one(params![run, grant, w], |row| Ok((row.get(0)?, row.get(1)?)))
            .await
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
