//! Chat windows: the platform-neutral decision which message becomes a turn in which session,
//! and the service that acts on it.

use std::sync::Arc;

use meepo_core::{Clock, DomainError, Session, SessionKind};
use meepo_protocol::dispatch::Attachment;

use crate::link::WorkerLink;
use crate::ports::{ChatMessage, Store};

/// The sub-id of a group's main-stream window.
pub const GROUP_MAIN_SUB_ID: &str = "_group";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatType {
    P2p,
    Group,
}

/// A chat message in the platform's terms reduced to what routing needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboundMessage {
    pub message_id: String,
    pub chat_id: String,
    pub chat_type: ChatType,
    /// Present when the message lives inside a thread.
    pub thread_id: Option<String>,
    /// The thread's top-level message.
    pub root_id: Option<String>,
    /// The message this one explicitly replies to.
    pub parent_id: Option<String>,
    pub create_time: Option<i64>,
    pub sender_open_id: String,
    pub text: String,
    pub mentioned_open_ids: Vec<String>,
    pub attachments: Vec<Attachment>,
    /// A message type the adapter cannot read: answered with a notice instead of a turn.
    pub unsupported_type: Option<String>,
}

/// Who may talk to the bot through this channel, and who is the bot.
#[derive(Debug, Clone, Copy)]
pub struct Routing<'a> {
    pub bot_open_id: &'a str,
    pub space_id: &'a str,
    pub allowed_open_ids: &'a [String],
    pub bound_chat_ids: &'a [String],
}

/// Where a dispatched message goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThreadRef {
    Thread(String),
    /// A fresh `@bot` in the main stream: the adapter spawns the thread first.
    Prewarm,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Ignore(&'static str),
    Dispatch(Dispatch),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dispatch {
    pub thread: ThreadRef,
    pub session_kind: SessionKind,
    /// A new thread session is given the thread's earlier messages.
    pub seed_thread_history: bool,
    /// A session that starts or continues from the main stream reads the messages in between.
    pub seed_main_stream: bool,
}

/// The inbound decision chain after deduplication: admission, the respond gate, routing.
/// `thread_engaged` says whether the message's thread already has a session.
pub fn decide(msg: &InboundMessage, routing: &Routing, thread_engaged: bool) -> Decision {
    let mentions_bot = msg
        .mentioned_open_ids
        .iter()
        .any(|id| id == routing.bot_open_id);
    let mentions_others = !msg.mentioned_open_ids.is_empty() && !mentions_bot;

    if msg.chat_type == ChatType::P2p {
        let allowed = routing.allowed_open_ids.is_empty()
            || routing.allowed_open_ids.contains(&msg.sender_open_id);
        if !allowed {
            return Decision::Ignore("sender is not allowed");
        }
        return Decision::Dispatch(Dispatch {
            thread: ThreadRef::Thread(msg.sender_open_id.clone()),
            session_kind: SessionKind::Main,
            seed_thread_history: false,
            seed_main_stream: false,
        });
    }

    if !routing.bound_chat_ids.contains(&msg.chat_id) {
        return Decision::Ignore("chat is not bound to the channel");
    }
    if mentions_others {
        return Decision::Ignore("mention targets another bot");
    }
    if let Some(thread_id) = &msg.thread_id {
        if mentions_bot || thread_engaged {
            return Decision::Dispatch(Dispatch {
                thread: ThreadRef::Thread(thread_id.clone()),
                session_kind: SessionKind::Thread,
                seed_thread_history: !thread_engaged,
                seed_main_stream: false,
            });
        }
        return Decision::Ignore("thread is not engaged");
    }
    let is_reply = msg.root_id.is_some() || msg.parent_id.is_some();
    if is_reply {
        if mentions_bot {
            return Decision::Dispatch(Dispatch {
                thread: ThreadRef::Thread(GROUP_MAIN_SUB_ID.to_owned()),
                session_kind: SessionKind::Main,
                seed_thread_history: false,
                seed_main_stream: true,
            });
        }
        return Decision::Ignore("main-stream reply without mention");
    }
    if mentions_bot {
        return Decision::Dispatch(Dispatch {
            thread: ThreadRef::Prewarm,
            session_kind: SessionKind::Thread,
            seed_thread_history: false,
            seed_main_stream: true,
        });
    }
    Decision::Ignore("group main-stream message without mention")
}

/// What posting a chat message led to.
#[derive(Debug, Clone, PartialEq)]
pub enum Placement {
    /// The message was handled before.
    Duplicate,
    Queued {
        run_id: String,
        /// No connected worker can take the turn yet.
        waiting_for_worker: bool,
    },
}

/// Acts on routing decisions: posts turns, resets windows, stops runs.
pub struct ImService {
    store: Arc<dyn Store>,
    link: Arc<dyn WorkerLink>,
    clock: Arc<dyn Clock>,
}

impl ImService {
    pub fn new(
        store: Arc<dyn Store>,
        link: Arc<dyn WorkerLink>,
        clock: Arc<dyn Clock>,
    ) -> ImService {
        ImService { store, link, clock }
    }

    /// Queues the message as a turn of the session and wakes the dispatch loop.
    pub async fn post(
        &self,
        channel_id: &str,
        session: &Session,
        message: ChatMessage,
    ) -> Result<Placement, DomainError> {
        let now = self.clock.now_ms();
        let queued = self
            .store
            .post_chat_turn(channel_id, &session.id, message, now)
            .await?;
        let Some(run) = queued else {
            return Ok(Placement::Duplicate);
        };
        self.link.wake();
        let eligible = self.store.eligible_workers(&session.id, now).await?;
        let online = self.link.online_workers();
        Ok(Placement::Queued {
            run_id: run.id,
            waiting_for_worker: !eligible.iter().any(|id| online.contains(id)),
        })
    }

    /// `/new` in a main window: the session ends and a fresh one starts. `None` when the message
    /// already did this.
    pub async fn reset(
        &self,
        channel_id: &str,
        session_id: &str,
        message_id: &str,
    ) -> Result<Option<Session>, DomainError> {
        let reset = self
            .store
            .reset_window(channel_id, session_id, message_id, self.clock.now_ms())
            .await?;
        Ok(reset.map(|(session, fallout)| {
            self.link.tell_fallout(&fallout, "session_changed");
            session
        }))
    }

    /// Stops a run on behalf of `operator`, who must be one of the people who started its turn.
    /// False when the operator may not or the run already ended.
    pub async fn stop_run(
        &self,
        channel_id: &str,
        run_id: &str,
        operator: &str,
    ) -> Result<bool, DomainError> {
        let run = self.store.get_run(run_id).await?;
        let Some(session_id) = run.session_id else {
            return Ok(false);
        };
        let session = self.store.get_session(&session_id).await?;
        if session.channel_id.as_deref() != Some(channel_id) {
            return Ok(false);
        }
        if !self
            .store
            .run_initiators(run_id)
            .await?
            .iter()
            .any(|id| id == operator)
        {
            return Ok(false);
        }
        let outcome = self
            .store
            .abort_run(&session_id, run_id, self.clock.now_ms())
            .await?;
        if let Some(worker_id) = &outcome.worker_id {
            self.link.abort_run(worker_id, run_id, "aborted");
        }
        self.link.wake();
        Ok(outcome.interrupted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOT: &str = "ou_bot";

    fn routing<'a>(bound: &'a [String], allowed: &'a [String]) -> Routing<'a> {
        Routing {
            bot_open_id: BOT,
            space_id: "sp_1",
            allowed_open_ids: allowed,
            bound_chat_ids: bound,
        }
    }

    fn group(mentions: &[&str]) -> InboundMessage {
        InboundMessage {
            message_id: "om_1".into(),
            chat_id: "oc_1".into(),
            chat_type: ChatType::Group,
            thread_id: None,
            root_id: None,
            parent_id: None,
            create_time: None,
            sender_open_id: "ou_a".into(),
            text: "hi".into(),
            mentioned_open_ids: mentions.iter().map(|m| (*m).to_owned()).collect(),
            attachments: vec![],
            unsupported_type: None,
        }
    }

    fn dispatch(decision: Decision) -> Dispatch {
        match decision {
            Decision::Dispatch(dispatch) => dispatch,
            Decision::Ignore(reason) => panic!("ignored: {reason}"),
        }
    }

    #[test]
    fn a_private_chat_always_gets_a_main_session_per_sender() {
        let mut msg = group(&[]);
        msg.chat_type = ChatType::P2p;
        let result = dispatch(decide(&msg, &routing(&[], &[]), false));
        assert_eq!(result.thread, ThreadRef::Thread("ou_a".into()));
        assert_eq!(result.session_kind, SessionKind::Main);
    }

    #[test]
    fn an_allow_list_turns_other_private_senders_away() {
        let mut msg = group(&[]);
        msg.chat_type = ChatType::P2p;
        let allowed = vec!["ou_b".to_owned()];
        assert!(matches!(
            decide(&msg, &routing(&[], &allowed), false),
            Decision::Ignore(_)
        ));
    }

    #[test]
    fn an_unbound_group_is_ignored() {
        assert!(matches!(
            decide(&group(&[BOT]), &routing(&[], &[]), false),
            Decision::Ignore(_)
        ));
    }

    #[test]
    fn a_fresh_mention_in_the_main_stream_spawns_a_thread() {
        let bound = vec!["oc_1".to_owned()];
        let result = dispatch(decide(&group(&[BOT]), &routing(&bound, &[]), false));
        assert_eq!(result.thread, ThreadRef::Prewarm);
        assert_eq!(result.session_kind, SessionKind::Thread);
        assert!(result.seed_main_stream);
    }

    #[test]
    fn a_reply_with_a_mention_continues_the_group_main_session() {
        let bound = vec!["oc_1".to_owned()];
        let mut msg = group(&[BOT]);
        msg.parent_id = Some("om_0".into());
        let result = dispatch(decide(&msg, &routing(&bound, &[]), false));
        assert_eq!(result.thread, ThreadRef::Thread(GROUP_MAIN_SUB_ID.into()));
        assert_eq!(result.session_kind, SessionKind::Main);
    }

    #[test]
    fn an_engaged_thread_answers_without_a_mention_and_an_idle_one_needs_it() {
        let bound = vec!["oc_1".to_owned()];
        let mut msg = group(&[]);
        msg.thread_id = Some("omt_1".into());
        assert!(matches!(
            decide(&msg, &routing(&bound, &[]), false),
            Decision::Ignore(_)
        ));
        let engaged = dispatch(decide(&msg, &routing(&bound, &[]), true));
        assert!(!engaged.seed_thread_history);
        msg.mentioned_open_ids = vec![BOT.to_owned()];
        assert!(dispatch(decide(&msg, &routing(&bound, &[]), false)).seed_thread_history);
    }

    #[test]
    fn a_mention_of_somebody_else_is_not_for_the_bot() {
        let bound = vec!["oc_1".to_owned()];
        let mut msg = group(&["ou_other"]);
        msg.thread_id = Some("omt_1".into());
        assert!(matches!(
            decide(&msg, &routing(&bound, &[]), true),
            Decision::Ignore(_)
        ));
    }
}
