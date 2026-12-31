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
    async fn retrieval_settings(&self, space: &str) -> Result<RetrievalSettings, DomainError> {
        let space = space.to_owned();
        self.read(move |db| {
            Box::pin(async move {
                let stmt = db.statement(
                    "SELECT p.id,c.name,p.display_name,p.sender,p.member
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
                            member: r.get(4)?,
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
                Ok(RetrievalSettings {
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
                        let id = meepo_core::new_id("member");
                        tx.execute(
                            "INSERT INTO space_members(space_id,user_id,role,created_at)
                             VALUES($1,$2,'member',$3)",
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

    async fn remove_member(&self, space_id: &str, user_id: &str) -> Result<(), DomainError> {
        let (space_id, user_id) = (space_id.to_owned(), user_id.to_owned());
        self.write(move |tx| {
            Box::pin(async move {
                let member = find_member(tx, &space_id, &user_id)
                    .await?
                    .ok_or_else(|| DomainError::NotFound(format!("member {user_id}")))?;
                if member.role == SpaceRole::Owner {
                    return Err(DomainError::Conflict(
                        "transfer ownership before removing the owner".to_owned(),
                    )
                    .into());
                }
                tx.execute(
                    "DELETE FROM space_members WHERE space_id = $1 AND user_id = $2",
                    params![space_id, user_id],
                )
                .await?;
                Ok(())
            })
        })
        .await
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
                        "UPDATE space_members SET role = $3 WHERE space_id = $1 AND user_id = $2",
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
