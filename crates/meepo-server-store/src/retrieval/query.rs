//! The read pool selects candidates. Only the writer may release the result,
//! after rechecking the lease, current grant and the surviving source rows.
use super::*;
use meepo_core::{Clock, RunStatus};
use meepo_protocol::tool::ToolCallParams;
use meepo_server_domain::check_owner;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const PAGE_BYTES: usize = 16 * 1024;
const TOTAL: usize = 3 * PAGE_BYTES;
const SHORT_SCAN: usize = 2000;
type Position = (i64, i64);

#[derive(Deserialize, Serialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Query {
    #[serde(default)]
    here: bool,
    scope: Option<String>,
    author: Option<String>,
    query: Option<String>,
    session_ref: Option<String>,
    anchor: Option<String>,
    direction: Option<String>,
    since: Option<String>,
    until: Option<String>,
    limit: Option<usize>,
    cursor: Option<String>,
}
#[derive(Serialize, Deserialize)]
struct Cursor {
    operation: String,
    query: String,
    upper: i64,
    position: Position,
}
struct Hit {
    id: i64,
    session: String,
    source: String,
    at: i64,
    label: String,
    author: String,
    body: String,
    human: bool,
    recorded: bool,
    kind: String,
    scope: String,
}
impl Hit {
    fn position(&self) -> Position {
        (self.at, self.id)
    }
}
pub(crate) struct Page {
    rows: Vec<Hit>,
    upper: i64,
    key: String,
    name: String,
    more: bool,
    forward: bool,
    term: String,
    anchor: Option<Position>,
}

fn invalid(reason: &str) -> StoreError {
    DomainError::Validation(reason.into()).into()
}
fn denied() -> StoreError {
    DomainError::Unauthorized("Retrieval permission unavailable or changed".into()).into()
}
fn timestamp(s: Option<&str>, fallback: i64) -> Result<i64> {
    s.map_or(Ok(fallback), |s| {
        s.parse::<jiff::Timestamp>()
            .map(|t| t.as_millisecond())
            .map_err(|_| invalid("Expected RFC 3339 timestamp with time zone"))
    })
}
fn resolve(db: &Connection, run: &str, kind: &str, id: &str) -> Result<String> {
    db.query_row(
        "SELECT value FROM search_refs WHERE id=? AND run=? AND kind=?",
        params![id, run, kind],
        |r| r.get(0),
    )
    .optional()?
    .ok_or_else(|| invalid("Unknown or expired reference. Search again."))
}
fn register(db: &Connection, run: &str, kind: &str, value: &str) -> Result<String> {
    db.execute(
        "INSERT OR IGNORE INTO search_refs VALUES(?,?,?,?)",
        params![new_id("ref"), run, kind, value],
    )?;
    Ok(db.query_row(
        "SELECT id FROM search_refs WHERE run=? AND kind=? AND value=?",
        params![run, kind, value],
        |r| r.get(0),
    )?)
}
fn authorize(db: &Connection, worker: &str, p: &ToolCallParams, now: i64) -> Result<Authority> {
    let run = crate::rows::load_run(db, &p.run_id)?;
    check_owner(&run, worker, p.dispatch_epoch, now)?;
    if run.status != RunStatus::Running {
        return Err(denied());
    }
    let a = Authority::load(db, &run.id)?.ok_or_else(denied)?;
    if a.space != run.space_id || matches!(a.mode.as_str(), "offer" | "unknown") || !a.valid(db)? {
        return Err(denied());
    }
    Ok(a)
}

pub(crate) fn select(db: &Connection, worker: &str, p: &ToolCallParams, now: i64) -> Result<Page> {
    let a = authorize(db, worker, p, now)?;
    let run = &p.run_id;
    let mut q: Query = serde_json::from_value(p.args.clone())
        .map_err(|_| invalid("Invalid retrieval arguments"))?;
    let list = p.name == "session_list";
    let read = p.name == "session_read";
    let search = p.name == "session_search";
    let term = q.query.as_deref().unwrap_or_default().trim().to_owned();
    let limit = q.limit.unwrap_or(if search {
        5
    } else if list {
        10
    } else {
        8
    });
    let since = timestamp(q.since.as_deref(), i64::MIN)?;
    let until = timestamp(q.until.as_deref(), i64::MAX)?;
    if !(read || list || search)
        || since >= until
        || limit == 0
        || limit > if search { 10 } else { 20 }
        || q.author.as_deref().is_some_and(|s| s != "self")
        || (search && (term.is_empty() || term.chars().count() > 200 || term.contains('\0')))
        || (!search && q.query.is_some())
        || (!read && (q.direction.is_some() || q.anchor.is_some()))
        || (read && q.session_ref.is_none() && !q.here)
        || (q.here && (q.session_ref.is_some() || list || q.scope.is_some() || a.mode == "share"))
        || (list && q.session_ref.is_some())
    {
        return Err(invalid("Invalid retrieval parameters or range"));
    }
    let cursor = q.cursor.take();
    // Private publication queries must not be retained in cursor records.
    let key = format!("{:x}", Sha256::digest(serde_json::to_vec(&q)?));
    let (upper, position) = if let Some(id) = cursor {
        let c: Cursor = serde_json::from_str(&resolve(db, run, "cursor", &id)?)?;
        if c.operation != p.name || c.query != key {
            return Err(invalid("Cursor belongs to a different query"));
        }
        (c.upper, Some(c.position))
    } else {
        (
            db.query_row(
                "SELECT coalesce(max(id),0) FROM visible_messages",
                [],
                |r| r.get(0),
            )?,
            None,
        )
    };
    let (session, ref_scope) = match &q.session_ref {
        None if q.here => (
            Some(
                crate::rows::load_run(db, run)?
                    .session_id
                    .ok_or_else(denied)?,
            ),
            (a.mode == "dm").then(|| "private".into()),
        ),
        None => (None, None),
        Some(id) => {
            let (s, scope, source): (String, String, String) =
                serde_json::from_str(&resolve(db, run, "session", id)?)?;
            let active: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM visible_messages WHERE session=? AND source=?)",
                params![s, source],
                |r| r.get(0),
            )?;
            if !active {
                return Err(invalid("Unknown or expired reference. Search again."));
            }
            (Some(s), Some(scope))
        }
    };
    let scopes = a.scopes(db)?;
    let scope = q
        .scope
        .as_deref()
        .or(ref_scope.as_deref())
        .or(scopes.first().copied())
        .ok_or_else(denied)?;
    if !scopes.contains(&scope) {
        return Err(denied());
    }
    let scope_clause = match scope {
        "private" => {
            "v.recipient=?3 AND b.chat='' AND b.channel_id=(SELECT channel_id FROM im_people WHERE id=?3)"
        }
        "current" if q.here => "v.recipient IS NULL AND b.chat<>'' AND b.id=?2",
        "space" if q.here => "v.recipient IS NULL AND b.chat<>''",
        "space" => {
            "v.recipient IS NULL AND b.chat<>'' AND v.local_only=0 AND v.session IS NOT (SELECT session_id FROM runs WHERE id=?6)"
        }
        "current" => {
            "v.recipient IS NULL AND b.chat<>'' AND b.id=?2 AND v.local_only=0 AND v.session IS NOT (SELECT session_id FROM runs WHERE id=?6)"
        }
        _ => return Err(denied()),
    };
    if q.author.is_some() && a.person.is_none() && a.member.is_none() {
        return Err(denied());
    }
    let dir = q.direction.as_deref().unwrap_or(if q.anchor.is_some() {
        "around"
    } else {
        "before"
    });
    if !matches!(dir, "after" | "before" | "around") || (dir == "around" && q.anchor.is_none()) {
        return Err(invalid("Expected before, after or around a hit"));
    }
    let anchor = if let Some(hit) = q.anchor {
        let (sid, at, id): (String, i64, i64) =
            serde_json::from_str(&resolve(db, run, "hit", &hit)?)?;
        if Some(sid) != session {
            return Err(invalid("Mismatched anchor"));
        }
        Some((at, id))
    } else {
        None
    };
    let short = search && term.chars().count() < 3;
    let predicate = if !search {
        ""
    } else if short {
        " AND instr(lower(body),lower(?11))>0"
    } else {
        " AND id IN (SELECT rowid FROM visible_fts WHERE visible_fts MATCH ?11)"
    };
    let literal = if short {
        term.clone()
    } else {
        format!("\"{}\"", term.replace('"', "\"\""))
    };
    let visible=format!("SELECT v.id,v.at,v.session,v.label,v.author,v.body,v.speaker IS NOT NULL AS human,v.recorded,s.kind,v.source
        FROM visible_messages v JOIN sessions s ON s.id=v.session JOIN search_sources b ON b.id=v.source
        JOIN channels c ON c.id=b.channel_id
        WHERE s.space_id=?1 AND c.space_id=?1 AND s.closed_at IS NULL AND ({scope_clause})
        AND (?4=0 OR (v.speaker IS NOT NULL AND (v.speaker=?3 OR v.speaker IN
          (SELECT p.id FROM im_people p JOIN channels k ON k.id=p.channel_id WHERE k.space_id=?1 AND p.member=?5))))
        AND v.id<=?7 AND v.at>=?8 AND v.at<?9 AND (?10 IS NULL OR v.session=?10)");
    let values = params![
        a.space,
        a.source,
        a.person,
        q.author.is_some(),
        a.member,
        run,
        upper,
        since,
        until,
        session,
        literal
    ];
    if short {
        let n: i64 = db.query_row(
            &format!("SELECT count(*) FROM ({visible} LIMIT {})", SHORT_SCAN + 1),
            &values[..10],
            |r| r.get(0),
        )?;
        if n > SHORT_SCAN as i64 {
            return Err(invalid(
                "Short query exceeds 2000 candidates. Narrow the time range or session.",
            ));
        }
    }
    let base = if list {
        format!(
            "SELECT *,row_number() OVER (PARTITION BY session ORDER BY at DESC,id DESC) AS rank FROM ({visible})"
        )
    } else {
        visible
    };
    let fetch = |pos: Option<Position>, forward: bool, count: usize| -> Result<Vec<Hit>> {
        let order = if forward { "ASC" } else { "DESC" };
        let op = if forward { ">" } else { "<" };
        let boundary = pos
            .map(|(at, id)| format!(" AND (at,id){op}({at},{id})"))
            .unwrap_or_default();
        let rank = if list { " AND rank=1" } else { "" };
        let sql = format!(
            "SELECT * FROM ({base}) WHERE 1{predicate}{rank}{boundary} ORDER BY at {order},id {order} LIMIT {count}"
        );
        let mut stmt = db.prepare(&sql)?;
        let hits = stmt.query_map(&values[..if search { 11 } else { 10 }], |r| {
            Ok(Hit {
                id: r.get(0)?,
                at: r.get(1)?,
                session: r.get(2)?,
                label: r.get(3)?,
                author: r.get(4)?,
                body: r.get(5)?,
                human: r.get(6)?,
                recorded: r.get(7)?,
                kind: r.get(8)?,
                source: r.get(9)?,
                scope: scope.into(),
            })
        })?;
        Ok(hits.collect::<rusqlite::Result<_>>()?)
    };
    let forward = dir == "after";
    let mut rows = if dir == "around" && position.is_none() {
        let Some((at, id)) = anchor else {
            return Err(invalid("Missing anchor"));
        };
        let mut later = fetch(anchor, true, (limit - 1) / 2)?;
        later.reverse();
        let mut rest = fetch(Some((at, id + 1)), false, limit + 1 - later.len())?;
        if rest.first().map(Hit::position) != anchor {
            return Err(invalid("Anchor not visible for this query"));
        }
        later.append(&mut rest);
        later
    } else {
        fetch(position.or(anchor), forward, limit + 1)?
    };
    let more = rows.len() > limit;
    rows.truncate(limit);
    Ok(Page {
        rows,
        more,
        upper,
        key,
        name: p.name.clone(),
        forward,
        term,
        anchor: anchor.filter(|_| dir == "around" && position.is_none()),
    })
}

pub(crate) fn target(
    db: &Connection,
    worker: &str,
    p: &ToolCallParams,
    now: i64,
) -> Result<Option<meepo_protocol::tool::HistoryTarget>> {
    if super::isolated(db, &p.run_id)? {
        return Err(denied());
    }
    let page = select(db, worker, p, now)?;
    let row = page.rows.first().ok_or_else(denied)?;
    let epoch: Option<u64> = db.query_row(
        "SELECT workspace_epoch FROM sessions WHERE id=? AND bound_worker_id=? AND closed_at IS NULL",
        params![row.session,worker], |r|r.get::<_,i64>(0).map(|n|n as u64)
    ).optional()?;
    Ok(
        epoch.map(|workspace_epoch| meepo_protocol::tool::HistoryTarget {
            session_id: row.session.clone(),
            workspace_epoch,
        }),
    )
}

fn excerpt(body: &str, term: &str, limit: usize) -> (String, bool) {
    let start = if term.is_empty() {
        0
    } else {
        let index = body
            .to_ascii_lowercase()
            .find(&term.to_ascii_lowercase())
            .unwrap_or_default();
        let spare = limit.saturating_sub(term.chars().count()) / 2;
        body[..index].chars().count().saturating_sub(spare)
    };
    let value: String = body.chars().skip(start).take(limit).collect();
    let cut = value.len() != body.len();
    (value, cut)
}

pub(crate) fn release(
    db: &Connection,
    worker: &str,
    p: &ToolCallParams,
    clock: &dyn Clock,
    mut page: Page,
) -> Result<Value> {
    authorize(db, worker, p, clock.now_ms())?;
    let run = &p.run_id;
    let used: i64 = db.query_row(
        "SELECT used FROM search_authority WHERE subject=?",
        [run],
        |r| r.get(0),
    )?;
    let capacity = PAGE_BYTES.min(TOTAL.saturating_sub(used as usize));
    if capacity < 512 {
        return Err(invalid("Run retrieval budget exhausted"));
    }
    let mut items = Vec::new();
    let mut bytes = 350;
    let mut last = None;
    let list = page.name == "session_list";
    let read = page.name == "session_read";
    // Keep a central anchor even when its neighbors are very long.
    if let Some(anchor) = page.anchor {
        while page.rows.first().is_some_and(|h| h.position() != anchor)
            && page.rows.len() > capacity / 1024
        {
            page.rows.remove(0);
        }
    }
    let mut through_anchor = page
        .anchor
        .and_then(|anchor| page.rows.iter().position(|h| h.position() == anchor))
        .map_or(0, |i| i + 1);
    for h in page.rows {
        if !db.query_row(
            "SELECT EXISTS(SELECT 1 FROM visible_messages WHERE id=?)",
            [h.id],
            |r| r.get::<_, bool>(0),
        )? {
            return Err(denied());
        }
        let session = register(
            db,
            run,
            "session",
            &serde_json::to_string(&(&h.session, &h.scope, &h.source))?,
        )?;
        let time =
            jiff::Timestamp::from_millisecond(h.at).map_err(|_| invalid("Invalid message time"))?;
        let mut item = json!({
            "sessionRef":session, "window":h.kind, "chat":excerpt(&h.label,"",80).0,
            "time":time.to_string(), "recordedTime":h.recorded
        });
        let mut count = if list {
            80
        } else if read {
            3000
        } else {
            300
        };
        if !list {
            item["hitRef"] = register(
                db,
                run,
                "hit",
                &serde_json::to_string(&(&h.session, h.at, h.id))?,
            )?
            .into();
            item["role"] = if h.human { "user" } else { "assistant" }.into();
            item["author"] = excerpt(&h.author, "", 64).0.into();
        }
        // Reserve an equal share for every remaining row up to and including
        // the hit. Earlier context can then use whatever space remains.
        let allowance = capacity.saturating_sub(bytes) / through_anchor.max(1);
        let size = loop {
            let (text, cut) = excerpt(&h.body, &page.term, count);
            item[if list { "title" } else { "text" }] = text.into();
            item["excerpt"] = cut.into();
            let size = serde_json::to_vec(&item)?.len() + 1;
            if size <= allowance || count < 32 {
                break size;
            }
            count /= 2;
        };
        if size > allowance {
            if items.is_empty() || through_anchor > 0 {
                return Err(invalid("Run retrieval budget exhausted"));
            }
            page.more = true;
            break;
        }
        through_anchor = through_anchor.saturating_sub(1);
        bytes += size;
        last = Some(h.position());
        items.push(item);
    }
    if read && !page.forward {
        items.reverse()
    }
    let mut output = json!({"items":items,"truncated":page.more,"coverage":"Recorded messages only. History may be incomplete."});
    if page.more
        && let Some(position) = last
    {
        let cursor = Cursor {
            operation: page.name,
            query: page.key,
            upper: page.upper,
            position,
        };
        output["nextCursor"] =
            register(db, run, "cursor", &serde_json::to_string(&cursor)?)?.into();
    }
    let bytes = serde_json::to_vec(&output)?.len();
    if bytes > capacity {
        return Err(invalid("Run retrieval budget exhausted"));
    }
    db.execute(
        "UPDATE search_authority SET used=used+? WHERE subject=?",
        params![bytes as i64, run],
    )?;
    authorize(db, worker, p, clock.now_ms())?;
    Ok(output)
}
