//! Credential replacement and permission changes invalidate the old grant ID.
//! A refresh of the same account advances only the credential revision.
use super::*;
use crate::SecretKey;

pub(super) async fn apply(
    db: &Db,
    key: &SecretKey,
    a: Actor,
    p: String,
    change: Mutation,
    now: i64,
) -> Tx<()> {
    let binding = params![a.space, a.owner, p];
    match change {
        Mutation::Configure(v) if a.admin => {
            db.execute(
            "UPDATE access_grants SET id=gen_random_uuid()::text WHERE owner=$1 AND provider_key=$2 AND
            space_id=$3 AND EXISTS (SELECT FROM access_policy WHERE provider_key=$2 AND space_id=$3 AND
            (allow_shared<>$4 OR automation_only<>$5))",params![a.owner,p,a.space,v.allow_shared,v.automation_only]).await?;
            db.execute(
                "INSERT INTO access_policy(space_id,provider_key,enabled,allow_shared,allow_exec,automation_only) VALUES($1,$2,$3,$4,$5,$6)
                 ON CONFLICT(space_id, provider_key) DO UPDATE
                 SET enabled=excluded.enabled, allow_shared=excluded.allow_shared,automation_only=excluded.automation_only, allow_exec=excluded.allow_exec",
                params![
                    a.space,
                    p,
                    v.enabled,
                    v.allow_shared,
                    v.allow_exec,v.automation_only
                ],
            ).await?;
            db.execute(
                "DELETE FROM access_pending
                 WHERE provider_key=$1 AND (NOT $2 OR (requires_exec AND NOT $3)) AND run_id IN (SELECT id
                 FROM runs WHERE space_id=$4)",
                params![p, v.enabled, v.allow_exec, a.space],
            )
            .await?;
            if !v.enabled || !v.allow_exec {
                db.execute(
                    "UPDATE access_grants
                     SET id=gen_random_uuid()::text, allow_exec = FALSE
                     WHERE space_id=$1 AND provider_key=$2 AND (allow_exec OR $3)",
                    params![a.space, p, !v.enabled],
                )
                .await?;
            }
            db.execute(
                "UPDATE access_grants
                 SET id=gen_random_uuid()::text
                 WHERE space_id=$1 AND owner=$2 AND provider_key=$3",
                binding,
            )
            .await?;
        }
        Mutation::Save(account) => {
            let enabled: bool = db.one(
                "SELECT EXISTS(SELECT 1 FROM access_policy WHERE space_id=$1 AND provider_key=$2 AND enabled)",
                params![a.space, p],
                |r| r.get(0),
            ).await?;
            if !enabled {
                return Err(denied().into());
            }
            let id = db
                .one(
                    "SELECT id FROM access_connections
                     WHERE owner=$1 AND provider_key=$2 AND account=$3",
                    params![a.owner, p, account.id],
                    |r| r.get::<_, String>(0),
                )
                .await
                .optional()?
                .unwrap_or_else(|| new_id("conn"));
            db.execute(
                "UPDATE access_grants SET id=gen_random_uuid()::text WHERE connection_id=$1",
                params![&id],
            )
            .await?;
            let sealed = key.seal(&id, &serde_json::to_string(&account)?)?;
            db.execute(
                "INSERT INTO access_connections VALUES($1,$2,$3,$4,$5,$6,1)
                 ON CONFLICT(id) DO UPDATE
                 SET label=excluded.label, sealed=excluded.sealed, revision=access_connections.revision+1",
                params![id, a.owner, p, account.id, account.label, sealed],
            ).await?;
        }
        Mutation::Grant(id, exec) => {
            let valid: bool = db.one(
                "SELECT EXISTS(SELECT 1 FROM access_connections c JOIN access_policy p ON
                 p.provider_key=c.provider_key WHERE p.space_id=$1 AND c.owner=$2 AND c.provider_key=$3 AND c.id=$4 AND
                 p.enabled AND (NOT $5 OR p.allow_exec) AND (NOT $6 OR p.allow_shared))",
                params![a.space, a.owner, p, id, exec, a.admin],
                |r| r.get(0),
            ).await?;
            if !valid {
                return Err(denied().into());
            }
            db.execute(
                "INSERT INTO access_grants VALUES($1,$2,$3,$4,$5,$6)
                 ON CONFLICT(space_id, owner, provider_key) DO UPDATE
                 SET id=excluded.id, connection_id=excluded.connection_id, allow_exec=excluded.allow_exec",
                params![new_id("grant"), a.space, a.owner, p, id, exec],
            ).await?;
        }
        Mutation::Revoke => {
            // A tombstone prevents a revoked personal identity silently becoming shared.
            db.execute(
                "UPDATE access_grants
                 SET connection_id=NULL, id=gen_random_uuid()::text, allow_exec = FALSE
                 WHERE space_id=$1 AND owner=$2 AND provider_key=$3",
                binding,
            )
            .await?;
        }
        Mutation::Cancel => {
            db.execute(
                "DELETE FROM access_pending
                 WHERE principal=$1 AND run_id IN (SELECT id FROM runs WHERE space_id=$2)",
                params![a.owner, a.space],
            )
            .await?;
        }
        Mutation::Delete(id) => {
            db.execute(
                "UPDATE access_grants
                 SET connection_id=NULL, id=gen_random_uuid()::text, allow_exec = FALSE
                 WHERE connection_id=$1 AND owner=$2",
                params![id, a.owner],
            )
            .await?;
            if db
                .execute(
                    "DELETE FROM access_connections WHERE id=$1 AND owner=$2",
                    params![id, a.owner],
                )
                .await?
                != 1
            {
                return Err(denied().into());
            }
        }
        _ => return Err(denied().into()),
    }
    db.execute(
        "DELETE FROM access_pending WHERE expires_at<=$1",
        params![now],
    )
    .await?;
    Ok(())
}
