//! Self-service binds one independently confirmed IM alias. Ambiguous joins require offline review.
use super::*;

pub(super) async fn apply(db: &Db, actor: Actor, login: VerifiedIdentity, unlink: bool) -> Tx<()> {
    require_actor(db, &actor).await?;
    let AccountProof::ExternalGeneration(generation) = actor.proof else {
        return Err(denied().into());
    };
    let to = login.principal;
    let from = actor.owner;
    let valid: bool = db
        .one(
            "SELECT EXISTS(SELECT FROM external_identities WHERE issuer LIKE 'console/%'
        AND principal=$1 AND generation=$2 AND NOT disabled)",
            params![to, login.generation],
            |r| r.get(0),
        )
        .await?;
    if !valid || unlink != (to == from) {
        return Err(denied().into());
    }
    let conflict = || {
        DomainError::Conflict("Identity has protected roles, tasks or overlapping permissions. Request administrator review.".into())
    };
    let blocked:bool=db.one("SELECT EXISTS(SELECT FROM space_suspensions WHERE principal IN ($1,$2))
        OR EXISTS(SELECT FROM external_identities WHERE principal IN ($1,$2) AND disabled)
        OR EXISTS(SELECT FROM access_origins o WHERE o.identity_generation=$3 AND
           (EXISTS(SELECT FROM runs WHERE id=o.subject_id AND (status IN ('queued','running','dispatched') OR delivery='pending'))
            OR EXISTS(SELECT FROM schedules WHERE id=o.subject_id AND status IN ('active','paused'))
            OR EXISTS(SELECT FROM tickets WHERE id=o.subject_id AND status NOT IN ('completed','failed','cancelled'))))",params![to,from,generation],|r|r.get(0)).await?;
    if blocked {
        return Err(conflict().into());
    }
    if unlink {
        db.execute(
            "UPDATE external_identities SET disabled=true WHERE generation=$1",
            params![generation],
        )
        .await?;
        return Ok(());
    }
    let conflict_found:bool=db.one("SELECT
        EXISTS(SELECT FROM external_identities WHERE principal=$1 AND generation<>$3)
        OR EXISTS(SELECT FROM space_members m WHERE m.user_id=$1 AND
          (role<>'member' OR EXISTS(SELECT FROM space_members n WHERE n.space_id=m.space_id AND n.user_id=$2)))
        OR EXISTS(SELECT FROM access_grants g JOIN access_grants other USING(space_id,provider_key)
          WHERE g.owner=$1 AND other.owner=$2)
        OR EXISTS(SELECT FROM windows WHERE private_owner=$1)
        OR EXISTS(SELECT FROM external_identities a JOIN external_identities b USING(issuer)
          WHERE a.principal=$1 AND b.principal=$2)",params![from,to,generation],|r|r.get(0)).await?;
    if conflict_found {
        return Err(conflict().into());
    }
    db.execute("UPDATE external_identities SET principal=$2,proof='dual',verified_at=now() WHERE generation=$1",params![generation,to]).await?;
    db.execute(
        "UPDATE space_members SET user_id=$2,generation=gen_random_uuid()::text WHERE user_id=$1",
        params![from, to],
    )
    .await?;
    db.execute(
        "UPDATE im_people SET member=$2,link=gen_random_uuid()::text WHERE member=$1",
        params![from, to],
    )
    .await?;
    db.execute(
        "UPDATE access_connections SET owner=$2 WHERE owner=$1",
        params![from, to],
    )
    .await?;
    db.execute(
        "UPDATE access_grants SET owner=$2,id=gen_random_uuid()::text WHERE owner=$1",
        params![from, to],
    )
    .await?;
    Ok(())
}
