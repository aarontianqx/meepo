//! Structured questions of agents: one row each, resolved by one conditional update.

use crate::db::{Connection, OptionalExtension, Row, Transaction, params};
use async_trait::async_trait;
use meepo_core::{DomainError, Question, QuestionAnswer, QuestionStatus};
use meepo_server_domain::{Effect, QuestionEffects, QuestionStore, Resolution};
use serde_json::json;

use crate::error::StoreError;
use crate::rows::{append_session_event, load_session};
use crate::store::PgStore;

const COLUMNS: &str = "id, session_id, run_id, idempotency_key, prompt, options, multi_select, \
     allow_other, status, created_at, expires_at, resolved_at, answer, card_id, card_message_id";

#[async_trait]
impl QuestionStore for PgStore {
    async fn question(&self, id: &str) -> Result<Option<Question>, DomainError> {
        let id = id.to_owned();
        self.read(move |conn| Box::pin(async move { load(conn, "id", &id).await }))
            .await
    }

    async fn question_by_key(&self, key: &str) -> Result<Option<Question>, DomainError> {
        let key = key.to_owned();
        self.read(move |conn| Box::pin(async move { load(conn, "idempotency_key", &key).await }))
            .await
    }

    async fn open_question(
        &self,
        question: Question,
        now: i64,
    ) -> Result<Vec<Question>, DomainError> {
        self.write(move |tx| Box::pin(async move {
            load_session(tx, &question.session_id).await?;
            let previous = supersede_open(tx, &question.session_id, now).await?;
            tx.execute(
                &format!(
                    "INSERT INTO questions ({COLUMNS}, wake_owed, card_owed)
                     VALUES ($1, $2, $3, $4, $5, $6::jsonb, $7, $8, 'open', $9, $10, NULL, NULL, $11, $12, false, false)"
                ),
                params![
                    question.id,
                    question.session_id,
                    question.run_id,
                    question.idempotency_key,
                    question.prompt,
                    serde_json::to_string(&question.options)?,
                    question.multi_select,
                    question.allow_other,
                    question.created_at,
                    question.expires_at,
                    question.card_id,
                    question.card_message_id,
                ],
            ).await?;
            append_session_event(
                tx,
                &question.session_id,
                "question",
                &json!({
                    "questionId": question.id,
                    "prompt": question.prompt,
                    "options": question.options,
                    "multiSelect": question.multi_select,
                    "allowOther": question.allow_other,
                    "expiresAt": question.expires_at,
                }),
                Some(&question.run_id),
                now,
            ).await?;
            Ok(previous)
        }))
        .await
    }

    async fn resolve_question(
        &self,
        id: &str,
        resolution: Resolution,
        now: i64,
    ) -> Result<Option<Question>, DomainError> {
        let id = id.to_owned();
        self.write(move |tx| Box::pin(async move { resolve(tx, &id, &resolution, now).await }))
            .await
    }

    async fn supersede_open_question(
        &self,
        session_id: &str,
        now: i64,
    ) -> Result<Option<Question>, DomainError> {
        let session_id = session_id.to_owned();
        self.write(move |tx| {
            Box::pin(async move { Ok(supersede_open(tx, &session_id, now).await?.pop()) })
        })
        .await
    }

    async fn expired_questions(&self, now: i64) -> Result<Vec<Question>, DomainError> {
        self.read(move |conn| {
            Box::pin(async move {
                query(
                    conn,
                    &format!(
                        "SELECT {COLUMNS} FROM questions WHERE status = 'open' AND expires_at <= $1"
                    ),
                    params![now],
                )
                .await
            })
        })
        .await
    }

    async fn questions_of_closed_sessions(&self) -> Result<Vec<Question>, DomainError> {
        self.read(move |conn| {
            Box::pin(async move {
                query(
                    conn,
                    &format!(
                        "SELECT {COLUMNS} FROM questions WHERE status = 'open' AND session_id IN \
                     (SELECT id FROM sessions WHERE closed_at IS NOT NULL)"
                    ),
                    &[],
                )
                .await
            })
        })
        .await
    }

    async fn pending_question_effects(&self) -> Result<Vec<QuestionEffects>, DomainError> {
        self.read(move |conn| {
            Box::pin(async move {
                let statement = conn.statement(&format!(
                    "SELECT {COLUMNS}, wake_owed, card_owed FROM questions \
                 WHERE wake_owed = TRUE OR card_owed = TRUE ORDER BY created_at"
                ));
                let rows = statement
                    .map(&[], |row| {
                        Ok((
                            question_from_row(row)?,
                            row.get::<_, bool>(15)?,
                            row.get::<_, bool>(16)?,
                        ))
                    })
                    .await?
                    .collect::<crate::db::Result<Vec<_>>>()?;
                Ok(rows
                    .into_iter()
                    .map(|(question, wake, card)| QuestionEffects {
                        question,
                        wake,
                        card,
                    })
                    .collect())
            })
        })
        .await
    }

    async fn mark_effect_done(&self, id: &str, effect: Effect) -> Result<(), DomainError> {
        let id = id.to_owned();
        self.write(move |tx| {
            Box::pin(async move {
                let column = match effect {
                    Effect::Wake => "wake_owed",
                    Effect::Card => "card_owed",
                };
                tx.execute(
                    &format!("UPDATE questions SET {column} = false WHERE id = $1"),
                    params![&id],
                )
                .await?;
                Ok(())
            })
        })
        .await
    }
}

async fn load(
    conn: &Connection,
    column: &str,
    value: &str,
) -> Result<Option<Question>, StoreError> {
    Ok(conn
        .one(
            &format!("SELECT {COLUMNS} FROM questions WHERE {column} = $1"),
            params![value],
            question_from_row,
        )
        .await
        .optional()?)
}

async fn query(
    conn: &Connection,
    sql: &str,
    params: crate::db::Params<'_>,
) -> Result<Vec<Question>, StoreError> {
    let statement = conn.statement(sql);
    let rows = statement
        .map(params, question_from_row)
        .await?
        .collect::<crate::db::Result<Vec<_>>>()?;
    Ok(rows)
}

fn question_from_row(row: &Row) -> crate::db::Result<Question> {
    let status: String = row.get(8)?;
    let options: String = row.get(5)?;
    let answer: Option<String> = row.get(12)?;
    Ok(Question {
        id: row.get(0)?,
        session_id: row.get(1)?,
        run_id: row.get(2)?,
        idempotency_key: row.get(3)?,
        prompt: row.get(4)?,
        options: serde_json::from_str(&options).unwrap_or_default(),
        multi_select: row.get(6)?,
        allow_other: row.get(7)?,
        status: QuestionStatus::parse(&status).unwrap_or(QuestionStatus::Cancelled),
        created_at: row.get(9)?,
        expires_at: row.get(10)?,
        resolved_at: row.get(11)?,
        answer: answer.and_then(|text| serde_json::from_str::<QuestionAnswer>(&text).ok()),
        card_id: row.get(13)?,
        card_message_id: row.get(14)?,
    })
}

/// Ends the session's open question as superseded; the questions that were ended.
async fn supersede_open(
    tx: &Transaction,
    session_id: &str,
    now: i64,
) -> Result<Vec<Question>, StoreError> {
    let open: Vec<String> = {
        let statement =
            tx.statement("SELECT id FROM questions WHERE session_id = $1 AND status = 'open'");
        statement
            .map(params![session_id], |row| row.get(0))
            .await?
            .collect::<crate::db::Result<_>>()?
    };
    let mut ended = Vec::new();
    for id in open {
        if let Some(question) = resolve(tx, &id, &Resolution::Superseded, now).await? {
            ended.push(question);
        }
    }
    Ok(ended)
}

/// The conditional update that makes exactly one resolution win.
async fn resolve(
    tx: &Transaction,
    id: &str,
    resolution: &Resolution,
    now: i64,
) -> Result<Option<Question>, StoreError> {
    let (status, answer) = match resolution {
        Resolution::Answered(answer) => (QuestionStatus::Answered, Some(answer)),
        Resolution::Expired => (QuestionStatus::Expired, None),
        Resolution::Superseded => (QuestionStatus::Superseded, None),
        Resolution::Cancelled => (QuestionStatus::Cancelled, None),
    };
    let wake = matches!(status, QuestionStatus::Answered | QuestionStatus::Expired);
    let changed = tx.execute(
        "UPDATE questions SET status = $2, resolved_at = $3, answer = $4::jsonb, wake_owed = $5, \
         card_owed = TRUE WHERE id = $1 AND status = 'open'",
        params![
            id,
            status.as_str(),
            now,
            answer.map(serde_json::to_string).transpose()?,
            wake
        ],
    ).await?;
    if changed == 0 {
        return Ok(None);
    }
    let question = load(tx, "id", id)
        .await?
        .ok_or_else(|| DomainError::NotFound(format!("question {id}")))?;
    append_session_event(
        tx,
        &question.session_id,
        "question_resolved",
        &json!({
            "questionId": question.id,
            "status": status.as_str(),
            "answer": question.answer,
        }),
        None,
        now,
    )
    .await?;
    Ok(Some(question))
}
