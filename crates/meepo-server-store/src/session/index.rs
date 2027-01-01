//! Opening labels are materialized once. A space-scoped change cursor is
//! independent of the activity sort order, including ties and moves between tabs.
use super::*;

pub(crate) async fn preview(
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
        "UPDATE sessions SET preview_kind=$2,title=$3,chat_label=$4,author=$5 WHERE id=$1
     AND (preview_kind IS NULL OR (preview_kind='system_note' AND $2='user_message'))",
        params![
            id,
            kind,
            title_of(body),
            payload["chatLabel"].as_str(),
            author
        ],
    )
    .await?;
    Ok(())
}

pub(super) async fn items(
    db: &Connection,
    condition: &str,
    params: crate::db::Params<'_>,
) -> Result<Vec<SessionItem>, StoreError> {
    let stmt = db.statement(&format!(
        "SELECT {SESSION_COLUMNS},coalesce((SELECT nullif(w.title,'') FROM windows w WHERE w.id=sessions.window_id),title),chat_label,author,revision,
        (SELECT count(*) FROM runs WHERE session_id=sessions.id AND status='queued'),
        (SELECT count(*) FROM runs WHERE session_id=sessions.id AND status IN ('running','dispatched')),
        (SELECT count(*) FROM schedules WHERE (owner_session_id=sessions.id OR session_id=sessions.id) AND status='active'),window_id,(SELECT window_audience(w) FROM windows w WHERE w.id=sessions.window_id)
        FROM sessions WHERE {condition}"));
    Ok(stmt
        .map(params, |r| {
            Ok(SessionItem {
                session: session_from_row(r)?,
                window_id: r.get(19)?,
                audience: r.get(20)?,
                title: r.get(12)?,
                chat_label: r.get(13)?,
                author: r.get(14)?,
                revision: r.get(15)?,
                queued: r.get(16)?,
                held: r.get(17)?,
                schedules: r.get(18)?,
            })
        })
        .await?
        .collect::<crate::db::Result<_>>()?)
}

pub(super) async fn list(
    db: &Connection,
    viewer: &str,
    id: &str,
    filter: SessionFilter,
) -> Result<SessionPage, StoreError> {
    let (open, closed, revision) = db
        .one(
            "SELECT count(*) FILTER(WHERE closed_at IS NULL),
                count(closed_at),coalesce(max(revision),0)
         FROM sessions WHERE space_id=$1 AND window_visible(window_id,$2)",
            params![id, viewer],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .await?;
    let needle = filter.search.unwrap_or_default().trim().to_lowercase();
    let source = filter.source.as_deref().unwrap_or("all");
    if !matches!(
        source,
        "all" | "private" | "group" | "thread" | "console" | "mine" | "shared" | "automation"
    ) || filter.before.is_some() != filter.after_id.is_some()
        || needle.len() > 1024
    {
        return Err(DomainError::Validation("Invalid session filter or cursor".into()).into());
    }
    let mut items = items(
        db,
        "space_id=$1 AND window_visible(window_id,$7) AND (closed_at IS NOT NULL)=$2
        AND ($3 IS NULL OR last_active_at<$3 OR (last_active_at=$3 AND id>$4))
        AND ($5='all' OR $5=(SELECT CASE window_audience(w) WHEN 'private' THEN 'mine' ELSE window_audience(w) END FROM windows w WHERE w.id=sessions.window_id) OR $5=CASE WHEN channel_id IS NULL THEN 'console' WHEN kind='thread' THEN 'thread'
            WHEN thread_id='_group' THEN 'group' ELSE 'private' END)
        AND ($6='' OR strpos(lower(coalesce((SELECT nullif(w.title,'') FROM windows w WHERE w.id=sessions.window_id),title,'Conversation without messages')||' '||
            CASE WHEN channel_id IS NULL THEN 'Internal'
            WHEN kind='thread' THEN coalesce('Thread · '||chat_label,'Thread')
            WHEN thread_id='_group' THEN coalesce('Group · '||chat_label,'Group chat')
            ELSE coalesce('Private chat · '||author,'Private chat') END ||' '||coalesce(author,'')),$6)>0)
        ORDER BY last_active_at DESC,id LIMIT 51",params![id,filter.closed,filter.before,filter.after_id,source,needle,viewer]).await?;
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

pub(super) async fn overview(
    db: &Connection,
    viewer: &str,
    id: &str,
    model_ready: bool,
) -> Result<SpaceOverview, StoreError> {
    let recent = items(
        db,
        "space_id=$1 AND window_visible(window_id,$2) AND closed_at IS NULL ORDER BY last_active_at DESC,id LIMIT 5",params![id,viewer],
    )
    .await?;
    let (open,active,main_sessions) = db.one(
        "SELECT count(*),
                count(*) FILTER(WHERE EXISTS(SELECT 1 FROM runs r WHERE r.session_id=sessions.id AND status IN ('queued','dispatched','running'))),
                count(*) FILTER(WHERE kind='main')
         FROM sessions WHERE space_id=$1 AND window_visible(window_id,$2) AND closed_at IS NULL",params![id,viewer],
        |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?)),
    ).await?;
    let (main_held, main_queued) = db
        .one(
            "SELECT count(*) FILTER(WHERE status IN ('running','dispatched')),
                count(*) FILTER(WHERE status='queued')
         FROM runs WHERE session_id IN (SELECT id
         FROM sessions WHERE space_id=$1 AND window_visible(window_id,$2) AND kind='main' AND closed_at IS NULL)",params![id,viewer],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .await?;
    let first_success = db
        .one(
            "SELECT first_success FROM spaces WHERE id=$1",
            params![id],
            |r| r.get(0),
        )
        .await?;
    let (channels, connected) = db
        .one(
            "SELECT count(*),count(*) FILTER(WHERE connected) FROM channels WHERE space_id=$1",
            params![id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .await?;
    let (pending_inbox,failed_inbox,last_failure,next_retry) = db.one(
        "WITH inbox AS (SELECT seq,outcome,reason,next_at FROM inbound_inbox WHERE channel_id IN (SELECT id FROM channels WHERE space_id=$1))
        SELECT count(*) FILTER(WHERE outcome='pending'),
                count(*) FILTER(WHERE outcome='failed'),
        (SELECT reason FROM inbox WHERE reason IS NOT NULL ORDER BY seq DESC LIMIT 1),min(next_at) FILTER(WHERE next_at>0) FROM inbox",
        params![id],
        |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)),
    ).await?;
    let (pending_delivery, failed_delivery) = db
        .one(
            "SELECT count(*) FILTER(WHERE delivery='pending' AND completed_at IS NOT NULL),
                count(*) FILTER(WHERE delivery='failed')
         FROM runs WHERE space_id=$1 AND session_id IN (SELECT id FROM sessions WHERE window_visible(window_id,$2))",params![id,viewer],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .await?;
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
