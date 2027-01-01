//! IM windows: sessions addressed by chat, processed messages, history entries and run cards.

mod inbox;
use crate::db::{Connection, OptionalExtension, params};
use async_trait::async_trait;
use meepo_core::{DomainError, Run, Session, SessionEvent, SessionKind, StoredEvent, new_id};
use meepo_protocol::dispatch::Attachment;
use meepo_server_domain::{
    CardRecord, ChatMessage, ChatTurn, Fallout, HistoryEntry, ImStore, LiveRun, OpenWindow,
    ShareCardUpdate, ShareConfirmation, Turn, TurnCursor, validate_message_text,
};
use meepo_server_domain::{InboxEntry, Receipt, WindowStop, window_key};
use serde_json::Value;

use crate::error::StoreError;
use crate::rows::{
    RUN_COLUMNS, SESSION_COLUMNS, append_session_event, int, load_session, load_space, queue_turn,
    run_from_row, session_from_row, uint,
};
use crate::session::close_session_tx;
use crate::store::PgStore;

pub(crate) async fn turn_target(
    db: &Connection,
    run: &str,
) -> Result<meepo_server_domain::PostTarget, StoreError> {
    // A thread needs its root even for autonomous turns. A main chat only quotes
    // the original external input of this run, never the opener of the session.
    let (chat_id, in_thread, anchor): (String, bool, Option<String>) = db.one(
        "SELECT s.chat_id, s.kind='thread', CASE WHEN s.kind='thread' THEN s.anchor_message_id
           ELSE (SELECT e.payload->>'externalMessageId' FROM session_events e
                WHERE e.session_id=s.id AND e.run_id=r.id AND e.type='user_message'
                AND NOT e.history_only ORDER BY e.seq LIMIT 1) END
         FROM runs r JOIN sessions s ON s.id=r.session_id WHERE r.id=$1 AND s.channel_id IS NOT NULL",
        params![run], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?))
    ).await?;
    if in_thread && anchor.is_none() {
        return Err(DomainError::Conflict("Missing thread root".into()).into());
    }
    Ok(meepo_server_domain::PostTarget {
        chat_id,
        in_thread,
        anchor_message_id: anchor.filter(|id| in_thread || meepo_core::platform_message_id(id)),
    })
}

// A share and its quoted parent have independent previews. The full catalog
// stays in the same transaction as the turn, outside the dispatch frame.
fn attachment_preview(
    attachments: Vec<Attachment>,
    text: &mut String,
) -> (Vec<Attachment>, Vec<(String, Attachment)>) {
    const PREVIEW: usize = 4;
    let mut seen = std::collections::HashSet::new();
    let mut counts = std::collections::BTreeMap::new();
    let mut preview = Vec::new();
    let mut catalog = Vec::new();
    for attachment in attachments {
        let reference = attachment.reference();
        if !seen.insert(reference.clone()) {
            continue;
        }
        let count = counts
            .entry(attachment.message_id.clone())
            .or_insert(0usize);
        *count += 1;
        if *count <= PREVIEW {
            preview.push(attachment.clone());
        }
        catalog.push((reference, attachment));
    }
    for (source, count) in counts {
        if count > PREVIEW {
            text.push_str(&format!(
                "\n[附件目录：共 {count} 个已登记资源，预览前 {PREVIEW} 个。用 download_attachment(messageId={source:?}) 分页列出资源。]"
            ));
        }
    }
    (preview, catalog)
}

#[async_trait]
impl ImStore for PgStore {
    async fn sender_blocked(&self, channel: &str, sender: &str) -> Result<bool, DomainError> {
        let (channel, sender) = (channel.to_owned(), sender.to_owned());
        self.read(move |db| {
            Box::pin(async move {
                Ok(db
                    .one(
                        "SELECT sender_blocked($1,$2)",
                        params![channel, sender],
                        |r| r.get(0),
                    )
                    .await?)
            })
        })
        .await
    }
    async fn group_route(
        &self,
        channel: &str,
    ) -> Result<meepo_server_domain::Channel, DomainError> {
        let channel = channel.to_owned();
        self.read(move |db| {
            Box::pin(async move { crate::channel::load_channel(db, &channel).await })
        })
        .await
    }

    async fn activate_group(
        &self,
        route: &meepo_server_domain::Channel,
        message: &meepo_server_domain::InboundMessage,
        now: i64,
    ) -> Result<bool, DomainError> {
        if message.chat_type != meepo_server_domain::ChatType::Group
            || message.chat_id.trim().is_empty()
            || message.sender_open_id.is_empty()
            || message.message_id.is_empty()
        {
            return Ok(false);
        }
        let (channel, app, space) = (
            route.id.clone(),
            route.app_id.clone(),
            route.space_id.clone(),
        );
        let (chat, sender, id) = (
            message.chat_id.clone(),
            message.sender_open_id.clone(),
            message.message_id.clone(),
        );
        self.write(move |db| {
            Box::pin(async move {
                let mut current = crate::channel::load_channel(db, &channel).await?;
                if current.app_id != app
                    || current.space_id != space
                    || !inbox::admissible(db, &channel, &id, now).await?
                {
                    return Ok(false);
                }
                let fresh = record_processed(db, &channel, &id, now).await?;
                let manager: bool = db
                    .one(
                        "SELECT EXISTS(SELECT 1 FROM im_people p JOIN space_members m
                  ON m.space_id=$1 AND m.user_id=p.member
                  WHERE p.channel_id=$2 AND p.sender=$3 AND p.link IS NOT NULL
                    AND m.role IN ('owner','operator')
                    UNION ALL SELECT 1 FROM channels c JOIN external_identities i ON i.issuer='im/'||c.kind||'/'||c.app_id
                    JOIN space_members m ON m.space_id=c.space_id AND m.user_id=i.principal
                    WHERE c.space_id=$1 AND c.id=$2 AND i.subject=$3 AND NOT i.disabled AND m.role IN ('owner','operator'))",
                        params![space, channel, sender],
                        |row| row.get(0),
                    )
                    .await?;
                if !manager || current.bound_chat_ids.contains(&chat) {
                    return Ok(manager);
                }
                // A delayed acknowledgement must never undo a later unbind.
                if !fresh {
                    return Ok(false);
                }
                current.bound_chat_ids.push(chat);
                db.execute(
                    "UPDATE channels SET bound_chat_ids=$2::jsonb, updated_at=$3 WHERE id=$1",
                    params![
                        channel,
                        serde_json::to_string(&current.bound_chat_ids)?,
                        now
                    ],
                )
                .await?;
                Ok(true)
            })
        })
        .await
    }

    async fn thread_muted(&self, session: &str) -> Result<bool, DomainError> {
        let id = session.to_owned();
        self.read(move |db| Box::pin(async move { muted(db, &id).await }))
            .await
    }

    async fn set_muted(
        &self,
        session: &str,
        message: &str,
        muted: bool,
        now: i64,
    ) -> Result<bool, DomainError> {
        let (id, mid) = (session.to_owned(), message.to_owned());
        self.write(move |db| {
            Box::pin(async move {
                let Some(s) = control_session(db, &id, &mid, now).await? else {
                    return Ok(false);
                };
                if s.kind != SessionKind::Thread {
                    return Err(DomainError::Validation("Only threads can be muted".into()).into());
                }
                db.execute(
                    "UPDATE sessions SET muted=$1 WHERE id=$2",
                    params![muted, id],
                )
                .await?;
                Ok(true)
            })
        })
        .await
    }

    async fn record_muted(
        &self,
        session: &str,
        m: ChatMessage,
        now: i64,
    ) -> Result<(), DomainError> {
        let id = session.to_owned();
        self.write(move |db| {
            Box::pin(async move {
                let Some(s) = control_session(db, &id, &m.message_id, now).await? else {
                    return Ok(());
                };
                if !muted(db, &id).await? {
                    return Ok(());
                }
                let channel = s.channel_id.as_deref().unwrap_or_default();
                crate::retrieval::passive(db, channel, &s, &m, now).await?;
                let entry =
                    meepo_server_domain::history_message(&meepo_server_domain::HistoryMessage {
                        message_id: &m.message_id,
                        role: "user",
                        author: &m.author_name,
                        author_open_id: Some(&m.author_id),
                        content: &m.text,
                        sent_at: m.sent_at.unwrap_or(now),
                    });
                insert_history(db, &id, entry, now).await?;
                Ok(())
            })
        })
        .await
    }

    async fn queue_compaction(
        &self,
        session: &str,
        message: &str,
        focus: &str,
        now: i64,
    ) -> Result<(), DomainError> {
        let (id, mid, focus) = (session.to_owned(), message.to_owned(), focus.to_owned());
        self.write(move |db| Box::pin(async move {
            let Some(s) = control_session(db, &id, &mid, now).await? else {
                return Ok(())
            };
            // Maintenance must neither consume pending history nor impersonate a user turn.
            db.execute(
                "INSERT INTO runs(id,space_id,session_id,prompt,status,manual_compact,created_at,updated_at)
                VALUES($1,$2,$3,$4,'queued',true,$5,$6) ON CONFLICT(session_id) WHERE status='queued' AND manual_compact = TRUE
                DO UPDATE SET prompt=excluded.prompt,updated_at=excluded.updated_at",
                params![new_id("run"), s.space_id, id, focus, now, now],
            ).await?;
            Ok(())
        })).await
    }

    async fn confirm_share(
        &self,
        channel: &str,
        run: &str,
        sender: &str,
        now: i64,
    ) -> Result<ShareConfirmation, DomainError> {
        let (channel, run, sender) = (channel.to_owned(), run.to_owned(), sender.to_owned());
        self.write(move |tx| {
            Box::pin(
                async move { crate::retrieval::confirm(tx, &channel, &run, &sender, now).await },
            )
        })
        .await
    }

    async fn message_processed(
        &self,
        channel_id: &str,
        message_id: &str,
    ) -> Result<bool, DomainError> {
        let (channel_id, message_id) = (channel_id.to_owned(), message_id.to_owned());
        self.read(move |conn| {
            Box::pin(async move { is_processed(conn, &channel_id, &message_id).await })
        })
        .await
    }

    async fn mark_processed(
        &self,
        channel_id: &str,
        message_id: &str,
        now: i64,
    ) -> Result<(), DomainError> {
        let (channel_id, message_id) = (channel_id.to_owned(), message_id.to_owned());
        self.write(move |tx| {
            Box::pin(async move {
                record_processed(tx, &channel_id, &message_id, now).await?;
                Ok(())
            })
        })
        .await
    }

    async fn inbox_put(&self, channel: &str, event: InboxEntry) -> Result<(), DomainError> {
        let channel = channel.to_owned();
        self.write(move |db| Box::pin(async move {
            if is_processed(db, &channel, &event.id).await? {
                return Ok(());
            }
            let inserted = db.execute(
                "INSERT INTO inbound_inbox(channel_id,message_id,window_key,urgent,event,received_at,sent_at,expires_at)
                 VALUES ($1,$2,$3,$4,$5::jsonb,$6,$7,$8) ON CONFLICT(channel_id,message_id) DO NOTHING",
                params![channel, event.id, event.window, event.urgent, event.body.to_string(),
                        event.received_at, event.sent_at, event.expires_at],
            ).await?;
            if inserted != 0 && !inbox::admissible(db, &channel, &event.id, event.received_at).await? {
                inbox::finish(db, &channel, &event.id, Receipt::Failed("stale")).await?;
            }
            Ok(())
        })).await
    }

    async fn inbox_pending(&self, channel: &str, now: i64) -> Result<Vec<InboxEntry>, DomainError> {
        let channel = channel.to_owned();
        self.read(move |db| Box::pin(async move { inbox::pending(db, &channel, now).await }))
            .await
    }
    async fn inbox_done(
        &self,
        channel: &str,
        id: &str,
        result: Receipt,
    ) -> Result<(), DomainError> {
        let (channel, id) = (channel.to_owned(), id.to_owned());
        self.write(move |db| {
            Box::pin(async move { inbox::finish(db, &channel, &id, result).await })
        })
        .await
    }

    async fn stop_window(
        &self,
        request: WindowStop,
        now: i64,
    ) -> Result<Option<(usize, Fallout)>, DomainError> {
        self.write(move |db| Box::pin(async move { inbox::stop(db, request, now).await }))
            .await
    }

    async fn find_window(
        &self,
        space_id: &str,
        channel_id: &str,
        chat_id: &str,
        thread_id: &str,
    ) -> Result<Option<Session>, DomainError> {
        let key = [space_id, channel_id, chat_id, thread_id].map(str::to_owned);
        self.read(move |conn| Box::pin(async move { open_window_session(conn, &key).await }))
            .await
    }

    async fn open_window(&self, window: OpenWindow, now: i64) -> Result<Session, DomainError> {
        self.write(move |tx| {
            Box::pin(async move {
                load_space(tx, &window.space_id).await.map_err(|_| {
                    DomainError::Validation(format!("unknown space {}", window.space_id))
                })?;
                let key = [
                    window.space_id.as_str(),
                    window.channel_id.as_str(),
                    window.chat_id.as_str(),
                    window.thread_id.as_str(),
                ]
                .map(str::to_owned);
                if let Some(existing) = open_window_session(tx, &key).await? {
                    if existing.anchor_message_id.is_none() && window.anchor_message_id.is_some() {
                        tx.execute(
                            "UPDATE sessions SET anchor_message_id = $2 WHERE id = $1",
                            params![existing.id, window.anchor_message_id],
                        )
                        .await?;
                        return load_session(tx, &existing.id).await;
                    }
                    return Ok(existing);
                }
                let id = new_id("ses");
                tx.execute(
                    "INSERT INTO sessions (id, space_id, kind, channel_id, chat_id, thread_id,
                 anchor_message_id, prewarm_card_id, created_at, last_active_at)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $9)",
                    params![
                        id,
                        window.space_id,
                        window.kind.as_str(),
                        window.channel_id,
                        window.chat_id,
                        window.thread_id,
                        window.anchor_message_id,
                        window.prewarm_card_id,
                        now
                    ],
                )
                .await?;
                load_session(tx, &id).await
            })
        })
        .await
    }

    async fn claim_prewarm_card(&self, session_id: &str) -> Result<Option<String>, DomainError> {
        let session_id = session_id.to_owned();
        self.write(move |tx| {
            Box::pin(async move {
                let card = load_session(tx, &session_id).await?.prewarm_card_id;
                if card.is_some() {
                    tx.execute(
                        "UPDATE sessions SET prewarm_card_id = NULL WHERE id = $1",
                        params![&session_id],
                    )
                    .await?;
                }
                Ok(card)
            })
        })
        .await
    }

    async fn post_chat_turn(
        &self,
        channel_id: &str,
        session_id: &str,
        message: ChatMessage,
        now: i64,
    ) -> Result<Option<Run>, DomainError> {
        validate_message_text(&message.text)?;
        let (channel_id, session_id) = (channel_id.to_owned(), session_id.to_owned());
        self.write(move |tx| {
            Box::pin(async move {
                if tx
                    .one(
                        "SELECT sender_blocked($1,$2)",
                        params![channel_id, message.author_id],
                        |r| r.get::<_, bool>(0),
                    )
                    .await?
                    || !inbox::admissible(tx, &channel_id, &message.message_id, now).await?
                    || !record_processed(tx, &channel_id, &message.message_id, now).await?
                {
                    return Ok(None);
                }
                let session = load_session(tx, &session_id).await?;
                if session.status == meepo_core::SessionStatus::Closed {
                    return Err(DomainError::Conflict("the session is closed".to_owned()).into());
                }
                if message.direct.as_ref().is_some_and(|d| d.private) {
                    let allowed = crate::channel::load_channel(tx, &channel_id)
                        .await?
                        .allowed_open_ids;
                    if !allowed.is_empty() && !allowed.contains(&message.author_id) {
                        return Err(
                            DomainError::Unauthorized("Window access revoked".into()).into()
                        );
                    }
                }
                inbox::finish(tx, &channel_id, &message.message_id, Receipt::Handled).await?;
                let mut message = message;
                let source =
                    crate::retrieval::inbound(tx, &channel_id, &session, &message, now).await?;
                let publication =
                    if let Some(request) = source.as_ref().and_then(|a| a.publication_request()) {
                        message.text = request.to_owned();
                        message.attachments.clear();
                        true
                    } else {
                        false
                    };
                let attachments = std::mem::take(&mut message.attachments);
                let (preview, catalog) = attachment_preview(attachments, &mut message.text);
                let turn = Turn::Chat(ChatTurn {
                    message_id: message.message_id,
                    text: message.text,
                    author_id: message.author_id,
                    author_name: message.author_name,
                    chat_label: message.chat_label,
                    sent_at: message.sent_at,
                    attachments: preview,
                });
                let (_, run) = if publication {
                    crate::rows::queue_publication(tx, &session, &turn, now).await?
                } else {
                    queue_turn(tx, &session, &turn, now).await?
                };
                if !catalog.is_empty() {
                    let insert = tx.statement(
                        "INSERT INTO session_attachments VALUES ($1, $2, $3, $4::jsonb)",
                    );
                    for (reference, attachment) in catalog {
                        insert
                            .execute(params![
                                session_id,
                                reference,
                                run.id,
                                serde_json::to_string(&attachment)?
                            ])
                            .await?;
                    }
                }
                if let Some(authority) = source {
                    authority.save(tx, &run.id).await?;
                } else {
                    crate::retrieval::unverified(tx, &session, &run.id, &turn).await?;
                }
                Ok(Some(run))
            })
        })
        .await
    }

    async fn reset_window(
        &self,
        channel_id: &str,
        session_id: &str,
        message_id: &str,
        now: i64,
    ) -> Result<Option<(Session, Fallout)>, DomainError> {
        let (channel_id, session_id, message_id) = (
            channel_id.to_owned(),
            session_id.to_owned(),
            message_id.to_owned(),
        );
        self.write(move |tx| {
            Box::pin(async move {
                if !record_processed(tx, &channel_id, &message_id, now).await? {
                    return Ok(None);
                }
                if !inbox::admissible(tx, &channel_id, &message_id, now).await? {
                    return Ok(None);
                }
                let session = load_session(tx, &session_id).await?;
                let key = window_key(&session.chat_id, &session.thread_id);
                if !inbox::advance(tx, &channel_id, &key, Some(&message_id), now).await? {
                    return Ok(None);
                }
                let (old, fallout) = close_session_tx(tx, &session_id, now).await?;
                let id = new_id("ses");
                tx.execute(
                    "INSERT INTO sessions (id, space_id, kind, channel_id, chat_id, thread_id,
                 anchor_message_id, created_at, last_active_at)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $8)",
                    params![
                        id,
                        old.space_id,
                        old.kind.as_str(),
                        old.channel_id,
                        old.chat_id,
                        old.thread_id,
                        message_id,
                        now
                    ],
                )
                .await?;
                Ok(Some((load_session(tx, &id).await?, fallout)))
            })
        })
        .await
    }

    async fn eligible_workers(
        &self,
        session_id: &str,
        now: i64,
    ) -> Result<Vec<String>, DomainError> {
        let session_id = session_id.to_owned();
        self.read(move |conn| {
            Box::pin(async move {
                let session = load_session(conn, &session_id).await?;
                let space = load_space(conn, &session.space_id).await?;
                let statement = conn.statement(
                    "SELECT w.id, w.tags FROM workers w WHERE EXISTS (\
                   SELECT 1 FROM dispatch_spaces e WHERE e.worker_id = w.id AND e.space_id = $1 \
                     AND (e.expires_at IS NULL OR e.expires_at > $2))",
                );
                let workers = statement
                    .map(params![session.space_id, now], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                    })
                    .await?
                    .collect::<crate::db::Result<Vec<_>>>()?;
                let pinned = match session.kind {
                    SessionKind::Main => space.bound_worker_id.clone(),
                    SessionKind::Thread => session.bound_worker_id.clone(),
                };
                Ok(workers
                    .into_iter()
                    .filter(|(id, tags)| match &pinned {
                        Some(pinned) => pinned == id,
                        None if session.kind == SessionKind::Main => true,
                        None => {
                            let tags: Vec<String> = serde_json::from_str(tags).unwrap_or_default();
                            space.required_tags.iter().all(|tag| tags.contains(tag))
                        }
                    })
                    .map(|(id, _)| id)
                    .collect())
            })
        })
        .await
    }

    async fn post_system_turn(
        &self,
        channel_id: &str,
        session_id: &str,
        key: &str,
        text: &str,
        now: i64,
    ) -> Result<Option<Run>, DomainError> {
        let (channel_id, session_id, key, text) = (
            channel_id.to_owned(),
            session_id.to_owned(),
            key.to_owned(),
            text.to_owned(),
        );
        self.write(move |tx| {
            Box::pin(async move {
                if !record_processed(tx, &channel_id, &key, now).await? {
                    return Ok(None);
                }
                let session = load_session(tx, &session_id).await?;
                if session.status == meepo_core::SessionStatus::Closed {
                    return Err(DomainError::Conflict("the session is closed".to_owned()).into());
                }
                let (_, run) = queue_turn(tx, &session, &Turn::System { text }, now).await?;
                Ok(Some(run))
            })
        })
        .await
    }

    async fn turn_cursor(&self, session_id: &str) -> Result<TurnCursor, DomainError> {
        let session_id = session_id.to_owned();
        self.read(move |conn| {
            Box::pin(async move {
                // The latest turn is the latest `user_message`; imported messages are not.
                let latest: Option<Option<i64>> = conn
                    .one(
                        "SELECT (event_fields(payload) #>> '{sentAt}')::bigint FROM session_events \
                     WHERE session_id = $1 AND type = 'user_message' ORDER BY seq DESC LIMIT 1",
                        params![&session_id],
                        |row| row.get(0),
                    )
                    .await
                    .optional()?;
                Ok(TurnCursor {
                    started: latest.is_some(),
                    last_sent_at: latest.flatten(),
                })
            })
        })
        .await
    }

    async fn append_history(
        &self,
        session_id: &str,
        entries: Vec<HistoryEntry>,
        now: i64,
    ) -> Result<Vec<SessionEvent>, DomainError> {
        let session_id = session_id.to_owned();
        self.write(move |tx| {
            Box::pin(async move {
                load_session(tx, &session_id).await?;
                let mut added = Vec::new();
                for entry in entries {
                    if let Some(event) = insert_history(tx, &session_id, entry, now).await? {
                        added.push(event);
                    }
                }
                Ok(added)
            })
        })
        .await
    }

    async fn forget_processed_before(&self, before: i64) -> Result<u64, DomainError> {
        self.write(move |tx| {
            Box::pin(async move {
                let removed = tx
                    .execute(
                        "DELETE FROM processed_messages WHERE created_at < $1",
                        params![before],
                    )
                    .await?;
                // Limit raw retention even when a channel cannot reconnect to process expiry.
                tx.execute(
                    "UPDATE inbound_inbox SET event=NULL, outcome='failed', reason='expired'
                 WHERE event IS NOT NULL AND expires_at<=$1 AND NOT EXISTS
                   (SELECT 1 FROM channels WHERE id=inbound_inbox.channel_id AND connected)",
                    params![before.saturating_add(6 * 24 * 3600 * 1000)],
                )
                .await?;
                tx.execute(
                    "DELETE FROM inbound_inbox WHERE event IS NULL AND expires_at<$1",
                    params![before],
                )
                .await?;
                Ok(removed as u64)
            })
        })
        .await
    }

    async fn live_runs(&self, channel_id: &str) -> Result<Vec<LiveRun>, DomainError> {
        let channel_id = channel_id.to_owned();
        self.read(move |conn| Box::pin(async move {
            let statement = conn.statement(&format!(
                "SELECT {RUN_COLUMNS},manual_compact,card_model,
                   final_only,
                   manual_compact OR EXISTS(SELECT 1 FROM session_events e
                   WHERE e.run_id=runs.id AND e.type='user_message') AS user_initiated, EXISTS(SELECT FROM session_mail WHERE recipient_run=runs.id) AS mail
                 FROM runs WHERE session_id IN (SELECT id FROM sessions WHERE channel_id = $1) \
                   AND delivery='pending' AND (status NOT IN ('queued','dispatched','running') OR (NOT final_only AND NOT EXISTS (SELECT 1 FROM schedule_fires f WHERE f.work_id=runs.id AND f.conditional = TRUE UNION ALL SELECT 1 FROM process_receipts WHERE wake_id=runs.id ))) \
                 ORDER BY manual_compact DESC,ordinal"
            ));
            let runs = statement
                .map(params![channel_id], |row| {
                    Ok((
                        run_from_row(row)?,
                        row.get("mail")?,
                        row.get("final_only")?,
                        row.get("user_initiated")?,
                        row.get("manual_compact")?,
                        row.get("card_model")?,
                    ))
                }).await?
                .collect::<crate::db::Result<Vec<(Run,bool,bool,bool,bool,Option<String>)>>>()?;
            let mut live = Vec::with_capacity(runs.len());
            for (run,mail,final_only, user_initiated, manual_compact, card_model) in runs {
                let session_id = run.session_id.clone().unwrap_or_default();
                live.push(LiveRun {
                    final_only,
                    manual_compact,
                    card_model,
                    mail,user_initiated:user_initiated||mail,
                    offer_share: crate::retrieval::offer(conn, &run.id).await?,
                    session: load_session(conn, &session_id).await?,
                    run,
                });
            }
            Ok(live)
        }))
        .await
    }

    async fn allows_question(&self, run: &str) -> Result<bool, DomainError> {
        let run = run.to_owned();
        self.read(move |db| {
            Box::pin(async move {
                Ok(db
                    .one(
                        "SELECT delivery='pending' AND NOT final_only FROM runs WHERE id=$1",
                        params![run],
                        |r| r.get::<_, Option<bool>>(0),
                    )
                    .await?
                    .unwrap_or(false))
            })
        })
        .await
    }

    async fn run_target(&self, run: &str) -> Result<meepo_server_domain::PostTarget, DomainError> {
        let run = run.to_owned();
        self.read(move |db| Box::pin(async move { turn_target(db, &run).await }))
            .await
    }

    async fn run_events_after(
        &self,
        run_id: &str,
        after_seq: u64,
    ) -> Result<Vec<StoredEvent>, DomainError> {
        let run_id = run_id.to_owned();
        self.read(move |conn| {
            Box::pin(async move {
                let statement = conn.statement(
                    "SELECT seq, event, created_at FROM run_events \
                 WHERE run_id = $1 AND seq > $2 ORDER BY seq",
                );
                let rows = statement
                    .map(params![run_id, int(after_seq)], |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, i64>(2)?,
                        ))
                    })
                    .await?
                    .collect::<crate::db::Result<Vec<_>>>()?;
                rows.into_iter()
                    .map(|(seq, event, created_at)| {
                        Ok(StoredEvent {
                            run_id: run_id.clone(),
                            seq: uint(seq),
                            event: serde_json::from_str(&event)?,
                            created_at,
                        })
                    })
                    .collect()
            })
        })
        .await
    }

    async fn share_card_updates(
        &self,
        channel_id: &str,
        now: i64,
    ) -> Result<Vec<ShareCardUpdate>, DomainError> {
        let channel_id = channel_id.to_owned();
        self.read(move |conn| {
            Box::pin(async move {
                // Settlement can race a very fast click. Derive the desired state from
                // the committed offer, regardless of which transaction finished first.
                // An absent retry is a first attempt. A null next time ends retries.
                let statement = conn.statement(
                    "SELECT c.run_id, c.state, a.used<>0
                 FROM run_cards c JOIN search_authority a ON a.subject_id=c.run_id
                 JOIN runs r ON r.id=c.run_id
                 JOIN im_people p ON p.id=a.person_id AND p.channel_id=c.channel_id
                 WHERE c.channel_id=$1 AND c.settled = TRUE AND c.state @> '{\"offerShare\":true}'
                   AND jsonb_typeof(c.state #> '{shareRetry,nextAt}') IS DISTINCT FROM 'null'
                   AND (c.state #>> '{replied}')::boolean AND (c.state #>> '{cardId}') IS NOT NULL
                   AND a.mode='offer' AND r.status='completed'
                   AND (a.used=1 OR r.completed_at<=$2)
                   AND (jsonb_typeof(c.state #> '{shareRetry}') IS NULL
                        OR (c.state #>> '{shareRetry,nextAt}')::bigint<=$3)
                 ORDER BY c.updated_at LIMIT 16",
                );
                let rows = statement
                    .map(
                        params![
                            channel_id,
                            now.saturating_sub(crate::retrieval::SHARE_WINDOW_MS),
                            now
                        ],
                        |r| {
                            Ok((
                                r.get::<_, String>(0)?,
                                r.get::<_, String>(1)?,
                                r.get::<_, bool>(2)?,
                            ))
                        },
                    )
                    .await?;
                rows.map(|row| {
                    let (run_id, state, confirmed) = row?;
                    Ok(ShareCardUpdate {
                        card: CardRecord {
                            run_id,
                            channel_id: channel_id.clone(),
                            settled: true,
                            state: serde_json::from_str(&state)?,
                        },
                        confirmed,
                    })
                })
                .collect()
            })
        })
        .await
    }

    async fn quoted_plan(&self, session: &str, card: &str) -> Result<Option<String>, DomainError> {
        let (session, card) = (session.to_owned(), card.to_owned());
        self.read(move |db| Box::pin(async move { Ok(db.one(
            "SELECT (c.state #>> '{details,plan}') FROM run_cards c JOIN runs r ON r.id=c.run_id
             WHERE r.session_id=$1 AND c.settled = TRUE AND r.delivery='delivered' AND jsonb_typeof(c.state #> '{details,plan}')='string'
             AND EXISTS(SELECT 1 FROM jsonb_array_elements_text(c.state #> '{details,pages}') p WHERE p.value=$2)",
             params![session,card],|r|r.get(0)).await.optional()?) })).await
    }

    async fn load_card(&self, run_id: &str) -> Result<Option<CardRecord>, DomainError> {
        let run_id = run_id.to_owned();
        self.read(move |conn| {
            Box::pin(async move {
                let row = conn
                    .one(
                        "SELECT channel_id, settled, state FROM run_cards WHERE run_id = $1",
                        params![&run_id],
                        |row| {
                            Ok((
                                row.get::<_, String>(0)?,
                                row.get::<_, bool>(1)?,
                                row.get::<_, String>(2)?,
                            ))
                        },
                    )
                    .await
                    .optional()?;
                row.map(|(channel_id, settled, state)| {
                    Ok(CardRecord {
                        run_id: run_id.clone(),
                        channel_id,
                        settled,
                        state: serde_json::from_str::<Value>(&state)?,
                    })
                })
                .transpose()
            })
        })
        .await
    }

    async fn save_card(&self, record: CardRecord, now: i64) -> Result<(), DomainError> {
        self.write(move |tx| Box::pin(async move {
            let reason = record.state["deliveryError"].as_str();
            let delivery = if !record.settled {
                "pending"
            } else if reason.is_some() {
                "failed"
            } else if record.state["replied"] == true {
                "delivered"
            } else {
                "silent"
            };
            if delivery == "delivered" {
                crate::retrieval::delivered(tx, &record, now).await?;
            }
            tx.execute(
                "UPDATE runs SET delivery=$2,delivery_error=$3 WHERE id=$1",
                params![record.run_id, delivery, reason],
            ).await?;
            tx.execute(
                "INSERT INTO run_cards (run_id, channel_id, settled, state, updated_at)
                 VALUES ($1, $2, $3, $4::jsonb, $5)
                 ON CONFLICT(run_id) DO UPDATE SET settled = $3, state = $4::jsonb, updated_at = $5",
                params![
                    record.run_id,
                    record.channel_id,
                    record.settled,
                    record.state.to_string(),
                    now
                ],
            ).await?;
            Ok(())
        }))
        .await
    }
}

async fn is_processed(
    conn: &Connection,
    channel_id: &str,
    message_id: &str,
) -> Result<bool, StoreError> {
    let found: Option<i64> = conn
        .one(
            "SELECT 1 FROM processed_messages WHERE channel_id = $1 AND message_id = $2",
            params![channel_id, message_id],
            |row| row.get(0),
        )
        .await
        .optional()?;
    Ok(found.is_some())
}

async fn insert_history(
    db: &Connection,
    session_id: &str,
    entry: HistoryEntry,
    now: i64,
) -> Result<Option<SessionEvent>, StoreError> {
    let known: Option<i64> = db
        .one(
            "SELECT 1 FROM session_events WHERE session_id = $1 AND external_id = $2",
            params![session_id, entry.external_id],
            |row| row.get(0),
        )
        .await
        .optional()?;
    if known.is_some() {
        return Ok(None);
    }
    let event =
        append_session_event(db, session_id, &entry.kind, &entry.payload, None, now).await?;
    db.execute(
        "UPDATE session_events SET external_id = $3, history_only = TRUE \
                     WHERE session_id = $1 AND seq = $2",
        params![session_id, int(event.seq), entry.external_id],
    )
    .await?;
    Ok(Some(event))
}

async fn muted(db: &Connection, id: &str) -> Result<bool, StoreError> {
    Ok(db
        .one(
            "SELECT muted FROM sessions WHERE id=$1 AND kind='thread' AND closed_at IS NULL",
            params![id],
            |row| row.get(0),
        )
        .await
        .optional()?
        .unwrap_or(false))
}

async fn control_session(
    db: &Connection,
    id: &str,
    mid: &str,
    now: i64,
) -> Result<Option<Session>, StoreError> {
    let s = load_session(db, id).await?;
    let channel = s.channel_id.as_deref().unwrap_or_default();
    let route = crate::channel::load_channel(db, channel).await?;
    let allowed =
        if s.kind == SessionKind::Thread || s.thread_id == meepo_server_domain::GROUP_MAIN_SUB_ID {
            route.bound_chat_ids.contains(&s.chat_id)
        } else {
            route.allowed_open_ids.is_empty() || route.allowed_open_ids.contains(&s.thread_id)
        };
    if !allowed
        || s.space_id != route.space_id
        || s.status == meepo_core::SessionStatus::Closed
        || !inbox::admissible(db, channel, mid, now).await?
        || !record_processed(db, channel, mid, now).await?
    {
        return Ok(None);
    }
    Ok(Some(s))
}

/// Returns false if this channel already handled the message.
async fn record_processed(
    conn: &Connection,
    channel_id: &str,
    message_id: &str,
    now: i64,
) -> Result<bool, StoreError> {
    let inserted = conn
        .execute(
            "INSERT INTO processed_messages (channel_id, message_id, created_at)
         VALUES ($1, $2, $3) ON CONFLICT DO NOTHING",
            params![channel_id, message_id, now],
        )
        .await?;
    Ok(inserted == 1)
}

async fn open_window_session(
    conn: &Connection,
    key: &[String; 4],
) -> Result<Option<Session>, StoreError> {
    Ok(conn
        .one(
            &format!(
                "SELECT {SESSION_COLUMNS} FROM sessions WHERE space_id = $1 AND channel_id = $2 \
                 AND chat_id = $3 AND thread_id = $4 AND closed_at IS NULL"
            ),
            params![key[0], key[1], key[2], key[3]],
            session_from_row,
        )
        .await
        .optional()?)
}
