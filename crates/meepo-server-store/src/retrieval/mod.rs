//! Search authority follows the authenticated input through scheduling and dispatch.
//! Each row snapshots the maximum scope. Current bindings and membership can only narrow it.
mod query;

use crate::db::{Connection, OptionalExtension, params};
use meepo_core::{DomainError, Session, SessionStatus, new_id};
use meepo_server_domain::{CardRecord, ChatMessage, ChatTurn, Initiator, ShareConfirmation, Turn};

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
    stale_origin: bool,
}

impl Authority {
    pub(crate) fn publication_request(&self) -> Option<&str> {
        self.request.as_deref()
    }

    pub(crate) async fn save(&self, db: &Connection, id: &str) -> Result<()> {
        if matches!(self.mode.as_str(), "dm" | "group" | "share" | "offer")
            && let Some(person) = &self.person
        {
            crate::access::origin(db, id, person).await?;
        }
        db.execute(
            "INSERT INTO search_authority
             (subject_id,space_id,source_id,person_id,link,member,generation,service,mode,request)
             VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)",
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
        )
        .await?;
        Ok(())
    }
    async fn load(db: &Connection, id: &str) -> Result<Option<Self>> {
        let row = db
            .one(
                "SELECT space_id,source_id,person_id,link,member,generation,service,mode,request,
                EXISTS(SELECT FROM access_origins o WHERE o.subject_id=$1 AND NOT EXISTS(
                    SELECT FROM external_identities i WHERE i.generation=o.identity_generation
                      AND i.principal=o.principal AND NOT i.disabled AND NOT EXISTS(SELECT FROM space_suspensions b WHERE b.space_id=search_authority.space_id AND b.principal=o.principal)))
             FROM search_authority WHERE subject_id=$1",
                params![id],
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
                        stale_origin: r.get(9)?,
                    })
                },
            )
            .await
            .optional()?;
        Ok(row)
    }

    async fn valid(&self, db: &Connection) -> Result<bool> {
        if self.stale_origin {
            return Ok(false);
        }
        let sql="SELECT
          ($2 IS NULL OR EXISTS(SELECT 1 FROM search_sources s JOIN channels c ON c.id=s.channel_id
                                 WHERE s.id=$2 AND c.space_id=$1))
          AND ($3 IS NULL OR EXISTS(SELECT 1 FROM im_people WHERE id=$3
                                 AND ($4 IS NULL OR (link=$4 AND member=$5))))
          AND ($5 IS NULL OR EXISTS(SELECT 1 FROM space_members WHERE space_id=$1
                                 AND user_id=$5 AND generation=$6
                                 ))
          AND ($7 IS NULL OR EXISTS(SELECT 1 FROM webhook_tokens WHERE space_id=$1 AND search_grant=$7))";
        Ok(db
            .one(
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
            )
            .await?)
    }
    async fn scopes(&self, db: &Connection) -> Result<Vec<&'static str>> {
        if !self.valid(db).await? {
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

pub(crate) async fn delegate(
    db: &Connection,
    space: &str,
    id: &str,
    actor: Initiator,
) -> Result<()> {
    let mut a = Authority {
        space: space.into(),
        mode: "background".into(),
        ..Default::default()
    };
    match actor {
        Initiator::System => return Ok(()),
        Initiator::Run(parent) => return inherit(db, space, &parent, id).await,
        Initiator::Console(user, generation) => {
            if let Some(g) = generation && db.execute("INSERT INTO access_origins(subject_id,principal,identity_generation)
                   SELECT $1,principal,generation FROM external_identities WHERE principal=$2 AND generation=$3 AND NOT disabled
                   AND EXISTS(SELECT FROM space_members WHERE space_id=$4 AND user_id=$2)",params![id,user,g,space]).await?!=1{return Err(DomainError::Unauthorized("login expired".into()).into())}
            a.mode = "console".into();
            a.generation = db
                .one(
                    "SELECT generation FROM space_members
                  WHERE space_id=$1 AND user_id=$2",
                    params![space, user],
                    |r| r.get(0),
                )
                .await
                .optional()?;
            if a.generation.is_none() {
                a.mode = "unknown".into();
            }
            a.member = Some(user);
        }
        Initiator::Webhook(hash) => {
            a.service = db
                .one(
                    "SELECT search_grant FROM webhook_tokens WHERE space_id=$1 AND token_hash=$2",
                    params![space, hash],
                    |r| r.get(0),
                )
                .await
                .optional()?
                .ok_or_else(|| DomainError::Unauthorized("Webhook credential changed".into()))?;
            if a.service.is_none() {
                return Ok(());
            }
        }
    }
    a.save(db, id).await
}

pub(crate) async fn inherit(db: &Connection, space: &str, parent: &str, id: &str) -> Result<()> {
    db.execute(
        "INSERT INTO access_origins(subject_id,principal,channel_id,sender,identity_generation)
         SELECT $1,principal,channel_id,sender,identity_generation
         FROM access_origins WHERE subject_id=$2 ON CONFLICT DO NOTHING",
        params![id, parent],
    )
    .await?;
    if let Some(mut a) = Authority::load(db, parent).await?
        && a.space == space
        && !matches!(a.mode.as_str(), "share" | "offer" | "unknown")
    {
        if a.mode == "dm" && !a.global() {
            return Ok(());
        }
        a.request = None;
        a.mode = "background".into();
        a.save(db, id).await?;
    }
    Ok(())
}

/// An authorization continuation completes the same interactive request.
/// Preserve its original scope ceiling and the live membership checks.
pub(crate) async fn resume(db: &Connection, parent: &str, id: &str) -> Result<()> {
    let a = Authority::load(db, parent)
        .await?
        .filter(|a| matches!(a.mode.as_str(), "dm" | "group"))
        .ok_or_else(|| DomainError::Fenced("Request no longer interactive".into()))?;
    a.save(db, id).await?;
    db.execute(
        "UPDATE access_origins SET resumed = TRUE WHERE subject_id=$1",
        params![id],
    )
    .await?;
    Ok(())
}

pub(crate) async fn mergeable(db: &Connection, first: &str, next: &str) -> Result<bool> {
    let Some(a) = Authority::load(db, first).await? else {
        return Ok(false);
    };
    if !db.one("SELECT (SELECT identity_generation FROM access_origins WHERE subject_id=$1)
                 IS NOT DISTINCT FROM (SELECT identity_generation FROM access_origins WHERE subject_id=$2)",
        params![first,next],|r|r.get::<_,bool>(0)).await? {
        return Ok(false);
    }
    // An explicit publication is a separate operation even when the author is the same.
    if a.mode == "console"
        && db
            .one(
                "SELECT EXISTS(SELECT FROM runs WHERE id IN ($1,$2) AND delivery IS NOT NULL)",
                params![first, next],
                |r| r.get::<_, bool>(0),
            )
            .await?
    {
        return Ok(false);
    }
    Ok(!a.stale_origin
        && a.request.is_none()
        && a.mode != "background"
        && Authority::load(db, next).await?.as_ref() == Some(&a))
}

pub(crate) async fn isolated(db: &Connection, id: &str) -> Result<bool> {
    Ok(db.one(
      "SELECT EXISTS(SELECT 1 FROM search_authority WHERE subject_id=$1 AND mode IN ('offer','share'))",
      params![id],|r|r.get(0)).await?)
}

pub(crate) async fn access(
    db: &Connection,
    id: &str,
) -> Result<(
    Vec<&'static str>,
    Option<meepo_protocol::dispatch::PrivateShare>,
)> {
    let Some(a) = Authority::load(db, id).await? else {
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
    Ok((a.scopes(db).await?, share))
}

pub(crate) async fn offer(db: &Connection, id: &str) -> Result<bool> {
    Ok(Authority::load(db, id)
        .await?
        .is_some_and(|a| a.mode == "offer"))
}

pub(crate) async fn unverified(
    db: &Connection,
    session: &Session,
    id: &str,
    turn: &Turn,
) -> Result<()> {
    if let Turn::Chat(chat) = turn {
        Authority {
            space: session.space_id.clone(),
            person: Some(chat.author_id.clone()),
            mode: "unknown".into(),
            ..Default::default()
        }
        .save(db, id)
        .await?;
    }
    Ok(())
}

/// Passive discussion is searchable only inside the original conversation.
pub(crate) async fn passive(
    db: &Connection,
    channel: &str,
    s: &Session,
    message: &ChatMessage,
    now: i64,
) -> Result<()> {
    if let Some(a) = inbound(db, channel, s, message, now).await? {
        db.execute(
            "UPDATE visible_messages SET local_only = TRUE WHERE source_id=$1 AND session_id=$2 AND external_id=$3",
            params![a.source, s.id, message.message_id],
        ).await?;
    }
    Ok(())
}

pub(crate) async fn inbound(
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
        .one(
            "SELECT s.id FROM search_sources s JOIN channels c ON c.id=s.channel_id
          WHERE c.id=$1 AND c.space_id=$2 AND c.app_id=$3 AND s.chat_id=$4",
            params![channel, session.space_id, direct.app_id, chat],
            |r| r.get(0),
        )
        .await
        .optional()?
        .ok_or_else(|| DomainError::Unauthorized("Chat binding changed".into()))?;
    db.execute(
        "INSERT INTO im_people(id,channel_id,sender,display_name) VALUES($1,$2,$3,$4)
         ON CONFLICT(channel_id,sender) DO UPDATE SET display_name=excluded.display_name",
        params![new_id("person"), channel, m.author_id, m.author_name],
    )
    .await?;
    let mut a = db
        .one(
            "SELECT p.id,CASE WHEN p.member=m.user_id THEN p.link END,m.user_id,m.generation FROM im_people p
         JOIN channels c ON c.id=p.channel_id
         LEFT JOIN external_identities i ON i.issuer='im/'||c.kind||'/'||c.app_id AND i.subject=p.sender AND NOT i.disabled
         LEFT JOIN space_members m ON m.space_id=$1 AND m.user_id=coalesce(p.member,i.principal)
         WHERE p.channel_id=$2 AND p.sender=$3",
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
        )
        .await?;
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
            "INSERT INTO visible_messages
             (source_id,session_id,external_id,speaker_id,recipient_id,label,author,body,recorded_at,recorded)
             VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10) ON CONFLICT DO NOTHING",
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
        )
        .await?;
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

pub(crate) async fn confirm(
    db: &Connection,
    channel: &str,
    id: &str,
    sender: &str,
    now: i64,
) -> Result<ShareConfirmation> {
    use ShareConfirmation::*;
    let Some(mut a) = Authority::load(db, id).await? else {
        return Ok(Unavailable);
    };
    if a.mode != "offer" {
        return Ok(Unavailable);
    }
    let record = db
        .one(
            "SELECT r.session_id,p.display_name,r.completed_at,g.used<>0
           FROM runs r JOIN im_people p ON p.id=$1 JOIN search_authority g ON g.subject_id=r.id
          WHERE r.id=$2 AND r.status='completed' AND p.channel_id=$3 AND p.sender=$4",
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
        .await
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
    if !a.valid(db).await?
        || !db
            .one(
                "SELECT EXISTS(SELECT FROM access_origins o
        JOIN external_identities i ON i.generation=o.identity_generation AND NOT i.disabled
        WHERE o.subject_id=$1)",
                params![id],
                |r| r.get::<_, bool>(0),
            )
            .await?
    {
        return Ok(AccessChanged);
    }
    let session = load_session(db, &sid).await?;
    if session.status == SessionStatus::Closed {
        return Ok(Unavailable);
    }
    if db
        .execute(
            "UPDATE search_authority SET used=1 WHERE subject_id=$1 AND used=0",
            params![id],
        )
        .await?
        != 1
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
    let (_, run) = queue_publication(db, &session, &turn, now).await?;
    a.mode = "share".into();
    a.save(db, &run.id).await?;
    Ok(Accepted)
}

/// Settled includes silent and failed runs too. Require both actual delivery and
/// a completed final answer present in the rendered card.
pub(crate) async fn delivered(db: &Connection, card: &CardRecord, now: i64) -> Result<()> {
    if !card.settled || card.state["replied"] != true || card.state["phase"] != "completed" {
        return Ok(());
    }
    let Some(a) = Authority::load(db, &card.run_id).await? else {
        return Ok(());
    };
    // Consent notices change after delivery and are not conversation evidence.
    if !matches!(a.mode.as_str(), "group" | "dm" | "share") {
        return Ok(());
    }
    let row = db
        .one(
            "SELECT r.session_id,(event_fields(e.event) #>> '{resultSummary}')
           FROM runs r JOIN run_events e ON e.run_id=r.id AND e.seq=r.acked_seq
           JOIN sessions s ON s.id=r.session_id
           JOIN search_sources b ON b.id=$1 AND b.channel_id=s.channel_id
          WHERE r.id=$2 AND r.status='completed' AND s.channel_id=$3 AND s.closed_at IS NULL",
            params![a.source, card.run_id, card.channel_id],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)),
        )
        .await
        .optional()?;
    if let Some((session, Some(answer))) = row
        && !answer.trim().is_empty()
        && card.state["text"]
            .as_str()
            .is_some_and(|text| text.contains(&answer))
    {
        let recipient = if a.mode == "dm" { a.person } else { None };
        db.execute(
            "INSERT INTO visible_messages
             (source_id,session_id,external_id,recipient_id,label,author,body,recorded_at,recorded)
             VALUES($1,$2,$3,$4,coalesce((SELECT label FROM visible_messages
               WHERE session_id=$5 ORDER BY id DESC LIMIT 1),''),'Assistant',$6,$7,true) ON CONFLICT DO NOTHING",
            params![
                a.source,
                session,
                card.run_id,
                recipient,
                session,
                answer,
                now
            ],
        ).await?;
    }
    Ok(())
}
