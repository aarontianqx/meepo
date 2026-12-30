//! Credential replacement and permission changes invalidate the old grant ID.
//! A refresh of the same account advances only the credential revision.
use super::*;
use crate::SecretKey;

pub(super) fn apply(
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
                "INSERT INTO access_policy VALUES(?,?,?,?,?,?)
                 ON CONFLICT(space, provider) DO UPDATE
                 SET enabled=excluded.enabled, shared_read=excluded.shared_read,
                 shared_write=excluded.shared_write, allow_exec=excluded.allow_exec",
                params![
                    a.space,
                    p,
                    v.enabled,
                    v.shared_read,
                    v.shared_write,
                    v.allow_exec
                ],
            )?;
            db.execute(
                "DELETE FROM access_pending
                 WHERE provider=? AND (NOT ? OR (requires_exec AND NOT ?)) AND run IN (SELECT id
                 FROM runs WHERE space_id=?)",
                params![p, v.enabled, v.allow_exec, a.space],
            )?;
            if !v.enabled || !v.allow_exec {
                db.execute(
                    "UPDATE access_grants
                     SET id=lower(hex(randomblob(16))), allow_exec=0
                     WHERE space=? AND provider=? AND (allow_exec OR ?)",
                    params![a.space, p, !v.enabled],
                )?;
            }
            db.execute(
                "UPDATE access_grants
                 SET id=lower(hex(randomblob(16)))
                 WHERE space=? AND owner=? AND provider=?",
                binding,
            )?;
        }
        Mutation::Save(account) => {
            let enabled: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM access_policy WHERE space=? AND provider=? AND enabled)",
                params![a.space, p],
                |r| r.get(0),
            )?;
            if !enabled {
                return Err(denied().into());
            }
            let id = db
                .query_row(
                    "SELECT id FROM access_connections
                     WHERE owner=? AND provider=? AND account=?",
                    params![a.owner, p, account.id],
                    |r| r.get::<_, String>(0),
                )
                .optional()?
                .unwrap_or_else(|| new_id("conn"));
            db.execute(
                "UPDATE access_grants SET id=lower(hex(randomblob(16))) WHERE connection=?",
                [&id],
            )?;
            let sealed = key.seal(&id, &serde_json::to_string(&account)?)?;
            db.execute(
                "INSERT INTO access_connections VALUES(?,?,?,?,?,?,1)
                 ON CONFLICT(id) DO UPDATE
                 SET label=excluded.label, sealed=excluded.sealed, revision=revision+1",
                params![id, a.owner, p, account.id, account.label, sealed],
            )?;
        }
        Mutation::Grant(id, exec) => {
            if a.admin && exec {
                return Err(denied().into());
            }
            let valid: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM access_connections c JOIN access_policy p ON
                 p.provider=c.provider WHERE p.space=? AND c.owner=? AND c.provider=? AND c.id=? AND
                 p.enabled AND (NOT ? OR p.allow_exec))",
                params![a.space, a.owner, p, id, exec],
                |r| r.get(0),
            )?;
            if !valid {
                return Err(denied().into());
            }
            db.execute(
                "INSERT INTO access_grants VALUES(?,?,?,?,?,?)
                 ON CONFLICT(space, owner, provider) DO UPDATE
                 SET id=excluded.id, connection=excluded.connection, allow_exec=excluded.allow_exec",
                params![new_id("grant"), a.space, a.owner, p, id, exec],
            )?;
        }
        Mutation::Revoke => {
            // A tombstone prevents a revoked personal identity silently becoming shared.
            db.execute(
                "UPDATE access_grants
                 SET connection=NULL, id=lower(hex(randomblob(16))), allow_exec=0
                 WHERE space=? AND owner=? AND provider=?",
                binding,
            )?;
        }
        Mutation::Cancel => {
            db.execute(
                "DELETE FROM access_pending
                 WHERE principal=? AND run IN (SELECT id FROM runs WHERE space_id=?)",
                params![a.owner, a.space],
            )?;
        }
        Mutation::Delete(id) => {
            db.execute(
                "UPDATE access_grants
                 SET connection=NULL, id=lower(hex(randomblob(16))), allow_exec=0
                 WHERE connection=? AND owner=?",
                params![id, a.owner],
            )?;
            if db.execute(
                "DELETE FROM access_connections WHERE id=? AND owner=?",
                params![id, a.owner],
            )? != 1
            {
                return Err(denied().into());
            }
        }
        _ => return Err(denied().into()),
    }
    db.execute("DELETE FROM access_pending WHERE expires<=?", [now])?;
    Ok(())
}
