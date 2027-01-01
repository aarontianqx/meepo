//! Space membership.

use crate::db::{Connection, OptionalExtension, Row, params};
use async_trait::async_trait;
use meepo_core::{DomainError, SpaceMember, SpaceRole};
use meepo_server_domain::{ImPerson, MemberStore, RetrievalChange, RetrievalSettings};

use crate::error::StoreError;
use crate::rows::load_space;
use crate::store::PgStore;

const MEMBER_COLUMNS: &str = "space_id, user_id, role, created_at";

fn member_from_row(row: &Row) -> crate::db::Result<SpaceMember> {
    let role: String = row.get(2)?;
    Ok(SpaceMember {
        space_id: row.get(0)?,
        user_id: row.get(1)?,
        role: SpaceRole::parse(&role).unwrap_or(SpaceRole::Member),
        created_at: row.get(3)?,
    })
}

async fn find_member(
    conn: &Connection,
    space_id: &str,
    user_id: &str,
) -> Result<Option<SpaceMember>, StoreError> {
    Ok(conn
        .one(
            &format!(
                "SELECT {MEMBER_COLUMNS} FROM space_members WHERE space_id = $1 AND user_id = $2"
            ),
            params![space_id, user_id],
            member_from_row,
        )
        .await
        .optional()?)
}

#[async_trait]
impl MemberStore for PgStore {
    async fn membership_generation(
        &self,
        space: &str,
        user: &str,
    ) -> Result<Option<String>, DomainError> {
        let (space, user) = (space.to_owned(), user.to_owned());
        self.read(move |db| {
            Box::pin(async move {
                Ok(db
                    .one(
                        "SELECT generation FROM space_members WHERE space_id=$1 AND user_id=$2",
                        params![space, user],
                        |r| r.get(0),
                    )
                    .await
                    .optional()?)
            })
        })
        .await
    }

    async fn verified_principal(
        &self,
        principal: &str,
        console: bool,
    ) -> Result<bool, DomainError> {
        let principal = principal.to_owned();
        self.read(move |db| {
            Box::pin(async move {
                Ok(db.one(
                    "SELECT EXISTS(SELECT FROM external_identities WHERE principal=$1 AND NOT disabled
                        AND (NOT $2 OR issuer LIKE 'console/%'))",
                    params![principal, console],
                    |row| row.get(0),
                ).await?)
            })
        }).await
    }

    async fn retrieval_settings(&self, space: &str) -> Result<RetrievalSettings, DomainError> {
        let space = space.to_owned();
        self.read(move |db| {
            Box::pin(async move {
                let stmt = db.statement(
                    "SELECT p.id,c.name,p.display_name,p.sender,p.member,
                    (SELECT i.principal FROM external_identities i WHERE i.issuer='im/'||c.kind||'/'||c.app_id AND i.subject=p.sender AND NOT i.disabled)
               FROM im_people p JOIN channels c ON c.id=p.channel_id
               WHERE c.space_id=$1 ORDER BY c.name,p.display_name,p.id",
                );
                let people = stmt
                    .map(params![&space], |r| {
                        Ok(ImPerson {
                            id: r.get(0)?,
                            channel: r.get(1)?,
                            name: r.get(2)?,
                            sender: r.get(3)?,
                            member: r.get(4)?,principal:r.get(5)?,
                        })
                    })
                    .await?
                    .collect::<crate::db::Result<_>>()?;
                let webhook_enabled = db
                    .one(
                        "SELECT search_grant IS NOT NULL FROM webhook_tokens WHERE space_id=$1",
                        params![space],
                        |r| r.get(0),
                    )
                    .await
                    .optional()?;
                let suspended=db.statement("SELECT principal FROM space_suspensions WHERE space_id=$1 ORDER BY principal").map(params![space],|r|r.get(0)).await?.collect::<crate::db::Result<_>>()?;
                Ok(RetrievalSettings {suspended,
                    people,
                    webhook_enabled,
                })
            })
        })
        .await
    }

    async fn change_retrieval(
        &self,
        space: &str,
        actor: &str,
        change: RetrievalChange,
        now: i64,
    ) -> Result<(), DomainError> {
        let (space, actor) = (space.to_owned(), actor.to_owned());
        self.write(move |tx| {
            Box::pin(async move {
                if find_member(tx, &space, &actor)
                    .await?
                    .is_none_or(|m| m.role != SpaceRole::Owner)
                {
                    return Err(DomainError::Unauthorized("space owner required".into()).into());
                }
                let affected = match change {
                RetrievalChange::Link { person, member } => {
                    let user = if let Some(user) = member {
                        find_member(tx, &space, &user).await?
                            .ok_or_else(|| DomainError::NotFound("member".into()))?;
                        user
                    } else {
                        let id:String=tx.one("SELECT i.principal FROM im_people p JOIN channels c ON c.id=p.channel_id
                        JOIN external_identities i ON i.issuer='im/'||c.kind||'/'||c.app_id AND i.subject=p.sender AND NOT i.disabled
                        WHERE c.space_id=$1 AND p.id=$2 AND NOT EXISTS(SELECT FROM space_suspensions WHERE space_id=$1 AND principal=i.principal)",params![space,person],|r|r.get(0)).await.optional()?.ok_or_else(||DomainError::Conflict("Verified chat identity required".into()))?;
                        tx.execute(
                            "INSERT INTO space_members(space_id,user_id,role,created_at)
                             VALUES($1,$2,'member',$3) ON CONFLICT DO NOTHING",
                            params![space, id, now],
                        ).await?;
                        id
                    };
                    tx.execute(
                        "UPDATE im_people SET member=$1,link=$2 WHERE id=$3 AND member IS NULL
                          AND channel_id IN (SELECT id FROM channels WHERE space_id=$4)",
                        params![user, meepo_core::new_id("link"), person, space],
                    ).await?
                }
                RetrievalChange::Unlink { person } => tx.execute(
                    "UPDATE im_people SET member=NULL,link=NULL WHERE id=$1 AND member IS NOT NULL
                      AND channel_id IN (SELECT id FROM channels WHERE space_id=$2)",
                    params![person, space],
                ).await?,
                RetrievalChange::Webhook { enabled } => tx.execute(
                    "UPDATE webhook_tokens SET search_grant=CASE WHEN $1 THEN
                      coalesce(search_grant,$2) ELSE NULL END WHERE space_id=$3",
                    params![enabled, meepo_core::new_id("service"), space],
                ).await?,
            };
                if affected != 1 {
                    return Err(DomainError::Conflict(
                        "Identity or webhook changed. Refresh and retry.".into(),
                    )
                    .into());
                }
                Ok(())
            })
        })
        .await
    }

    async fn role_of(
        &self,
        space_id: &str,
        user_id: &str,
    ) -> Result<Option<SpaceRole>, DomainError> {
        let (space_id, user_id) = (space_id.to_owned(), user_id.to_owned());
        self.read(move |conn| {
            Box::pin(async move {
                Ok(find_member(conn, &space_id, &user_id)
                    .await?
                    .map(|m| m.role))
            })
        })
        .await
    }

    async fn managed_memberships(&self, user_id: &str) -> Result<Vec<SpaceMember>, DomainError> {
        let user_id = user_id.to_owned();
        self.read(move |conn| Box::pin(async move {
            let statement = conn.statement(&format!(
                "SELECT {MEMBER_COLUMNS} FROM space_members WHERE user_id = $1 AND role IN ('owner','operator') ORDER BY created_at, space_id"
            ));
            let rows = statement.map(params![user_id], member_from_row).await?;
            Ok(rows.collect::<crate::db::Result<Vec<_>>>()?)
        }))
        .await
    }

    async fn list_members(&self, space_id: &str) -> Result<Vec<SpaceMember>, DomainError> {
        let space_id = space_id.to_owned();
        self.read(move |conn| {
            Box::pin(async move {
                load_space(conn, &space_id).await?;
                let statement = conn.statement(&format!(
                    "SELECT {MEMBER_COLUMNS} FROM space_members WHERE space_id = $1 \
                 ORDER BY role = 'owner' DESC, created_at, user_id"
                ));
                let rows = statement.map(params![space_id], member_from_row).await?;
                Ok(rows.collect::<crate::db::Result<Vec<_>>>()?)
            })
        })
        .await
    }

    async fn add_member(
        &self,
        space_id: &str,
        user_id: &str,
        now: i64,
    ) -> Result<SpaceMember, DomainError> {
        let (space_id, user_id) = (space_id.to_owned(), user_id.to_owned());
        self.write(move |tx| {
            Box::pin(async move {
                load_space(tx, &space_id).await?;
                if tx.one("SELECT EXISTS(SELECT FROM space_suspensions WHERE space_id=$1 AND principal=$2)",params![space_id,user_id],|r|r.get::<_,bool>(0)).await?{return Err(DomainError::Conflict("Restore access first".into()).into())}
                if let Some(existing) = find_member(tx, &space_id, &user_id).await? {
                    return Ok(existing);
                }
                tx.execute(
                    "INSERT INTO space_members (space_id, user_id, role, created_at)
                 VALUES ($1, $2, 'operator', $3)",
                    params![space_id, user_id, now],
                )
                .await?;
                Ok(SpaceMember {
                    space_id,
                    user_id,
                    role: SpaceRole::Operator,
                    created_at: now,
                })
            })
        })
        .await
    }

    async fn change_membership(
        &self,
        space: &str,
        owner: &str,
        user: &str,
        action: meepo_server_domain::MembershipAction,
        now: i64,
    ) -> Result<meepo_server_domain::Fallout, DomainError> {
        let (space, owner, user) = (space.to_owned(), owner.to_owned(), user.to_owned());
        self.write(move|tx| Box::pin(async move{
            use meepo_server_domain::MembershipAction::*;
            let mut fallout=meepo_server_domain::Fallout::default();
            if find_member(tx,&space,&owner).await?.is_none_or(|m|m.role!=SpaceRole::Owner){
                return Err(DomainError::Unauthorized("space owner required".into()).into())
            }
            if owner==user||user.trim().is_empty()||user.starts_with("space:"){return Err(DomainError::Conflict("Transfer ownership first".into()).into())}
            if matches!(action,Restore){
                tx.execute("DELETE FROM space_suspensions WHERE space_id=$1 AND principal=$2",params![space,user]).await?;
                return Ok(fallout)
            }
            if matches!(action,Member|Operator){
                let role=if matches!(action,Member){"member"}else{"operator"};
                if tx.execute("INSERT INTO space_members(space_id,user_id,role,created_at)
                    SELECT $1,$2,$3,$4 WHERE NOT EXISTS(SELECT FROM space_suspensions WHERE space_id=$1 AND principal=$2)
                    ON CONFLICT(space_id,user_id) DO UPDATE SET role=$3,
                    generation=CASE WHEN space_members.role=$3 THEN space_members.generation ELSE gen_random_uuid()::text END
                    WHERE space_members.role<>'owner'",params![space,user,role,now]).await?!=1{
                    return Err(DomainError::Conflict("Cannot assign this role".into()).into())
                }
                return Ok(fallout)
            }
            let suspend=matches!(action,Suspend);
            let removed=tx.execute("DELETE FROM space_members WHERE space_id=$1 AND user_id=$2 AND role<>'owner'",params![space,user]).await?;
            if !suspend&&removed==0{return Err(DomainError::NotFound("member".into()).into())}
            if suspend{
                tx.execute("INSERT INTO space_suspensions VALUES($1,$2) ON CONFLICT DO NOTHING",params![space,user]).await?;
                tx.execute("UPDATE access_grants SET id=gen_random_uuid()::text,connection_id=NULL,allow_exec=false WHERE space_id=$1 AND owner=$2",params![space,user]).await?;
                tx.execute("DELETE FROM access_pending WHERE principal=$2 AND run_id IN(SELECT id FROM runs WHERE space_id=$1)",params![space,user]).await?;
            }
            revoke(tx,&space,&user,suspend,now,&mut fallout).await?;
            Ok(fallout)
        })).await
    }

    async fn transfer_owner(
        &self,
        space_id: &str,
        from: &str,
        to: &str,
    ) -> Result<(), DomainError> {
        let (space_id, from, to) = (space_id.to_owned(), from.to_owned(), to.to_owned());
        self.write(move |tx| {
            Box::pin(async move {
                let current = find_member(tx, &space_id, &from).await?;
                if current.map(|m| m.role) != Some(SpaceRole::Owner) {
                    return Err(DomainError::Validation(format!("{from} is not the owner")).into());
                }
                if from == to
                    || find_member(tx, &space_id, &to)
                        .await?
                        .is_none_or(|m| m.role == SpaceRole::Member)
                {
                    return Err(DomainError::Validation(
                        "the new owner must be an operator in the space".to_owned(),
                    )
                    .into());
                }
                for (user, role) in [(&to, "owner"), (&from, "operator")] {
                    tx.execute(
                        "UPDATE space_members SET role = $3, generation = gen_random_uuid()::text WHERE space_id = $1 AND user_id = $2",
                        params![space_id, user, role],
                    )
                    .await?;
                }
                Ok(())
            })
        })
        .await
    }
}

async fn revoke(
    tx: &Connection,
    space: &str,
    user: &str,
    suspend: bool,
    now: i64,
    fallout: &mut meepo_server_domain::Fallout,
) -> Result<(), StoreError> {
    // Ordinary IM work may continue after leaving the workbench. Suspension
    // also fences IM delegations, without changing grants in another space.
    let affected="SELECT subject_id FROM access_origins WHERE principal=$2 AND ($3 OR channel_id IS NULL)
        UNION SELECT subject_id FROM search_authority WHERE space_id=$1 AND member=$2 AND mode='console'";
    tx.execute(&format!("UPDATE schedules SET status='paused',revision=revision+1 WHERE space_id=$1 AND status='active' AND NOT team
        AND (id IN ({affected}) OR window_id IN (SELECT id FROM windows WHERE space_id=$1 AND private_owner=$2))"),params![space,user,suspend]).await?;
    if suspend {
        tx.execute("UPDATE search_authority SET used=1 WHERE space_id=$1 AND subject_id IN (SELECT subject_id FROM access_origins WHERE principal=$2)",params![space,user]).await?;
    }
    let tickets=tx.statement(&format!("SELECT id FROM tickets WHERE space_id=$1 AND id IN ({affected}) AND status NOT IN ('completed','cancelled','failed')"));
    for row in tickets.rows(params![space, user, suspend]).await? {
        fallout.interrupted.extend(
            crate::tickets::cancel_tx(tx, &row.get::<_, String>(0)?, now)
                .await?
                .1
                .interrupted,
        );
    }
    let pending=tx.statement(&format!("SELECT id FROM runs WHERE space_id=$1 AND session_id IS NOT NULL AND id IN ({affected}) AND status IN ('dispatched','running','queued')"));
    for row in pending.rows(params![space, user, suspend]).await? {
        let run = crate::rows::load_run(tx, &row.get::<_, String>(0)?).await?;
        if let Some(stopped) =
            crate::session::end_run(tx, &run, "access_revoked", "Access revoked", now).await?
        {
            fallout.interrupted.push(stopped)
        }
    }
    tx.execute(&format!("UPDATE runs SET delivery=NULL WHERE space_id=$1 AND id IN ({affected}) AND delivery='pending'"),params![space,user,suspend]).await?;
    Ok(())
}
