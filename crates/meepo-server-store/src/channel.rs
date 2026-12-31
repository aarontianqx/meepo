//! The channel registry. App secrets are sealed with the channel id.

use crate::db::{Connection, OptionalExtension, Row, params};
use async_trait::async_trait;
use meepo_core::{DomainError, new_id};
use meepo_server_domain::{
    Channel, ChannelCredentials, ChannelInput, ChannelKind, ChannelPatch, ChannelStore,
    normalize_channel, normalize_channel_patch,
};

use crate::error::StoreError;
use crate::rows::load_space;
use crate::store::PgStore;

const CHANNEL_COLUMNS: &str =
    "id, kind, name, app_id, space_id, allowed_open_ids, bound_chat_ids, updated_at";

fn channel_from_row(row: &Row) -> crate::db::Result<Channel> {
    let kind: String = row.get(1)?;
    let (allowed, bound): (String, String) = (row.get(5)?, row.get(6)?);
    Ok(Channel {
        id: row.get(0)?,
        kind: ChannelKind::parse(&kind).unwrap_or(ChannelKind::Feishu),
        name: row.get(2)?,
        app_id: row.get(3)?,
        space_id: row.get(4)?,
        allowed_open_ids: serde_json::from_str(&allowed).unwrap_or_default(),
        bound_chat_ids: serde_json::from_str(&bound).unwrap_or_default(),
        updated_at: row.get(7)?,
    })
}

pub(crate) async fn load_channel(conn: &Connection, id: &str) -> Result<Channel, StoreError> {
    conn.one(
        &format!("SELECT {CHANNEL_COLUMNS} FROM channels WHERE id = $1"),
        params![id],
        channel_from_row,
    )
    .await
    .optional()?
    .ok_or_else(|| DomainError::NotFound(format!("channel {id}")).into())
}

async fn ensure_platform_free(
    db: &Connection,
    space: &str,
    kind: ChannelKind,
    except: &str,
) -> Result<(), StoreError> {
    if db
        .one(
            "SELECT EXISTS(SELECT 1 FROM channels WHERE space_id=$1 AND kind=$2 AND id<>$3)",
            params![space, kind.as_str(), except],
            |r| r.get::<_, bool>(0),
        )
        .await?
    {
        return Err(DomainError::Conflict(format!(
            "This space already has a {} channel",
            kind.as_str()
        ))
        .into());
    }
    Ok(())
}

/// Fails with `Conflict` when another channel already uses `app_id`.
async fn ensure_app_id_free(
    conn: &Connection,
    app_id: &str,
    except: &str,
) -> Result<(), StoreError> {
    let taken = conn
        .one(
            "SELECT 1 FROM channels WHERE app_id = $1 AND id != $2",
            params![app_id, except],
            |_| Ok(()),
        )
        .await
        .optional()?;
    if taken.is_some() {
        return Err(DomainError::Conflict(format!("app {app_id} is already registered")).into());
    }
    Ok(())
}

#[async_trait]
impl ChannelStore for PgStore {
    async fn list_channels(&self) -> Result<Vec<Channel>, DomainError> {
        self.read(|conn| {
            Box::pin(async move {
                let statement = conn.statement(&format!(
                    "SELECT {CHANNEL_COLUMNS} FROM channels ORDER BY updated_at DESC, id"
                ));
                let rows = statement.map(&[], channel_from_row).await?;
                Ok(rows.collect::<crate::db::Result<Vec<_>>>()?)
            })
        })
        .await
    }

    async fn channel_credentials(&self) -> Result<Vec<ChannelCredentials>, DomainError> {
        let secrets = self.secrets.clone();
        self.read(move |conn| {
            Box::pin(async move {
                let statement = conn.statement(&format!(
                    "SELECT {CHANNEL_COLUMNS}, app_secret FROM channels ORDER BY id"
                ));
                let rows = statement
                    .map(&[], |row| {
                        Ok((channel_from_row(row)?, row.get::<_, Vec<u8>>(8)?))
                    })
                    .await?
                    .collect::<crate::db::Result<Vec<_>>>()?;
                rows.into_iter()
                    .map(|(channel, sealed)| {
                        Ok(ChannelCredentials {
                            app_secret: secrets.open(&channel.id, &sealed)?,
                            channel,
                        })
                    })
                    .collect()
            })
        })
        .await
    }

    async fn create_channel(&self, input: ChannelInput, now: i64) -> Result<Channel, DomainError> {
        let input = normalize_channel(input)?;
        let secrets = self.secrets.clone();
        self.write(move |tx| Box::pin(async move {
            load_space(tx, &input.space_id).await.map_err(|_| {
                DomainError::Validation(format!("unknown space {}", input.space_id))
            })?;
            let id = new_id("chn");
            ensure_app_id_free(tx, &input.app_id, &id).await?;
            ensure_platform_free(tx, &input.space_id, input.kind, &id).await?;
            // `normalize_channel` guarantees the secret is present on create.
            let secret = input.app_secret.as_deref().unwrap_or_default();
            tx.execute(
                "INSERT INTO channels (id, kind, name, app_id, app_secret, space_id,
                 allowed_open_ids, bound_chat_ids, updated_at) VALUES ($1, $2, $3, $4, $5, $6, $7::jsonb, $8::jsonb, $9)",
                params![
                    id,
                    input.kind.as_str(),
                    input.name,
                    input.app_id,
                    secrets.seal(&id, secret)?,
                    input.space_id,
                    serde_json::to_string(&input.allowed_open_ids)?,
                    serde_json::to_string(&input.bound_chat_ids)?,
                    now
                ],
            ).await?;
            load_channel(tx, &id).await
        }))
        .await
    }

    async fn update_channel(
        &self,
        channel_id: &str,
        patch: ChannelPatch,
        now: i64,
    ) -> Result<Channel, DomainError> {
        let patch = normalize_channel_patch(patch)?;
        let channel_id = channel_id.to_owned();
        let secrets = self.secrets.clone();
        self.write(move |tx| Box::pin(async move {
            let mut channel = load_channel(tx, &channel_id).await?;
            if let Some(name) = patch.name {
                channel.name = name;
            }
            if let Some(app_id) = patch.app_id {
                ensure_app_id_free(tx, &app_id, &channel_id).await?;
                if app_id != channel.app_id && patch.app_secret.is_none() {
                    return Err(DomainError::Validation(
                        "Changing appId requires the new appSecret".into(),
                    )
                    .into());
                }
                channel.app_id = app_id;
            }
            if let Some(space_id) = patch.space_id {
                load_space(tx, &space_id).await
                    .map_err(|_| DomainError::Validation(format!("unknown space {space_id}")))?;
                ensure_platform_free(tx, &space_id, channel.kind, &channel_id).await?;
                channel.space_id = space_id;
            }
            if let Some(open_ids) = patch.allowed_open_ids {
                channel.allowed_open_ids = open_ids;
            }
            if let Some(chat_ids) = patch.bound_chat_ids {
                channel.bound_chat_ids = chat_ids;
            }
            tx.execute(
                "UPDATE channels SET name = $2, app_id = $3, space_id = $4, allowed_open_ids = $5::jsonb, \
                 bound_chat_ids = $6::jsonb, updated_at = $7 WHERE id = $1",
                params![
                    channel_id,
                    channel.name,
                    channel.app_id,
                    channel.space_id,
                    serde_json::to_string(&channel.allowed_open_ids)?,
                    serde_json::to_string(&channel.bound_chat_ids)?,
                    now
                ],
            ).await?;
            if let Some(secret) = patch.app_secret {
                tx.execute(
                    "UPDATE channels SET app_secret = $2 WHERE id = $1",
                    params![channel_id, secrets.seal(&channel_id, &secret)?],
                ).await?;
            }
            channel.updated_at = now;
            Ok(channel)
        }))
        .await
    }

    async fn delete_channel(&self, channel_id: &str) -> Result<(), DomainError> {
        let channel_id = channel_id.to_owned();
        self.write(move |tx| {
            Box::pin(async move {
                load_channel(tx, &channel_id).await?;
                tx.execute(
                    "UPDATE sessions SET channel_id = NULL WHERE channel_id = $1",
                    params![&channel_id],
                )
                .await?;
                tx.execute(
                    "DELETE FROM inbound_inbox WHERE channel_id=$1",
                    params![&channel_id],
                )
                .await?;
                tx.execute(
                    "DELETE FROM window_fences WHERE channel_id=$1",
                    params![&channel_id],
                )
                .await?;
                tx.execute("DELETE FROM channels WHERE id = $1", params![&channel_id])
                    .await?;
                Ok(())
            })
        })
        .await
    }

    async fn bind_chats(
        &self,
        space_id: &str,
        channel_id: &str,
        chat_ids: Vec<String>,
        now: i64,
    ) -> Result<(), DomainError> {
        let (space_id, channel_id) = (space_id.to_owned(), channel_id.to_owned());
        self.write(move |tx| {
            Box::pin(async move {
                let channel = load_channel(tx, &channel_id).await?;
                if channel.space_id != space_id {
                    return Err(DomainError::NotFound(format!("channel {channel_id}")).into());
                }
                tx.execute(
                    "UPDATE channels SET bound_chat_ids = $2::jsonb, updated_at = $3 WHERE id = $1",
                    params![channel_id, serde_json::to_string(&chat_ids)?, now],
                )
                .await?;
                Ok(())
            })
        })
        .await
    }
}
