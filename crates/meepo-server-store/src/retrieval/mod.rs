//! Search authority follows the authenticated input through scheduling and dispatch.
//! Each row snapshots the maximum scope. Current bindings and membership can only narrow it.
mod query;

use meepo_core::{DomainError, Session, SessionStatus, new_id};
use meepo_server_domain::{CardRecord, ChatMessage, ChatTurn, Initiator, ShareConfirmation, Turn};
use rusqlite::{Connection, OptionalExtension, params};

use crate::{
    error::StoreError,
    rows::{load_session, queue_publication},
};
pub(crate) use query::{release, select, target};
type Result<T> = std::result::Result<T, StoreError>;

#[derive(Default, PartialEq)]
pub(crate) struct Authority {
    space: String,
    source: Option<String>,
    person: Option<String>,
    link: Option<String>,
    member: Option<String>,
    generation: Option<String>,
    service: Option<String>,
    mode: String,
    request: Option<String>,
}

impl Authority {
    pub(crate) fn publication_request(&self) -> Option<&str> {
        self.request.as_deref()
    }

    pub(crate) fn save(&self, db: &Connection, id: &str) -> Result<()> {
        if matches!(self.mode.as_str(), "dm" | "group" | "share" | "offer")
            && let Some(person) = &self.person
        {
            crate::access::origin(db, id, person)?;
        }
        db.execute(
            "INSERT INTO search_authority
             (subject,space,source,person,link,member,generation,service,mode,request)
             VALUES(?,?,?,?,?,?,?,?,?,?)",
            params![
                id,
                self.space,
                self.source,
                self.person,
                self.link,
                self.member,
                self.generation,
                self.service,
                self.mode,
                self.request
            ],
        )?;
        Ok(())
    }
    fn load(db: &Connection, id: &str) -> Result<Option<Self>> {
        let row = db
            .query_row(
                "SELECT space,source,person,link,member,generation,service,mode,request
             FROM search_authority WHERE subject=?",
                [id],
                |r| {
                    Ok(Self {
                        space: r.get(0)?,
                        source: r.get(1)?,
                        person: r.get(2)?,
                        link: r.get(3)?,
                        member: r.get(4)?,
                        generation: r.get(5)?,
                        service: r.get(6)?,
                        mode: r.get(7)?,
                        request: r.get(8)?,
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    fn valid(&self, db: &Connection) -> Result<bool> {
        let sql="SELECT
          (?2 IS NULL OR EXISTS(SELECT 1 FROM search_sources s JOIN channels c ON c.id=s.channel_id
                                 WHERE s.id=?2 AND c.space_id=?1))
          AND (?3 IS NULL OR EXISTS(SELECT 1 FROM im_people WHERE id=?3
                                 AND (?4 IS NULL OR (link=?4 AND member=?5))))
          AND (?5 IS NULL OR EXISTS(SELECT 1 FROM space_members WHERE space_id=?1
                                 AND user_id=?5 AND generation=?6
                                 AND (?3 IS NOT NULL OR role IN ('owner','operator'))))
          AND (?7 IS NULL OR EXISTS(SELECT 1 FROM webhook_tokens WHERE space_id=?1 AND search_grant=?7))";
        Ok(db.query_row(
            sql,
            params![
                self.space,
                self.source,
                self.person,
                self.link,
                self.member,
                self.generation,
                self.service
            ],
            |r| r.get(0),
        )?)
    }
    fn scopes(&self, db: &Connection) -> Result<Vec<&'static str>> {
        if !self.valid(db)? {
            return Ok(vec![]);
        }
        Ok(match self.mode.as_str() {
            "dm" if self.global() => vec!["space", "private"],
            "dm" | "share" => vec!["private"],
            "group" if self.global() => vec!["current", "space"],
            "group" => vec!["current"],
            "background" | "console" if self.global() => vec!["space"],
            "background" if self.source.is_some() && self.person.is_some() => vec!["current"],
            _ => vec![],
        })
    }
    fn global(&self) -> bool {
        self.member.is_some() || self.service.is_some()
    }
}

pub(crate) fn delegate(db: &Connection, space: &str, id: &str, actor: Initiator) -> Result<()> {
    let mut a = Authority {
        space: space.into(),
        mode: "background".into(),
        ..Default::default()
    };
    match actor {
        Initiator::System => return Ok(()),
        Initiator::Run(parent) => return inherit(db, space, &parent, id),
        Initiator::Console(user) => {
            a.mode = "console".into();
            a.generation = db
                .query_row(
                    "SELECT generation FROM space_members
                  WHERE space_id=? AND user_id=? AND role IN ('owner','operator')",
                    params![space, user],
                    |r| r.get(0),
                )
                .optional()?;
            if a.generation.is_none() {
                a.mode = "unknown".into();
            }
            a.member = Some(user);
        }
        Initiator::Webhook(hash) => {
            a.service = db
                .query_row(
                    "SELECT search_grant FROM webhook_tokens WHERE space_id=? AND token_hash=?",
                    params![space, hash],
                    |r| r.get(0),
                )
                .optional()?
                .ok_or_else(|| DomainError::Unauthorized("Webhook credential changed".into()))?;
            if a.service.is_none() {
                return Ok(());
            }
        }
    }
    a.save(db, id)
}

pub(crate) fn inherit(db: &Connection, space: &str, parent: &str, id: &str) -> Result<()> {
    db.execute("INSERT OR IGNORE INTO access_origins(subject,principal,channel,sender) SELECT ?,principal,channel,sender FROM access_origins WHERE subject=?",params![id,parent])?;
    if let Some(mut a) = Authority::load(db, parent)?
        && a.space == space
        && !matches!(a.mode.as_str(), "share" | "offer" | "unknown")
    {
        if a.mode == "dm" && !a.global() {
            return Ok(());
        }
        a.request = None;
        a.mode = "background".into();
        a.save(db, id)?;
    }
    Ok(())
}

/// An authorization continuation completes the same interactive request.
/// Preserve its original scope ceiling and the live membership checks.
pub(crate) fn resume(db: &Connection, parent: &str, id: &str) -> Result<()> {
    let a = Authority::load(db, parent)?
        .filter(|a| matches!(a.mode.as_str(), "dm" | "group"))
        .ok_or_else(|| DomainError::Fenced("Request no longer interactive".into()))?;
    a.save(db, id)?;
    db.execute("UPDATE access_origins SET resumed=1 WHERE subject=?", [id])?;
    Ok(())
}

pub(crate) fn mergeable(db: &Connection, first: &str, next: &str) -> Result<bool> {
    let Some(a) = Authority::load(db, first)? else {
        return Ok(false);
    };
    Ok(a.request.is_none()
        && a.mode != "background"
        && Authority::load(db, next)?.as_ref() == Some(&a))
}

pub(crate) fn isolated(db: &Connection, id: &str) -> Result<bool> {
    Ok(db.query_row(
      "SELECT EXISTS(SELECT 1 FROM search_authority WHERE subject=? AND mode IN ('offer','share'))",
      [id],|r|r.get(0))?)
}

pub(crate) fn access(
    db: &Connection,
    id: &str,
) -> Result<(
    Vec<&'static str>,
    Option<meepo_protocol::dispatch::PrivateShare>,
)> {
    let Some(a) = Authority::load(db, id)? else {
        return Ok((vec![], None));
    };
    use meepo_protocol::dispatch::PrivateShare;
    let share = match a.mode.as_str() {
        "offer" => Some(PrivateShare::Offer),
        "share" => Some(PrivateShare::Answer {
            request: a.request.clone().unwrap_or_default(),
        }),
        _ => None,
    };
    // Never fall through to a regular session runner if a share becomes unavailable.
    Ok((a.scopes(db)?, share))
}

pub(crate) fn offer(db: &Connection, id: &str) -> Result<bool> {
    Ok(Authority::load(db, id)?.is_some_and(|a| a.mode == "offer"))
}

pub(crate) fn unverified(db: &Connection, session: &Session, id: &str, turn: &Turn) -> Result<()> {
    if let Turn::Chat(chat) = turn {
        Authority {
            space: session.space_id.clone(),
            person: Some(chat.author_id.clone()),
            mode: "unknown".into(),
            ..Default::default()
        }
        .save(db, id)?;
    }
    Ok(())
}

/// Passive discussion is searchable only inside the original conversation.
pub(crate) fn passive(
    db: &Connection,
    channel: &str,
    s: &Session,
    message: &ChatMessage,
    now: i64,
) -> Result<()> {
    if let Some(a) = inbound(db, channel, s, message, now)? {
        db.execute(
            "UPDATE visible_messages SET local_only=1 WHERE source=? AND session=? AND external=?",
            params![a.source, s.id, message.message_id],
        )?;
    }
    Ok(())
}

pub(crate) fn inbound(
    db: &Connection,
    channel: &str,
    session: &Session,
    m: &ChatMessage,
    now: i64,
) -> Result<Option<Authority>> {
    let Some(direct) = &m.direct else {
        return Ok(None);
    };
    let chat = if direct.private { "" } else { &session.chat_id };
    if session.channel_id.as_deref() != Some(channel)
        || m.author_id.is_empty()
        || (!direct.private && chat.is_empty())
    {
        return Err(DomainError::Unauthorized("Wrong input window".into()).into());
    }
    let source: String = db
        .query_row(
            "SELECT s.id FROM search_sources s JOIN channels c ON c.id=s.channel_id
          WHERE c.id=? AND c.space_id=? AND c.app_id=? AND s.chat=?",
            params![channel, session.space_id, direct.app_id, chat],
            |r| r.get(0),
        )
        .optional()?
        .ok_or_else(|| DomainError::Unauthorized("Chat binding changed".into()))?;
    db.execute(
        "INSERT INTO im_people(id,channel_id,sender,display_name) VALUES(?,?,?,?)
         ON CONFLICT(channel_id,sender) DO UPDATE SET display_name=excluded.display_name",
        params![new_id("person"), channel, m.author_id, m.author_name],
    )?;
    let mut a = db.query_row(
        "SELECT p.id,p.link,p.member,m.generation FROM im_people p
         LEFT JOIN space_members m ON m.space_id=? AND m.user_id=p.member
         WHERE p.channel_id=? AND p.sender=?",
        params![session.space_id, channel, m.author_id],
        |r| {
            Ok(Authority {
                space: session.space_id.clone(),
                person: r.get(0)?,
                link: r.get(1)?,
                member: r.get(2)?,
                generation: r.get(3)?,
                source: Some(source.clone()),
                ..Default::default()
            })
        },
    )?;
    let text = direct.text.trim();
    if !text.is_empty() {
        let recipient = if direct.private {
            a.person.as_deref()
        } else {
            None
        };
        let author = if m.author_name == m.author_id {
            "User"
        } else {
            &m.author_name
        };
        db.execute(
            "INSERT OR IGNORE INTO visible_messages
             (source,session,external,speaker,recipient,label,author,body,at,recorded)
             VALUES(?,?,?,?,?,?,?,?,?,?)",
            params![
                source,
                session.id,
                m.message_id,
                a.person,
                recipient,
                m.chat_label.as_deref().unwrap_or(""),
                author,
                text,
                m.sent_at.unwrap_or(now),
                m.sent_at.is_none()
            ],
        )?;
    }
    a.mode = if direct.private {
        "dm"
    } else if let Some(task) = text
        .strip_prefix("+我的私聊")
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        a.request = Some(task.into());
        "share"
    } else if asks_private(text) {
        a.request = Some(text.into());
        "offer"
    } else {
        "group"
    }
    .into();
    Ok(Some(a))
}

fn asks_private(text: &str) -> bool {
    let text = text.to_lowercase();
    [
        "我的私聊",
        "我私聊",
        "我在私聊",
        "我和你私聊",
        "私聊你",
        "和你的私聊",
        "我之前私聊",
        "我跟你的私聊",
        "my dm",
        "my private chat",
    ]
    .iter()
    .any(|word| text.contains(word))
}

pub(crate) const SHARE_WINDOW_MS: i64 = 15 * 60 * 1000;

pub(crate) fn confirm(
    db: &Connection,
    channel: &str,
    id: &str,
    sender: &str,
    now: i64,
) -> Result<ShareConfirmation> {
    use ShareConfirmation::*;
    let Some(mut a) = Authority::load(db, id)? else {
        return Ok(Unavailable);
    };
    if a.mode != "offer" {
        return Ok(Unavailable);
    }
    let record = db
        .query_row(
            "SELECT r.session_id,p.display_name,r.completed_at,g.used
           FROM runs r JOIN im_people p ON p.id=? JOIN search_authority g ON g.subject=r.id
          WHERE r.id=? AND r.status='completed' AND p.channel_id=? AND p.sender=?",
            params![a.person, id, channel, sender],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, bool>(3)?,
                ))
            },
        )
        .optional()?;
    let Some((sid, name, completed, used)) = record else {
        return Ok(Unavailable);
    };
    if used {
        return Ok(AlreadyConfirmed);
    }
    if now.saturating_sub(completed) >= SHARE_WINDOW_MS {
        return Ok(Expired);
    }
    if !a.valid(db)? {
        return Ok(AccessChanged);
    }
    let session = load_session(db, &sid)?;
    if session.status == SessionStatus::Closed {
        return Ok(Unavailable);
    }
    if db.execute(
        "UPDATE search_authority SET used=1 WHERE subject=? AND used=0",
        [id],
    )? != 1
    {
        return Ok(AlreadyConfirmed);
    }
    let turn = Turn::Chat(ChatTurn {
        message_id: new_id("confirmation"),
        text: a.request.clone().unwrap_or_default(),
        author_id: sender.into(),
        author_name: name,
        chat_label: None,
        sent_at: Some(now),
        attachments: vec![],
    });
    let (_, run) = queue_publication(db, &session, &turn, now)?;
    a.mode = "share".into();
    a.save(db, &run.id)?;
    Ok(Accepted)
}

/// Settled includes silent and failed runs too. Require both actual delivery and
/// a completed final answer present in the rendered card.
pub(crate) fn delivered(db: &Connection, card: &CardRecord, now: i64) -> Result<()> {
    if !card.settled || card.state["replied"] != true || card.state["phase"] != "completed" {
        return Ok(());
    }
    let Some(a) = Authority::load(db, &card.run_id)? else {
        return Ok(());
    };
    // Consent notices change after delivery and are not conversation evidence.
    if !matches!(a.mode.as_str(), "group" | "dm" | "share") {
        return Ok(());
    }
    let row = db
        .query_row(
            "SELECT r.session_id,json_extract(e.event,'$.resultSummary')
           FROM runs r JOIN run_events e ON e.run_id=r.id AND e.seq=r.acked_seq
           JOIN sessions s ON s.id=r.session_id
           JOIN search_sources b ON b.id=? AND b.channel_id=s.channel_id
          WHERE r.id=? AND r.status='completed' AND s.channel_id=? AND s.closed_at IS NULL",
            params![a.source, card.run_id, card.channel_id],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)),
        )
        .optional()?;
    if let Some((session, Some(answer))) = row
        && !answer.trim().is_empty()
        && card.state["text"]
            .as_str()
            .is_some_and(|text| text.contains(&answer))
    {
        let recipient = if a.mode == "dm" { a.person } else { None };
        db.execute(
            "INSERT OR IGNORE INTO visible_messages
             (source,session,external,recipient,label,author,body,at,recorded)
             VALUES(?,?,?,?,coalesce((SELECT label FROM visible_messages
               WHERE session=? ORDER BY id DESC LIMIT 1),''),'Assistant',?,?,1)",
            params![
                a.source,
                session,
                card.run_id,
                recipient,
                session,
                answer,
                now
            ],
        )?;
    }
    Ok(())
}
