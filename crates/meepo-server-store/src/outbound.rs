//! Messages the bot posted on an agent's initiative, and their delivery to transcripts.

use crate::db::{Connection, OptionalExtension, Row, Transaction, params};
use async_trait::async_trait;
use meepo_core::DomainError;
use meepo_server_domain::{BotPost, HistoryMessage, OutboundStore, history_message};

use crate::error::StoreError;
use crate::rows::{append_session_event, int, load_session};
use crate::store::PgStore;

const POST_COLUMNS: &str =
    "idempotency_key, channel_id, chat_id, sub_id, external_message_id, author, text, created_at";

#[async_trait]
impl OutboundStore for PgStore {
    async fn bot_post(&self, idempotency_key: &str) -> Result<Option<BotPost>, DomainError> {
        let key = idempotency_key.to_owned();
        self.read(move |conn| {
            Box::pin(async move {
                Ok(conn
                    .one(
                        &format!("SELECT {POST_COLUMNS} FROM bot_posts WHERE idempotency_key = $1"),
                        params![&key],
                        post_from_row,
                    )
                    .await
                    .optional()?)
            })
        })
        .await
    }

    async fn record_bot_post(
        &self,
        post: BotPost,
        deliver_to: Option<&str>,
    ) -> Result<(), DomainError> {
        let deliver_to = deliver_to.map(str::to_owned);
        self.write(move |tx| {
            Box::pin(async move {
                let inserted = tx
                    .execute(
                        "INSERT INTO bot_posts (idempotency_key, channel_id, chat_id, sub_id,
                 external_message_id, author, text, created_at, delivered_session_id)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) ON CONFLICT DO NOTHING",
                        params![
                            post.idempotency_key,
                            post.channel_id,
                            post.chat_id,
                            post.sub_id,
                            post.external_message_id,
                            post.author,
                            post.text,
                            post.created_at,
                            deliver_to
                        ],
                    )
                    .await?;
                // A repeated key was recorded, and delivered, the first time.
                if inserted == 1
                    && let Some(session_id) = &deliver_to
                {
                    add_to_transcript(tx, session_id, &post, post.created_at).await?;
                }
                Ok(())
            })
        })
        .await
    }

    async fn deliver_bot_posts(
        &self,
        channel_id: &str,
        chat_id: &str,
        sub_ids: &[String],
        session_id: &str,
        now: i64,
    ) -> Result<usize, DomainError> {
        let (channel_id, chat_id, session_id) = (
            channel_id.to_owned(),
            chat_id.to_owned(),
            session_id.to_owned(),
        );
        let sub_ids = sub_ids.to_vec();
        self.write(move |tx| {
            Box::pin(async move {
                load_session(tx, &session_id).await?;
                let mut added = 0;
                for sub_id in &sub_ids {
                    let statement = tx.statement(&format!(
                    "SELECT {POST_COLUMNS} FROM bot_posts WHERE channel_id = $1 AND chat_id = $2 \
                     AND sub_id = $3 AND delivered_session_id IS NULL ORDER BY created_at"
                ));
                    let posts = statement
                        .map(params![channel_id, chat_id, sub_id], post_from_row)
                        .await?
                        .collect::<crate::db::Result<Vec<_>>>()?;
                    drop(statement);
                    for post in posts {
                        add_to_transcript(tx, &session_id, &post, now).await?;
                        tx.execute(
                        "UPDATE bot_posts SET delivered_session_id = $2 WHERE idempotency_key = $1",
                        params![post.idempotency_key, session_id],
                    ).await?;
                        added += 1;
                    }
                }
                Ok(added)
            })
        })
        .await
    }
}

fn post_from_row(row: &Row) -> crate::db::Result<BotPost> {
    Ok(BotPost {
        idempotency_key: row.get(0)?,
        channel_id: row.get(1)?,
        chat_id: row.get(2)?,
        sub_id: row.get(3)?,
        external_message_id: row.get(4)?,
        author: row.get(5)?,
        text: row.get(6)?,
        created_at: row.get(7)?,
    })
}

/// Adds the post as a history-only message, unless the transcript already holds it.
async fn add_to_transcript(
    tx: &Transaction,
    session_id: &str,
    post: &BotPost,
    now: i64,
) -> Result<(), StoreError> {
    let entry = history_message(&HistoryMessage {
        message_id: &post.external_message_id,
        role: "user",
        author: &post.author,
        author_open_id: None,
        content: &post.text,
        sent_at: post.created_at,
    });
    if has_external(tx, session_id, &entry.external_id).await? {
        return Ok(());
    }
    let event =
        append_session_event(tx, session_id, &entry.kind, &entry.payload, None, now).await?;
    tx.execute(
        "UPDATE session_events SET external_id = $3, history_only = TRUE \
         WHERE session_id = $1 AND seq = $2",
        params![session_id, int(event.seq), entry.external_id],
    )
    .await?;
    Ok(())
}

async fn has_external(
    conn: &Connection,
    session_id: &str,
    external_id: &str,
) -> Result<bool, StoreError> {
    let found: Option<i64> = conn
        .one(
            "SELECT 1 FROM session_events WHERE session_id = $1 AND external_id = $2",
            params![session_id, external_id],
            |row| row.get(0),
        )
        .await
        .optional()?;
    Ok(found.is_some())
}
