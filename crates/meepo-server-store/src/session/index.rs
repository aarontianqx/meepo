//! Opening labels are materialized once. A space-scoped change cursor is
//! independent of the activity sort order, including ties and moves between tabs.
use super::*;

pub(crate) fn preview(
    db: &Connection,
    id: &str,
    kind: &str,
    payload: &Value,
) -> Result<(), StoreError> {
    let content = payload["content"].as_str().unwrap_or_default();
    let (author, body) = match kind {
        "user_message" => (payload["author"].as_str(), content),
        "system_note" => match content
            .strip_prefix(CONSOLE_NOTE_PREFIX)
            .and_then(|t| t.split_once("]\n"))
        {
            Some((author, body)) => (Some(author), body),
            None => return Ok(()),
        },
        _ => return Ok(()),
    };
    db.execute(
        "UPDATE sessions SET preview_kind=?2,title=?3,chat_label=?4,author=?5 WHERE id=?1
     AND (preview_kind IS NULL OR (preview_kind='system_note' AND ?2='user_message'))",
        params![
            id,
            kind,
            title_of(body),
            payload["chatLabel"].as_str(),
            author
        ],
    )?;
    Ok(())
}

pub(crate) fn seed(db: &Connection) -> Result<(), StoreError> {
    let mut stmt = db.prepare(
        "SELECT session_id,type,payload FROM session_events e WHERE type IN ('user_message','system_note')
      AND seq=(SELECT min(seq) FROM session_events WHERE session_id=e.session_id AND type=e.type)")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        preview(
            db,
            &row.get::<_, String>(0)?,
            &row.get::<_, String>(1)?,
            &serde_json::from_str(&row.get::<_, String>(2)?)?,
        )?;
    }
    Ok(())
}

pub(super) fn items(
    db: &Connection,
    condition: &str,
    params: impl rusqlite::Params,
) -> Result<Vec<SessionItem>, StoreError> {
    let mut stmt = db.prepare(&format!(
        "SELECT {SESSION_COLUMNS},title,chat_label,author,revision,
        (SELECT count(*) FROM runs WHERE session_id=sessions.id AND status='queued'),
        (SELECT count(*) FROM runs WHERE session_id=sessions.id AND status IN ('running','dispatched')),
        (SELECT count(*) FROM schedules WHERE (owner_session_id=sessions.id OR session_id=sessions.id) AND status='active')
        FROM sessions WHERE {condition}"))?;
    Ok(stmt
        .query_map(params, |r| {
            Ok(SessionItem {
                session: session_from_row(r)?,
                title: r.get(12)?,
                chat_label: r.get(13)?,
                author: r.get(14)?,
                revision: r.get(15)?,
                queued: r.get(16)?,
                held: r.get(17)?,
                schedules: r.get(18)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
}

pub(super) fn list(
    db: &Connection,
    id: &str,
    filter: SessionFilter,
) -> Result<SessionPage, StoreError> {
    let (open, closed, revision) = db.query_row(
        "SELECT count(*) FILTER(WHERE closed_at IS NULL),
                count(closed_at),coalesce(max(revision),0)
         FROM sessions WHERE space_id=?1",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let needle = filter.search.unwrap_or_default().trim().to_lowercase();
    let source = filter.source.as_deref().unwrap_or("all");
    if !matches!(source, "all" | "private" | "group" | "thread" | "console")
        || filter.before.is_some() != filter.after_id.is_some()
        || needle.len() > 1024
    {
        return Err(DomainError::Validation("Invalid session filter or cursor".into()).into());
    }
    let mut items = items(
        db,
        "space_id=?1 AND (closed_at IS NOT NULL)=?2
        AND (?3 IS NULL OR last_active_at<?3 OR (last_active_at=?3 AND id>?4))
        AND (?5='all' OR ?5=CASE WHEN chat_id LIKE 'console:%' THEN 'console' WHEN kind='thread' THEN 'thread'
            WHEN thread_id='_group' THEN 'group' ELSE 'private' END)
        AND (?6='' OR instr(lower(coalesce(title,'Conversation without messages')||' '||
            CASE WHEN chat_id LIKE 'console:%' THEN 'Console · '||substr(chat_id,9)
            WHEN kind='thread' THEN coalesce('Thread · '||chat_label,'Thread')
            WHEN thread_id='_group' THEN coalesce('Group · '||chat_label,'Group chat')
            ELSE coalesce('Private chat · '||author,'Private chat') END ||' '||coalesce(author,'')),?6)>0)
        ORDER BY last_active_at DESC,id LIMIT 51",params![id,filter.closed,filter.before,filter.after_id,source,needle])?;
    let more = items.len() > 50;
    items.truncate(50);
    Ok(SessionPage {
        items,
        open,
        closed,
        revision,
        more,
    })
}

pub(super) fn overview(
    db: &Connection,
    id: &str,
    model_ready: bool,
) -> Result<SpaceOverview, StoreError> {
    let recent = items(
        db,
        "space_id=? AND closed_at IS NULL ORDER BY last_active_at DESC,id LIMIT 5",
        [id],
    )?;
    let (open,active,main_sessions) = db.query_row(
        "SELECT count(*),
                count(*) FILTER(WHERE EXISTS(SELECT 1 FROM runs r WHERE r.session_id=sessions.id AND status IN ('queued','dispatched','running'))),
                count(*) FILTER(WHERE kind='main')
         FROM sessions WHERE space_id=? AND closed_at IS NULL",
        [id],
        |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?)),
    )?;
    let (main_held, main_queued) = db.query_row(
        "SELECT count(*) FILTER(WHERE status IN ('running','dispatched')),
                count(*) FILTER(WHERE status='queued')
         FROM runs WHERE session_id IN (SELECT id
         FROM sessions WHERE space_id=? AND kind='main' AND closed_at IS NULL)",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let first_success = db.query_row("SELECT first_success FROM spaces WHERE id=?", [id], |r| {
        r.get(0)
    })?;
    let (channels, connected) = db.query_row(
        "SELECT count(*),count(*) FILTER(WHERE connected) FROM channels WHERE space_id=?",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let (pending_inbox,failed_inbox,last_failure,next_retry) = db.query_row(
        "WITH inbox AS (SELECT seq,outcome,reason,next_at FROM inbound_inbox WHERE channel_id IN (SELECT id FROM channels WHERE space_id=?))
        SELECT count(*) FILTER(WHERE outcome='pending'),
                count(*) FILTER(WHERE outcome='failed'),
        (SELECT reason FROM inbox WHERE reason IS NOT NULL ORDER BY seq DESC LIMIT 1),min(next_at) FILTER(WHERE next_at>0) FROM inbox",
        [id],
        |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)),
    )?;
    let (pending_delivery, failed_delivery) = db.query_row(
        "SELECT count(*) FILTER(WHERE delivery='pending' AND completed_at IS NOT NULL),
                count(*) FILTER(WHERE delivery='failed')
         FROM runs WHERE space_id=?",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok(SpaceOverview {
        open,
        active,
        recent,
        first_success,
        model_ready,
        channels,
        connected,
        pending_inbox,
        failed_inbox,
        last_failure,
        next_retry,
        pending_delivery,
        failed_delivery,
        main_sessions,
        main_held,
        main_queued,
    })
}
