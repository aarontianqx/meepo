//! Space membership.

use async_trait::async_trait;
use meepo_core::{DomainError, SpaceMember, SpaceRole};
use meepo_server_domain::MemberStore;
use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::error::StoreError;
use crate::rows::load_space;
use crate::store::SqliteStore;

const MEMBER_COLUMNS: &str = "space_id, user_id, role, created_at";

fn member_from_row(row: &Row) -> rusqlite::Result<SpaceMember> {
    let role: String = row.get(2)?;
    Ok(SpaceMember {
        space_id: row.get(0)?,
        user_id: row.get(1)?,
        role: SpaceRole::parse(&role).unwrap_or(SpaceRole::Operator),
        created_at: row.get(3)?,
    })
}

fn find_member(
    conn: &Connection,
    space_id: &str,
    user_id: &str,
) -> Result<Option<SpaceMember>, StoreError> {
    Ok(conn
        .query_row(
            &format!(
                "SELECT {MEMBER_COLUMNS} FROM space_members WHERE space_id = ?1 AND user_id = ?2"
            ),
            params![space_id, user_id],
            member_from_row,
        )
        .optional()?)
}

#[async_trait]
impl MemberStore for SqliteStore {
    async fn role_of(
        &self,
        space_id: &str,
        user_id: &str,
    ) -> Result<Option<SpaceRole>, DomainError> {
        let (space_id, user_id) = (space_id.to_owned(), user_id.to_owned());
        self.read(move |conn| Ok(find_member(conn, &space_id, &user_id)?.map(|m| m.role)))
            .await
    }

    async fn memberships(&self, user_id: &str) -> Result<Vec<SpaceMember>, DomainError> {
        let user_id = user_id.to_owned();
        self.read(move |conn| {
            let mut statement = conn.prepare(&format!(
                "SELECT {MEMBER_COLUMNS} FROM space_members WHERE user_id = ?1 ORDER BY created_at, space_id"
            ))?;
            let rows = statement.query_map([user_id], member_from_row)?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .await
    }

    async fn list_members(&self, space_id: &str) -> Result<Vec<SpaceMember>, DomainError> {
        let space_id = space_id.to_owned();
        self.read(move |conn| {
            load_space(conn, &space_id)?;
            let mut statement = conn.prepare(&format!(
                "SELECT {MEMBER_COLUMNS} FROM space_members WHERE space_id = ?1 \
                 ORDER BY role = 'owner' DESC, created_at, user_id"
            ))?;
            let rows = statement.query_map([space_id], member_from_row)?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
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
            load_space(tx, &space_id)?;
            if let Some(existing) = find_member(tx, &space_id, &user_id)? {
                return Ok(existing);
            }
            tx.execute(
                "INSERT INTO space_members (space_id, user_id, role, created_at) \
                 VALUES (?1, ?2, 'operator', ?3)",
                params![space_id, user_id, now],
            )?;
            Ok(SpaceMember {
                space_id,
                user_id,
                role: SpaceRole::Operator,
                created_at: now,
            })
        })
        .await
    }

    async fn remove_member(&self, space_id: &str, user_id: &str) -> Result<(), DomainError> {
        let (space_id, user_id) = (space_id.to_owned(), user_id.to_owned());
        self.write(move |tx| {
            let member = find_member(tx, &space_id, &user_id)?
                .ok_or_else(|| DomainError::NotFound(format!("member {user_id}")))?;
            if member.role == SpaceRole::Owner {
                return Err(DomainError::Conflict(
                    "transfer ownership before removing the owner".to_owned(),
                )
                .into());
            }
            tx.execute(
                "DELETE FROM space_members WHERE space_id = ?1 AND user_id = ?2",
                params![space_id, user_id],
            )?;
            Ok(())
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
            let current = find_member(tx, &space_id, &from)?;
            if current.map(|m| m.role) != Some(SpaceRole::Owner) {
                return Err(DomainError::Validation(format!("{from} is not the owner")).into());
            }
            if from == to || find_member(tx, &space_id, &to)?.is_none() {
                return Err(DomainError::Validation(
                    "the new owner must be another member of the space".to_owned(),
                )
                .into());
            }
            for (user, role) in [(&to, "owner"), (&from, "operator")] {
                tx.execute(
                    "UPDATE space_members SET role = ?3 WHERE space_id = ?1 AND user_id = ?2",
                    params![space_id, user, role],
                )?;
            }
            Ok(())
        })
        .await
    }
}
