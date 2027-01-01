//! The model registry port, and the resolution of a space's model into a dispatchable config.

use async_trait::async_trait;
use meepo_core::{DomainError, Space};
use meepo_protocol::dispatch::{ModelConfig, ModelKind};
use meepo_protocol::reasoning::ReasoningEffort;
use meepo_server_domain::{
    Capabilities, ModelChoice, ModelInput, ModelOption, ProviderInput, ProviderKeyInput,
    ProviderView, RegistryStore, merge_capabilities, validate_model_ids, validate_provider,
};

use crate::db::{Connection, OptionalExtension, Row, params};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::error::StoreError;
use crate::rows::load_space;
use crate::secret::SecretKey;
use crate::store::PgStore;

const DEFAULT_MODEL: &str = "default_model_id";

const OPTION_COLUMNS: &str = "e.id, e.provider_id, p.name, e.model, e.image_input, \
     e.context_window, e.max_tokens, e.reasoning_efforts, e.default_effort, \
     e.id = COALESCE((SELECT value FROM settings WHERE key = 'default_model_id'), '')";

#[async_trait]
impl RegistryStore for PgStore {
    async fn list_providers(&self) -> Result<Vec<ProviderView>, DomainError> {
        self.read(|conn| {
            Box::pin(async move {
                let statement = conn.statement(&format!("{PROVIDER_SELECT} ORDER BY p.name"));
                let rows = statement.map(&[], provider_from_row).await?;
                Ok(rows.collect::<crate::db::Result<Vec<_>>>()?)
            })
        })
        .await
    }

    async fn space_providers(&self, space: &str) -> Result<Vec<ProviderView>, DomainError> {
        let space = space.to_owned();
        self.read(move |conn| {
            Box::pin(async move {
                let stmt = conn.statement(&format!(
                    "SELECT p.*, EXISTS(SELECT 1 FROM space_provider_keys k
                        WHERE k.space_id=$1 AND k.provider_id=p.id)
                     FROM ({PROVIDER_SELECT}) p ORDER BY p.name"
                ));
                let rows = stmt
                    .map(params![space], |r| {
                        let mut provider = provider_from_row(r)?;
                        provider.has_api_key = Some(r.get(5)?);
                        Ok(provider)
                    })
                    .await?;
                Ok(rows.collect::<crate::db::Result<Vec<_>>>()?)
            })
        })
        .await
    }

    async fn set_provider_key(
        &self,
        space: &str,
        provider: &str,
        owner: &str,
        input: Option<ProviderKeyInput>,
    ) -> Result<(), DomainError> {
        let (space, provider, owner) = (space.to_owned(), provider.to_owned(), owner.to_owned());
        let secrets = self.secrets.clone();
        self.write(move |tx| {
            Box::pin(async move {
                let authorized = tx.one(
                    "SELECT 1 FROM space_members WHERE space_id=$1 AND user_id=$2
                     AND role='owner' FOR SHARE",
                    params![space,owner], |_| Ok(())
                ).await.optional()?;
                if authorized.is_none() {
                    return Err(DomainError::Unauthorized("space owner required".into()).into());
                }
                let (kind, url) = tx.one(
                    "SELECT kind,base_url FROM providers WHERE id=$1 FOR UPDATE",
                    params![provider],
                    |r| Ok((text_column::<ModelKind>(r,0)?, r.get::<_,String>(1)?))
                ).await.optional()?.ok_or_else(||DomainError::NotFound("provider".into()))?;
                if let Some(input) = input {
                    if kind != input.kind || url != input.base_url {
                        return Err(DomainError::Conflict("provider changed; reload before saving".into()).into());
                    }
                    let key = input.api_key.trim();
                    if key.is_empty() {
                        return Err(DomainError::Validation("apiKey is required".into()).into());
                    }
                    let sealed = secrets.seal(&format!("model/{space}/{provider}"),key)?;
                    tx.execute(
                        "INSERT INTO space_provider_keys(space_id,provider_id,api_key) VALUES($1,$2,$3)
                         ON CONFLICT(space_id,provider_id) DO UPDATE SET api_key=$3",
                        params![space,provider,sealed]
                    ).await?;
                } else {
                    tx.execute(
                        "DELETE FROM space_provider_keys WHERE space_id=$1 AND provider_id=$2",
                        params![space,provider]
                    ).await?;
                }
                Ok(())
            })
        }).await
    }

    async fn upsert_provider(
        &self,
        input: ProviderInput,
        now: i64,
    ) -> Result<ProviderView, DomainError> {
        validate_provider(&input)?;

        self.write(move |tx| Box::pin(async move {
            let taken = tx
                .one(
                    "SELECT 1 FROM providers WHERE name = $1 AND id <> $2",
                    params![input.name, input.id],
                    |_| Ok(()),
                ).await
                .optional()?;
            if taken.is_some() {
                return Err(DomainError::Conflict(format!(
                    "a provider named {} already exists",
                    input.name
                ))
                .into());
            }
            let kind = to_text(&input.kind)?;
            let redirected = tx.one(
                "SELECT EXISTS(SELECT FROM providers p JOIN space_provider_keys k ON p.id=k.provider_id
                  WHERE p.id=$1 AND (p.kind<>$2 OR p.base_url<>$3))",
                params![input.id, kind, input.base_url], |r| r.get::<_,bool>(0)
            ).await?;
            if redirected {
                return Err(DomainError::Conflict(
                    "endpoint has space keys attached; create a separate provider".into()
                ).into());
            }
            tx.execute(
                "INSERT INTO providers (id,name,kind,base_url,created_at,updated_at)
                 VALUES ($1,$2,$3,$4,$5,$5) ON CONFLICT(id) DO UPDATE
                 SET name=$2,kind=$3,base_url=$4,updated_at=$5",
                params![input.id,input.name,kind,input.base_url,now]
            ).await?;
            load_provider(tx, &input.id).await
        }))
        .await
    }

    async fn delete_provider(&self, provider_id: &str) -> Result<(), DomainError> {
        let provider_id = provider_id.to_owned();
        self.write(move |tx| {
            Box::pin(async move {
                if !exists(tx, "providers", &provider_id).await? {
                    return Err(DomainError::NotFound(format!("provider {provider_id}")).into());
                }
                let models: i64 = tx
                    .one(
                        "SELECT COUNT(*) FROM model_entries WHERE provider_id = $1",
                        params![&provider_id],
                        |row| row.get(0),
                    )
                    .await?;
                if models > 0 {
                    return Err(DomainError::Conflict(format!(
                        "provider {provider_id} still has {models} model(s)"
                    ))
                    .into());
                }
                tx.execute("DELETE FROM providers WHERE id = $1", params![&provider_id])
                    .await?;
                Ok(())
            })
        })
        .await
    }

    async fn list_models(&self) -> Result<Vec<ModelOption>, DomainError> {
        self.read(|conn| Box::pin(async move {
            let sql = format!(
                "SELECT {OPTION_COLUMNS} FROM model_entries e JOIN providers p ON p.id = e.provider_id \
                 ORDER BY p.name, e.id"
            );
            let statement = conn.statement(&sql);
            let rows = statement.map(&[], option_from_row).await?;
            Ok(rows.collect::<crate::db::Result<Vec<_>>>()?)
        }))
        .await
    }

    async fn upsert_model(&self, input: ModelInput, now: i64) -> Result<ModelOption, DomainError> {
        validate_model_ids(&input)?;
        self.write(move |tx| {
            Box::pin(async move {
                if !exists(tx, "providers", &input.provider_id).await? {
                    return Err(DomainError::Validation(format!(
                        "unknown providerId {}",
                        input.provider_id
                    ))
                    .into());
                }
                let stored = stored_capabilities(tx, &input.id).await?;
                let capabilities = merge_capabilities(stored, &input)?;
                tx.execute(
                "INSERT INTO model_entries (id, provider_id, model, image_input, context_window,
                     max_tokens, reasoning_efforts, default_effort, created_at, updated_at)
                 VALUES ($1, $2, $3, $4, $5, $6, $7::jsonb, $8, $9, $9)
                 ON CONFLICT(id) DO UPDATE SET provider_id = $2, model = $3, image_input = $4,
                     context_window = $5, max_tokens = $6, reasoning_efforts = $7::jsonb,
                     default_effort = $8, updated_at = $9",
                params![
                    input.id,
                    input.provider_id,
                    input.model,
                    capabilities.image_input,
                    capabilities.context_window,
                    capabilities.max_tokens,
                    serde_json::to_string(&capabilities.reasoning_efforts)?,
                    capabilities
                        .default_effort
                        .map(|effort| to_text(&effort))
                        .transpose()?,
                    now
                ],
            ).await?;
                if input.is_default == Some(true) || default_model(tx).await?.is_none() {
                    set_default(tx, &input.id).await?;
                }
                load_option(tx, &input.id).await
            })
        })
        .await
    }

    async fn delete_model(&self, model_id: &str) -> Result<(), DomainError> {
        let model_id = model_id.to_owned();
        self.write(move |tx| {
            Box::pin(async move {
                if !exists(tx, "model_entries", &model_id).await? {
                    return Err(DomainError::NotFound(format!("model {model_id}")).into());
                }
                let default = default_model(tx).await?;
                let is_default = default.as_deref() == Some(&model_id);
                let total: i64 = tx
                    .one("SELECT COUNT(*) FROM model_entries", &[], |row| row.get(0))
                    .await?;
                if is_default && total > 1 {
                    return Err(DomainError::Conflict(format!(
                        "model {model_id} is the default; make another model the default first"
                    ))
                    .into());
                }
                let selected = tx
                    .one(
                        "SELECT 1 FROM spaces WHERE model_id = $1 LIMIT 1",
                        params![&model_id],
                        |_| Ok(()),
                    )
                    .await
                    .optional()?;
                if selected.is_some() {
                    return Err(
                        DomainError::Conflict(format!("a space selects model {model_id}")).into(),
                    );
                }
                tx.execute(
                    "DELETE FROM model_entries WHERE id = $1",
                    params![&model_id],
                )
                .await?;
                if is_default {
                    tx.execute(
                        "DELETE FROM settings WHERE key = $1",
                        params![DEFAULT_MODEL],
                    )
                    .await?;
                }
                Ok(())
            })
        })
        .await
    }

    async fn set_space_model(
        &self,
        space_id: &str,
        choice: Option<ModelChoice>,
    ) -> Result<Space, DomainError> {
        if choice
            .as_ref()
            .is_some_and(|c| c.model_id.is_none() && c.thinking_level.is_none())
        {
            return Err(DomainError::Validation(
                "name a modelId, a thinkingLevel or both".to_owned(),
            ));
        }
        let space_id = space_id.to_owned();
        self.write(move |tx| {
            Box::pin(async move {
                load_space(tx, &space_id).await?;
                let (model_id, level) = match choice {
                    Some(choice) => (choice.model_id, choice.thinking_level),
                    None => (None, None),
                };
                if let Some(model_id) = &model_id
                    && !exists(tx, "model_entries", model_id).await?
                {
                    return Err(
                        DomainError::Validation(format!("unknown modelId {model_id}")).into(),
                    );
                }
                tx.execute(
                    "UPDATE spaces SET model_id = $2, thinking_level = $3 WHERE id = $1",
                    params![
                        space_id,
                        model_id,
                        level.map(|level| to_text(&level)).transpose()?
                    ],
                )
                .await?;
                load_space(tx, &space_id).await
            })
        })
        .await
    }
}

/// What `claim_runs` hands the worker for a space: its model, else the registry default, with
/// the provider's key decrypted. `None` when no model applies.
pub(crate) async fn space_model(
    conn: &Connection,
    secrets: &SecretKey,
    space_id: &str,
) -> Result<Option<ModelConfig>, StoreError> {
    let found = conn
        .one(
            "SELECT e.model, e.image_input, e.context_window, e.max_tokens, e.reasoning_efforts, \
                    e.default_effort, p.id, p.kind, p.base_url, k.api_key, s.thinking_level \
             FROM spaces s \
             JOIN model_entries e ON e.id = COALESCE(s.model_id, \
                  (SELECT value FROM settings WHERE key = 'default_model_id')) \
             JOIN providers p ON p.id = e.provider_id \
             JOIN space_provider_keys k ON k.provider_id=p.id AND k.space_id=s.id WHERE s.id = $1",
            params![space_id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, bool>(1)?,
                    row.get::<_, u32>(2)?,
                    row.get::<_, u32>(3)?,
                    json_column::<Vec<ReasoningEffort>>(row, 4)?,
                    optional_text_column::<ReasoningEffort>(row, 5)?,
                    row.get::<_, String>(6)?,
                    text_column::<ModelKind>(row, 7)?,
                    row.get::<_, String>(8)?,
                    row.get::<_, Vec<u8>>(9)?,
                    optional_text_column::<ReasoningEffort>(row, 10)?,
                ))
            },
        )
        .await
        .optional()?;
    let Some((
        model,
        image_input,
        context_window,
        max_tokens,
        reasoning_efforts,
        default_effort,
        provider_id,
        kind,
        base_url,
        sealed,
        level,
    )) = found
    else {
        return Ok(None);
    };
    Ok(Some(ModelConfig {
        kind,
        base_url,
        api_key: secrets.open(&format!("model/{space_id}/{provider_id}"), &sealed)?,
        model,
        context_window,
        max_tokens,
        // The level applies only where the model supports it.
        thinking_level: level.filter(|level| reasoning_efforts.contains(level)),
        reasoning_efforts,
        default_effort,
        image_input,
    }))
}

const PROVIDER_SELECT: &str = "SELECT p.id, p.name, p.kind, p.base_url, \
     (SELECT COUNT(*) FROM model_entries e WHERE e.provider_id = p.id) FROM providers p";

fn provider_from_row(row: &Row) -> crate::db::Result<ProviderView> {
    Ok(ProviderView {
        id: row.get(0)?,
        name: row.get(1)?,
        kind: text_column(row, 2)?,
        base_url: row.get(3)?,
        has_api_key: None,
        model_count: row.get(4)?,
    })
}

async fn load_provider(conn: &Connection, id: &str) -> Result<ProviderView, StoreError> {
    Ok(conn
        .one(
            &format!("{PROVIDER_SELECT} WHERE p.id = $1"),
            params![id],
            provider_from_row,
        )
        .await?)
}

fn option_from_row(row: &Row) -> crate::db::Result<ModelOption> {
    Ok(ModelOption {
        id: row.get(0)?,
        provider_id: row.get(1)?,
        provider_name: row.get(2)?,
        model: row.get(3)?,
        image_input: row.get(4)?,
        context_window: row.get(5)?,
        max_tokens: row.get(6)?,
        reasoning_efforts: json_column(row, 7)?,
        default_effort: optional_text_column(row, 8)?,
        is_default: row.get(9)?,
    })
}

async fn load_option(conn: &Connection, id: &str) -> Result<ModelOption, StoreError> {
    let sql = format!(
        "SELECT {OPTION_COLUMNS} FROM model_entries e JOIN providers p ON p.id = e.provider_id \
         WHERE e.id = $1"
    );
    Ok(conn.one(&sql, params![id], option_from_row).await?)
}

async fn stored_capabilities(
    conn: &Connection,
    id: &str,
) -> Result<Option<Capabilities>, StoreError> {
    Ok(conn
        .one(
            "SELECT image_input, context_window, max_tokens, reasoning_efforts, default_effort \
             FROM model_entries WHERE id = $1",
            params![id],
            |row| {
                Ok(Capabilities {
                    image_input: row.get(0)?,
                    context_window: row.get(1)?,
                    max_tokens: row.get(2)?,
                    reasoning_efforts: json_column(row, 3)?,
                    default_effort: optional_text_column(row, 4)?,
                })
            },
        )
        .await
        .optional()?)
}

async fn default_model(conn: &Connection) -> Result<Option<String>, StoreError> {
    Ok(conn
        .one(
            "SELECT value FROM settings WHERE key = $1",
            params![DEFAULT_MODEL],
            |row| row.get(0),
        )
        .await
        .optional()?)
}

async fn set_default(conn: &Connection, model_id: &str) -> Result<(), StoreError> {
    conn.execute(
        "INSERT INTO settings (key, value) VALUES ($1, $2)
         ON CONFLICT(key) DO UPDATE SET value = $2",
        params![DEFAULT_MODEL, model_id],
    )
    .await?;
    Ok(())
}

/// `table` is one of this module's own constants, never caller input.
async fn exists(conn: &Connection, table: &str, id: &str) -> Result<bool, StoreError> {
    Ok(conn
        .one(
            &format!("SELECT 1 FROM {table} WHERE id = $1"),
            params![id],
            |_| Ok(()),
        )
        .await
        .optional()?
        .is_some())
}

/// The stored spelling of an enum: its serde string.
fn to_text<T: Serialize>(value: &T) -> Result<String, StoreError> {
    match serde_json::to_value(value)? {
        serde_json::Value::String(text) => Ok(text),
        other => Ok(other.to_string()),
    }
}

fn conversion_error(index: usize, error: serde_json::Error) -> crate::db::Error {
    sqlx::Error::ColumnDecode {
        index: index.to_string(),
        source: Box::new(error),
    }
}

fn json_column<T: DeserializeOwned>(row: &Row, index: usize) -> crate::db::Result<T> {
    let text: String = row.get(index)?;
    serde_json::from_str(&text).map_err(|error| conversion_error(index, error))
}

fn text_column<T: DeserializeOwned>(row: &Row, index: usize) -> crate::db::Result<T> {
    let text: String = row.get(index)?;
    serde_json::from_value(serde_json::Value::String(text))
        .map_err(|error| conversion_error(index, error))
}

fn optional_text_column<T: DeserializeOwned>(
    row: &Row,
    index: usize,
) -> crate::db::Result<Option<T>> {
    let text: Option<String> = row.get(index)?;
    text.map(|text| serde_json::from_value(serde_json::Value::String(text)))
        .transpose()
        .map_err(|error| conversion_error(index, error))
}
