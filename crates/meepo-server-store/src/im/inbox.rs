//! Order and fences are stored alongside the receipt, so a delayed parser cannot
//! enqueue an earlier message after a stop or reset.
use super::*;
use crate::session::end_run;

pub(super) fn pending(
    db: &Connection,
    channel: &str,
    now: i64,
) -> Result<Vec<InboxEntry>, StoreError> {
    let mut stmt = db.prepare(
        "SELECT message_id,window,urgent,event,received_at,sent_at,expires_at,attempts FROM inbound_inbox i
    WHERE channel_id=?1 AND event IS NOT NULL AND (next_at<=?2 OR expires_at<=?2)
    AND NOT EXISTS(SELECT 1 FROM inbound_inbox p WHERE p.channel_id=i.channel_id AND p.window=i.window
        AND p.event IS NOT NULL AND p.urgent=i.urgent AND p.seq<i.seq)
    ORDER BY urgent DESC,seq LIMIT 32")?;
    let rows = stmt.query_map(params![channel, now], |r| {
        Ok(InboxEntry {
            id: r.get(0)?,
            window: r.get(1)?,
            urgent: r.get(2)?,
            body: serde_json::from_str(&r.get::<_, String>(3)?).unwrap_or(Value::Null),
            received_at: r.get(4)?,
            sent_at: r.get(5)?,
            expires_at: r.get(6)?,
            attempts: r.get(7)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub(super) fn finish(
    db: &Connection,
    channel: &str,
    id: &str,
    result: Receipt,
) -> Result<(), StoreError> {
    let (outcome, reason, next) = match result {
        Receipt::Handled => ("handled", None, 0),
        Receipt::Failed(reason) => ("failed", Some(reason), 0),
        Receipt::Retry(reason, next) => ("pending", Some(reason), next),
    };
    db.execute(
        "UPDATE inbound_inbox SET attempts=attempts+1,outcome=?3,reason=?4,next_at=?5,
        event=CASE WHEN ?3='pending' THEN event END WHERE channel_id=?1 AND message_id=?2 AND event IS NOT NULL",
        params![channel,id,outcome,reason,next],
    )?;
    Ok(())
}

pub(super) fn admissible(
    db: &Connection,
    channel: &str,
    id: &str,
    now: i64,
) -> Result<bool, StoreError> {
    let permitted = db
        .query_row(
            "SELECT i.event IS NOT NULL AND i.expires_at>?3 AND
         (f.seq IS NULL OR (i.sent_at,i.seq)>(f.sent_at,f.seq))
         FROM inbound_inbox i LEFT JOIN window_fences f USING(channel_id,window)
         WHERE i.channel_id=?1 AND i.message_id=?2",
            params![channel, id, now],
            |r| r.get(0),
        )
        .optional()?;
    // Synthetic inputs produced by the server have no platform receipt.
    Ok(permitted.unwrap_or(true))
}

pub(super) fn advance(
    db: &Connection,
    channel: &str,
    key: &str,
    id: Option<&str>,
    now: i64,
) -> Result<bool, StoreError> {
    let (time, seq) = if let Some(id) = id {
        db.query_row(
            "SELECT sent_at,seq FROM inbound_inbox WHERE channel_id=?1 AND message_id=?2",
            params![channel, id],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
        )
        .optional()?
        .unwrap_or((now, 0))
    } else {
        db.query_row(
            "SELECT max(?3,coalesce(max(sent_at),0)),coalesce(max(seq),0)
             FROM inbound_inbox WHERE channel_id=?1 AND window=?2",
            params![channel, key, now],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?
    };
    // A late control must not affect a newer interaction.
    if db.query_row(
        "SELECT EXISTS(SELECT 1 FROM inbound_inbox WHERE channel_id=?1 AND window=?2
         AND outcome='handled' AND (sent_at,seq)>(?3,?4))",
        params![channel, key, time, seq],
        |r| r.get::<_, bool>(0),
    )? {
        return Ok(false);
    }
    let changed = db.execute(
        "INSERT INTO window_fences VALUES (?1,?2,?3,?4) ON CONFLICT(channel_id,window)
         DO UPDATE SET sent_at=excluded.sent_at,seq=excluded.seq WHERE (sent_at,seq)<=(excluded.sent_at,excluded.seq)",
        params![channel,key,time,seq],
    )?;
    if changed == 0 {
        return Ok(false);
    }
    db.execute(
        "UPDATE inbound_inbox SET outcome='cancelled',event=NULL WHERE channel_id=?1 AND window=?2
         AND event IS NOT NULL AND (sent_at,seq)<=(?3,?4) AND message_id IS NOT ?5",
        params![channel, key, time, seq, id],
    )?;
    Ok(true)
}

pub(super) fn stop(
    db: &Connection,
    request: WindowStop,
    now: i64,
) -> Result<Option<(usize, Fallout)>, StoreError> {
    let WindowStop {
        channel,
        chat,
        thread,
        operator,
        expected_run,
        message_id,
    } = request;
    let config = crate::channel::load_channel(db, &channel)?;
    let session = open_window_session(
        db,
        &[
            config.space_id,
            channel.clone(),
            chat.clone(),
            thread.clone(),
        ],
    )?;
    let private = session.as_ref().map_or(thread == operator, |s| {
        s.kind == meepo_core::SessionKind::Main && thread != "_group"
    });
    let allowed = if private {
        thread == operator
            && (config.allowed_open_ids.is_empty() || config.allowed_open_ids.contains(&operator))
    } else {
        config.bound_chat_ids.contains(&chat)
    };
    if !allowed {
        return Err(DomainError::Unauthorized("Window access denied".into()).into());
    }
    let session_id = session.map(|s| s.id);
    let mut stmt = db.prepare(&format!(
        "SELECT {RUN_COLUMNS} FROM runs WHERE session_id=?1 AND
        (status IN ('running','dispatched') OR (status='queued' AND (manual_compact OR EXISTS(SELECT 1 FROM access_origins o WHERE o.subject=runs.id AND o.resumed) OR EXISTS(SELECT 1 FROM session_events e
          WHERE e.run_id=runs.id AND e.type='user_message')))) ORDER BY manual_compact DESC,rowid"))?;
    let runs = stmt
        .query_map([&session_id], run_from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    // Only the held run or, with no holder, the first item in dispatch order owns the button.
    if let Some(expected) = expected_run
        && runs
            .iter()
            .find(|r| r.status.is_held())
            .or_else(|| runs.first())
            .is_none_or(|r| r.id != expected)
    {
        return Ok(None);
    }
    if let Some(id) = &message_id
        && (!admissible(db, &channel, id, now)? || !record_processed(db, &channel, id, now)?)
    {
        return Ok(None);
    }
    let key = window_key(&chat, &thread);
    if !advance(db, &channel, &key, message_id.as_deref(), now)? {
        return Ok(None);
    }
    db.execute(
        "DELETE FROM access_pending WHERE run IN (SELECT id FROM runs WHERE session_id=?)",
        [session_id],
    )?;
    let mut fallout = Fallout::default();
    for run in &runs {
        fallout.interrupted.extend(end_run(
            db,
            run,
            "aborted",
            "Stopped in this conversation",
            now,
        )?);
    }
    Ok(Some((runs.len(), fallout)))
}
