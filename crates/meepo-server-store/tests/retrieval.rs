//! Authority must survive queueing and must not survive a grant being replaced.
#![allow(clippy::unwrap_used, clippy::expect_used)]
mod support;
use meepo_core::{Clock, DomainError, SessionKind, SpaceRole};
use meepo_protocol::tool::ToolCallParams;
use meepo_server_domain::*;
use meepo_server_store::{PgStore, SecretKey};
use serde_json::{Value, json};
use std::sync::Arc;
use support::TestDb;

struct Now;
impl Clock for Now {
    fn now_ms(&self) -> i64 {
        100
    }
}
struct Fixture {
    store: PgStore,
    db: sqlx::PgPool,
    space: String,
    channel: String,
    _dir: TestDb,
}
impl Fixture {
    async fn new() -> Self {
        let dir = TestDb::new().await;
        let path = dir.url.clone();
        let store = PgStore::open(&path, SecretKey::parse(&"12".repeat(32)).unwrap())
            .await
            .unwrap();
        let space = store
            .create_space(
                "owner",
                NewSpace {
                    name: "test".into(),
                    ..Default::default()
                },
                1,
            )
            .await
            .unwrap()
            .id;
        let channel = store
            .create_channel(
                ChannelInput {
                    kind: ChannelKind::Feishu,
                    name: "test".into(),
                    space_id: space.clone(),
                    app_id: "app".into(),
                    app_secret: Some("example".into()),
                    allowed_open_ids: vec![],
                    bound_chat_ids: vec!["a".into(), "b".into()],
                },
                1,
            )
            .await
            .unwrap()
            .id;
        Self {
            store,
            db: dir.pool.clone(),
            space,
            channel,
            _dir: dir,
        }
    }
    async fn send(&self, chat: &str, thread: &str, user: &str, text: &str) -> String {
        self.send_on(
            (&self.space, &self.channel, "app"),
            chat,
            thread,
            user,
            text,
        )
        .await
    }
    async fn send_on(
        &self,
        (space, channel, app): (&str, &str, &str),
        chat: &str,
        thread: &str,
        user: &str,
        text: &str,
    ) -> String {
        let private = chat == "dm";
        let session = self
            .store
            .open_window(
                OpenWindow {
                    space_id: space.into(),
                    channel_id: channel.into(),
                    chat_id: chat.into(),
                    thread_id: thread.into(),
                    kind: if private {
                        SessionKind::Main
                    } else {
                        SessionKind::Thread
                    },
                    anchor_message_id: None,
                    prewarm_card_id: None,
                },
                2,
            )
            .await
            .unwrap();
        let message = ChatMessage {
            direct: Some(DirectMessage {
                app_id: app.into(),
                private,
                text: text.into(),
            }),
            message_id: meepo_core::new_id("msg"),
            text: format!("hidden_quote {text}"),
            author_id: user.into(),
            author_name: "same name".into(),
            chat_label: Some(chat.into()),
            sent_at: Some(5),
            attachments: vec![],
        };
        let id = self
            .store
            .post_chat_turn(channel, &session.id, message, 5)
            .await
            .unwrap()
            .unwrap()
            .id;
        self.start(&id).await;
        id
    }
    async fn start(&self, id: &str) {
        sqlx::query("UPDATE runs SET status='completed', completed_at=10 WHERE session_id=(SELECT session_id FROM runs WHERE id=$1) AND id<>$1 AND status='running'").bind(id).execute(&self.db).await.unwrap();
        sqlx::query("UPDATE runs SET status='running',worker_id='w',dispatch_epoch=2,lease_expires_at=500 WHERE id=$1").bind(id).execute(&self.db).await.unwrap();
    }
    async fn call(&self, id: &str, name: &str, args: Value) -> Result<Value, DomainError> {
        self.store
            .session_lookup(
                "w",
                ToolCallParams {
                    run_id: id.into(),
                    dispatch_epoch: 2,
                    name: name.into(),
                    args,
                    binding_id: None,
                    idempotency_key: "call".into(),
                },
                Arc::new(Now),
            )
            .await
    }
    async fn search(&self, id: &str, text: &str) -> Vec<Value> {
        self.call(id, "session_search", json!({"query":text}))
            .await
            .unwrap()["items"]
            .as_array()
            .unwrap()
            .clone()
    }
    async fn link(&self) -> String {
        let p = self
            .store
            .retrieval_settings(&self.space)
            .await
            .unwrap()
            .people
            .into_iter()
            .find(|x| x.sender == "alice")
            .unwrap();
        self.store
            .change_retrieval(
                &self.space,
                "owner",
                RetrievalChange::Link {
                    person: p.id.clone(),
                    member: None,
                },
                30,
            )
            .await
            .unwrap();
        p.id
    }
}
#[tokio::test]
async fn visibility_precedes_search_paging_and_neighbor_selection() {
    let f = Fixture::new().await;
    f.send("a", "first", "alice", "发布窗口 Friday").await;
    f.send("a", "first", "bob", "发布窗口 Monday").await;
    f.send("b", "second", "bob", "发布窗口 other").await;
    f.send("dm", "alice", "alice", "发布窗口 private").await;
    f.send("dm", "bob", "bob", "发布窗口 unknown").await;
    let r = f.send("a", "third", "alice", "find").await;
    assert_eq!(f.search(&r, "发布").await.len(), 2);
    assert!(f.search(&r, "hidden_quote").await.is_empty());
    let q = json!({"query":"发布窗口","limit":1});
    let page = f.call(&r, "session_search", q.clone()).await.unwrap();
    let item = &page["items"][0];
    assert_eq!(item["text"], "发布窗口 Monday");
    let args = json!({"sessionRef":item["sessionRef"],"anchor":item["hitRef"]});
    let context = f.call(&r, "session_read", args.clone()).await.unwrap();
    assert_eq!(context["items"][0]["text"], "发布窗口 Friday");
    let other = f.send("b", "fresh", "bob", "query").await;
    assert!(f.call(&other, "session_read", args).await.is_err());
    f.send("a", "extra", "alice", "发布窗口 later").await;
    let mut next = q;
    next["cursor"] = page["nextCursor"].clone();
    let last = f.call(&r, "session_search", next.clone()).await.unwrap();
    assert_eq!(last["items"][0]["text"], "发布窗口 Friday");
    next["query"] = "Monday".into();
    assert!(f.call(&r, "session_search", next).await.is_err());
    let person = f.link().await;
    assert_eq!(f.search(&r, "发布窗口").await.len(), 3);
    let member = f.send("a", "third", "alice", "list all").await;
    assert_eq!(f.search(&member, "发布窗口").await.len(), 3);
    assert_eq!(
        f.call(
            &member,
            "session_search",
            json!({"scope":"space","query":"发布窗口"})
        )
        .await
        .unwrap()["items"]
            .as_array()
            .unwrap()
            .len(),
        4
    );
    assert_eq!(
        f.call(
            &member,
            "session_search",
            json!({"query":"发布","author":"self"})
        )
        .await
        .unwrap()["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        f.call(&member, "session_list", json!({"scope":"space"}))
            .await
            .unwrap()["items"]
            .as_array()
            .unwrap()
            .len(),
        4
    );
    assert!(
        f.call(&member, "session_list", json!({"scope":"private"}))
            .await
            .is_err()
    );
    let share = f.send("a", "third", "alice", "+我的私聊 查询").await;
    let records = f.search(&share, "发布窗口").await;
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["text"], "发布窗口 private");
    assert!(
        f.call(&share, "session_list", json!({"scope":"space"}))
            .await
            .is_err()
    );
    let dm = f.send("dm", "alice", "alice", "汇总").await;
    assert_eq!(f.search(&dm, "发布窗口").await.len(), 4);
    f.store
        .change_retrieval(&f.space, "owner", RetrievalChange::Unlink { person }, 60)
        .await
        .unwrap();
    f.link().await;
    assert!(f.call(&member, "session_list", json!({})).await.is_err());
    sqlx::query("UPDATE runs SET lease_expires_at=99 WHERE id=$1")
        .bind(&r)
        .execute(&f.db)
        .await
        .unwrap();
    assert!(f.call(&r, "session_list", json!({})).await.is_err());
}
#[tokio::test]
async fn membership_is_not_management_and_share_consent_is_one_shot() {
    let f = Fixture::new().await;
    f.send("a", "1", "alice", "hello").await;
    f.link().await;
    let person = f
        .store
        .retrieval_settings(&f.space)
        .await
        .unwrap()
        .people
        .remove(0);
    let member = person.member.unwrap();
    assert_eq!(
        f.store.role_of(&f.space, &member).await.unwrap(),
        Some(SpaceRole::Member)
    );
    assert!(
        f.store
            .managed_memberships(&member)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(f.store.list_spaces(&member).await.unwrap().len(), 1);
    assert!(
        f.store
            .transfer_owner(&f.space, "owner", &member)
            .await
            .is_err()
    );
    let offer = f.send("a", "2", "alice", "查一下我的私聊").await;
    sqlx::query("UPDATE runs SET status='completed',completed_at=10 WHERE id=$1")
        .bind(&offer)
        .execute(&f.db)
        .await
        .unwrap();
    for (sender, now, expected) in [
        ("bob", 11, ShareConfirmation::Unavailable),
        ("alice", 11, ShareConfirmation::Accepted),
        ("alice", 12, ShareConfirmation::AlreadyConfirmed),
    ] {
        assert_eq!(
            f.store
                .confirm_share(&f.channel, &offer, sender, now)
                .await
                .unwrap(),
            expected
        );
    }
    let stale = f.send("a", "3", "alice", "ask").await;
    f.store
        .bind_chats(&f.space, &f.channel, vec!["b".into()], 50)
        .await
        .unwrap();
    f.store
        .bind_chats(&f.space, &f.channel, vec!["a".into(), "b".into()], 51)
        .await
        .unwrap();
    assert!(f.call(&stale, "session_list", json!({})).await.is_err());
    let fresh = f.send("a", "4", "alice", "ask").await;
    assert!(f.search(&fresh, "hello").await.is_empty());
    f.store
        .change_membership(
            &f.space,
            "owner",
            &member,
            meepo_server_domain::MembershipAction::Remove,
            99,
        )
        .await
        .unwrap();
    assert!(f.call(&fresh, "session_list", json!({})).await.is_err());
}

#[tokio::test]
async fn long_context_keeps_the_hit_and_rebinding_expires_remote_references() {
    let f = Fixture::new().await;
    f.send("a", "one", "alice", "unique hit").await;
    for _ in 0..10 {
        f.send("a", "one", "alice", &"全".repeat(4000)).await;
    }
    f.link().await;
    let r = f.send("b", "other", "alice", "ask").await;
    let hit = f
        .call(
            &r,
            "session_search",
            json!({"scope":"space","query":"unique"}),
        )
        .await
        .unwrap()["items"][0]
        .clone();
    let args = json!({"sessionRef":hit["sessionRef"],"anchor":hit["hitRef"],"limit":20});
    let page = f.call(&r, "session_read", args).await.unwrap();
    assert_eq!(page["items"][0]["text"], "unique hit");
    assert_eq!(page["items"][1]["excerpt"], true);
    assert!(serde_json::to_vec(&page).unwrap().len() <= 16 * 1024);
    f.store
        .bind_chats(&f.space, &f.channel, vec!["b".into()], 50)
        .await
        .unwrap();
    f.store
        .bind_chats(&f.space, &f.channel, vec!["a".into(), "b".into()], 51)
        .await
        .unwrap();
    f.send("a", "one", "alice", "fresh").await;
    assert!(
        f.call(&r, "session_read", json!({"sessionRef":hit["sessionRef"]}))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn self_requires_verified_links_and_private_access_stays_with_the_receiving_app() {
    let f = Fixture::new().await;
    f.send("a", "local", "alice", "release local").await;
    f.link().await;
    let other = f
        .store
        .create_space(
            "owner",
            NewSpace {
                name: "other".into(),
                ..Default::default()
            },
            1,
        )
        .await
        .unwrap()
        .id;
    f.send("a", "same", "second", "release second a").await;
    f.send("dm", "same", "second", "release second dm").await;
    {
        let (space, app) = (&other, "other");
        let channel = f
            .store
            .create_channel(
                ChannelInput {
                    kind: ChannelKind::Feishu,
                    name: app.into(),
                    space_id: space.clone(),
                    app_id: app.into(),
                    app_secret: Some("example".into()),
                    allowed_open_ids: vec![],
                    bound_chat_ids: vec!["a".into()],
                },
                1,
            )
            .await
            .unwrap()
            .id;
        for chat in ["a", "dm"] {
            f.send_on(
                (space, &channel, app),
                chat,
                "same",
                "alice",
                &format!("release {app} {chat}"),
            )
            .await;
        }
    }
    let r = f.send("a", "new", "alice", "query").await;
    let args = json!({"scope":"space","author":"self","query":"release"});
    let before = f.call(&r, "session_search", args.clone()).await.unwrap();
    assert_eq!(before["items"].as_array().unwrap().len(), 1);
    let people = f.store.retrieval_settings(&f.space).await.unwrap().people;
    assert_eq!(people.len(), 2);
    let member = people.iter().find_map(|p| p.member.clone()).unwrap();
    let person = people.iter().find(|p| p.member.is_none()).unwrap();
    f.store
        .change_retrieval(
            &f.space,
            "owner",
            RetrievalChange::Link {
                person: person.id.clone(),
                member: Some(member),
            },
            10,
        )
        .await
        .unwrap();
    let next = f.send("b", "next", "alice", "query").await;
    let after = f.call(&next, "session_search", args).await.unwrap();
    assert_eq!(after["items"].as_array().unwrap().len(), 2);
    assert_eq!(after["items"][0]["text"], "release second a");
    assert_eq!(
        f.call(
            &next,
            "session_search",
            json!({"scope":"space","query":"release"})
        )
        .await
        .unwrap()["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let share = f
        .send("a", "publication", "alice", "+我的私聊 release")
        .await;
    assert!(f.search(&share, "release").await.is_empty());
}

#[tokio::test]
async fn retrieval_budget_is_shared_across_calls_and_independent_between_runs() {
    let f = Fixture::new().await;
    f.send("a", "old", "alice", &"长".repeat(4000)).await;
    let r = f.send("a", "new", "alice", "query").await;
    let hit = f.search(&r, "长").await.remove(0);
    let args = json!({"sessionRef":hit["sessionRef"]});
    let mut bytes = 0;
    for _ in 0..25 {
        let Ok(page) = f.call(&r, "session_read", args.clone()).await else {
            break;
        };
        bytes += serde_json::to_vec(&page).unwrap().len();
    }
    assert!((40 * 1024..=48 * 1024).contains(&bytes));
    assert!(f.call(&r, "session_read", args).await.is_err());
    let next = f.send("a", "next", "alice", "query").await;
    assert_eq!(f.search(&next, "长").await.len(), 1);
}

#[tokio::test]
async fn revoked_and_expired_offers_explain_the_reason_only_to_the_requester() {
    let f = Fixture::new().await;
    f.send("a", "first", "alice", "hello").await;
    let person = f.link().await;
    let offer = f.send("a", "second", "alice", "查我的私聊").await;
    sqlx::query("UPDATE runs SET status='completed',completed_at=10 WHERE id=$1")
        .bind(&offer)
        .execute(&f.db)
        .await
        .unwrap();
    f.store
        .change_retrieval(&f.space, "owner", RetrievalChange::Unlink { person }, 11)
        .await
        .unwrap();
    for (sender, now, expected) in [
        ("bob", 12, ShareConfirmation::Unavailable),
        ("alice", 12, ShareConfirmation::AccessChanged),
        ("alice", 900_010, ShareConfirmation::Expired),
        ("bob", 900_010, ShareConfirmation::Unavailable),
    ] {
        assert_eq!(
            f.store
                .confirm_share(&f.channel, &offer, sender, now)
                .await
                .unwrap(),
            expected
        );
    }
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT used FROM search_authority WHERE subject_id=$1")
            .bind(&offer)
            .fetch_one(&f.db)
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn isolated_publications_leave_group_history_for_the_next_regular_turn() {
    let f = Fixture::new().await;
    let first = f.send("a", "thread", "alice", "hello").await;
    let session: String = sqlx::query_scalar("SELECT session_id FROM runs WHERE id=$1")
        .bind(&first)
        .fetch_one(&f.db)
        .await
        .unwrap();
    f.store
        .append_history(
            &session,
            vec![HistoryEntry {
                external_id: "previous".into(),
                kind: "user_message".into(),
                payload: json!({"content":"pending-history"}),
            }],
            6,
        )
        .await
        .unwrap();
    let offer = f.send("a", "thread", "alice", "查我的私聊").await;
    sqlx::query("UPDATE runs SET status='completed',completed_at=10 WHERE id=$1")
        .bind(&offer)
        .execute(&f.db)
        .await
        .unwrap();
    assert_eq!(
        f.store
            .confirm_share(&f.channel, &offer, "alice", 11)
            .await
            .unwrap(),
        ShareConfirmation::Accepted
    );
    f.send("a", "thread", "alice", "+我的私聊 查询").await;
    let count = async || {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM runs WHERE strpos(prompt,'pending-history')>0",
        )
        .fetch_one(&f.db)
        .await
        .unwrap()
    };
    assert_eq!(count().await, 0);
    let regular = f.send("a", "thread", "alice", "continue").await;
    f.send("a", "thread", "alice", "later").await;
    assert_eq!(count().await, 1);
    let delivered: String = sqlx::query_scalar(
        "SELECT delivered_run_id FROM session_events WHERE external_id='previous'",
    )
    .fetch_one(&f.db)
    .await
    .unwrap();
    assert_eq!(delivered, regular);
}

#[tokio::test]
async fn confirmation_before_card_settlement_and_exhausted_retries_are_durable() {
    let f = Fixture::new().await;
    let offer = f.send("a", "thread", "alice", "查我的私聊").await;
    sqlx::query("UPDATE runs SET status='completed', completed_at=10 WHERE id=$1")
        .bind(&offer)
        .execute(&f.db)
        .await
        .unwrap();
    let mut card = CardRecord {
        channel_id: f.channel.clone(),
        run_id: offer.clone(),
        state: json!({"phase":"completed","offerShare":true,"replied":true,"cardId":"card"}),
        settled: false,
    };
    f.store.save_card(card.clone(), 10).await.unwrap();
    assert_eq!(
        f.store
            .confirm_share(&f.channel, &offer, "alice", 11)
            .await
            .unwrap(),
        ShareConfirmation::Accepted
    );
    let due = |now| f.store.share_card_updates(&f.channel, now);
    assert!(due(11).await.unwrap().is_empty());
    card.settled = true;
    f.store.save_card(card.clone(), 12).await.unwrap();
    let updates = due(12).await.unwrap();
    assert_eq!(updates.len(), 1);
    assert!(updates[0].confirmed);
    assert!(
        f.store
            .share_card_updates("other", 12)
            .await
            .unwrap()
            .is_empty()
    );
    card.state["shareRetry"] = json!({"attempts":1,"nextAt":2012});
    f.store.save_card(card.clone(), 12).await.unwrap();
    assert!(due(2011).await.unwrap().is_empty());
    assert_eq!(due(2012).await.unwrap().len(), 1);
    card.state["shareRetry"] = json!({"attempts":5,"nextAt":null});
    f.store.save_card(card, 2012).await.unwrap();
    assert!(due(999999).await.unwrap().is_empty());
    assert_eq!(
        f.store
            .confirm_share(&f.channel, &offer, "alice", 2013)
            .await
            .unwrap(),
        ShareConfirmation::AlreadyConfirmed
    );
}

#[tokio::test]
async fn activation_requires_a_current_manager_link_and_never_replays_an_unbind() {
    let f = Fixture::new().await;
    let route = f.store.group_route(&f.channel).await.unwrap();
    let activate = |id: &str| InboundMessage {
        message_id: id.into(),
        chat_id: "c".into(),
        chat_type: ChatType::Group,
        thread_id: None,
        root_id: None,
        parent_id: None,
        create_time: None,
        sender_open_id: "alice".into(),
        text: "/activate".into(),
        mentioned_open_ids: vec!["bot".into()],
        attachments: vec![],
        unsupported_type: None,
    };
    f.send("a", "first", "alice", "hello").await;
    assert!(
        !f.store
            .activate_group(&route, &activate("unknown"), 20)
            .await
            .unwrap()
    );
    let person = f.link().await;
    assert!(
        !f.store
            .activate_group(&route, &activate("ordinary"), 35)
            .await
            .unwrap()
    );
    f.store
        .change_retrieval(
            &f.space,
            "owner",
            RetrievalChange::Unlink {
                person: person.clone(),
            },
            40,
        )
        .await
        .unwrap();
    f.store
        .change_retrieval(
            &f.space,
            "owner",
            RetrievalChange::Link {
                person,
                member: Some("owner".into()),
            },
            41,
        )
        .await
        .unwrap();
    assert!(
        !f.store
            .activate_group(&route, &activate("ordinary"), 42)
            .await
            .unwrap()
    );
    f.store
        .bind_chats(&f.space, &f.channel, vec!["a".into(), "d".into()], 43)
        .await
        .unwrap();
    for id in ["yes", "yes", "again"] {
        assert!(
            f.store
                .activate_group(&route, &activate(id), 44)
                .await
                .unwrap()
        );
    }
    assert_eq!(
        f.store
            .group_route(&f.channel)
            .await
            .unwrap()
            .bound_chat_ids,
        ["a", "d", "c"]
    );
    f.store
        .bind_chats(&f.space, &f.channel, vec!["a".into()], 45)
        .await
        .unwrap();
    assert!(
        !f.store
            .activate_group(&route, &activate("yes"), 46)
            .await
            .unwrap()
    );
    let mut stale = route.clone();
    stale.space_id = "other".into();
    assert!(
        !f.store
            .activate_group(&stale, &activate("stale"), 47)
            .await
            .unwrap()
    );
    assert_eq!(
        f.store
            .group_route(&f.channel)
            .await
            .unwrap()
            .bound_chat_ids,
        ["a"]
    );
}

#[tokio::test]
async fn queued_stop_applies_only_to_the_head_and_never_to_later_work() {
    let f = Fixture::new().await;
    let first = f.send("a", "thread", "alice", "first").await;
    sqlx::query("UPDATE runs SET status='queued',worker_id=NULL WHERE id=$1")
        .bind(&first)
        .execute(&f.db)
        .await
        .unwrap();
    let next = f.send("a", "thread", "bob", "next").await;
    sqlx::query("UPDATE runs SET status='queued',worker_id=NULL WHERE id=$1")
        .bind(&next)
        .execute(&f.db)
        .await
        .unwrap();
    let stop = |id: &str| WindowStop {
        channel: f.channel.clone(),
        chat: "a".into(),
        thread: "thread".into(),
        operator: "alice".into(),
        expected_run: Some(id.into()),
        message_id: None,
    };
    assert!(
        f.store
            .stop_window(stop(&next), 21)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        f.store
            .stop_window(stop(&first), 22)
            .await
            .unwrap()
            .unwrap()
            .0,
        2
    );
    let live = f.store.live_runs(&f.channel).await.unwrap();
    assert!(live.iter().any(|r| r.run.id == first
        && r.user_initiated
        && r.run.status == meepo_core::RunStatus::Dropped));
    let later = f.send("a", "thread", "alice", "later").await;
    assert!(
        f.store
            .stop_window(stop(&first), 23)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        f.store
            .stop_window(stop(&later), 24)
            .await
            .unwrap()
            .unwrap()
            .0,
        1
    );
}

#[tokio::test]
async fn execution_history_requires_a_live_reference_and_the_bound_worker() {
    use meepo_protocol::tool::HistoryResolveParams;
    let f = Fixture::new().await;
    let previous = f.send("a", "other", "alice", "delivery proof").await;
    let run = f.send("a", "this", "bob", "lookup").await;
    let hit = f.search(&run, "proof").await.remove(0);
    let params = |id: &str| HistoryResolveParams {
        run_id: id.into(),
        dispatch_epoch: 2,
        session_ref: Some(hit["sessionRef"].as_str().unwrap().into()),
    };
    let resolve = |id: &str| f.store.history_target("w", params(id), 100);
    assert!(resolve(&previous).await.is_err());
    assert!(
        f.store
            .history_target("other", params(&run), 100)
            .await
            .is_err()
    );
    assert!(
        f.store
            .history_target("w", params(&run), 501)
            .await
            .is_err()
    );
    let bind = async |worker: &str| {
        sqlx::query("UPDATE sessions SET bound_worker_id=$1, workspace_epoch=7 WHERE id=(SELECT session_id FROM runs WHERE id=$2)").bind(worker).bind(&previous).execute(&f.db).await.unwrap()
    };
    bind("different").await;
    assert!(resolve(&run).await.unwrap().is_none());
    bind("w").await;
    let target = resolve(&run).await.unwrap().unwrap();
    assert_eq!(target.workspace_epoch, 7);
    sqlx::query("UPDATE sessions SET closed_at=99 WHERE id=$1")
        .bind(&target.session_id)
        .execute(&f.db)
        .await
        .unwrap();
    assert!(resolve(&run).await.is_err());
}

#[tokio::test]
async fn muted_discussion_is_local_and_maintenance_neither_consumes_it_nor_grants_access() {
    let f = Fixture::new().await;
    let first = f.send("a", "topic", "one", "start").await;
    let s = f
        .store
        .find_window(&f.space, &f.channel, "a", "topic")
        .await
        .unwrap()
        .unwrap();
    assert!(f.store.set_muted(&s.id, "mute", true, 10).await.unwrap());
    assert!(!f.store.set_muted(&s.id, "mute", false, 11).await.unwrap());
    for n in 0..103 {
        let text = format!("passive-{n:03}");
        let m = ChatMessage {
            direct: Some(DirectMessage {
                app_id: "app".into(),
                private: false,
                text: text.clone(),
            }),
            message_id: format!("message-{n}"),
            text,
            author_id: "two".into(),
            author_name: "User".into(),
            chat_label: None,
            sent_at: Some(12 + n),
            attachments: vec![],
        };
        f.store.record_muted(&s.id, m, 12 + n).await.unwrap();
    }
    assert_eq!(f.store.session_runs(&s.id).await.unwrap().len(), 1);
    for (mid, focus) in [("c1", "old"), ("c2", "new"), ("c1", "ignore")] {
        f.store
            .queue_compaction(&s.id, mid, focus, 120)
            .await
            .unwrap();
    }
    let runs = f.store.session_runs(&s.id).await.unwrap();
    assert_eq!(runs.len(), 2);
    let compact = runs.iter().find(|r| r.id != first).unwrap();
    assert_eq!(compact.prompt, "new");
    let snapshot = f.store.session_snapshot(&compact.id, 0, 200).await.unwrap();
    assert!(!format!("{:?}", snapshot.events).contains("passive-"));
    sqlx::query("UPDATE runs SET status='queued' WHERE id=$1")
        .bind(&first)
        .execute(&f.db)
        .await
        .unwrap();
    assert!(
        f.store
            .session_snapshot(&compact.id, 0, 200)
            .await
            .unwrap()
            .events
            .is_empty()
    );
    f.start(&first).await;
    assert!(f.store.thread_muted(&s.id).await.unwrap());
    let page = f
        .call(
            &first,
            "session_search",
            json!({"here":true,"query":"passive-000"}),
        )
        .await
        .unwrap();
    assert_eq!(page["items"][0]["text"], "passive-000");
    assert!(
        f.call(&first, "session_read", json!({"here":true,"scope":"space"}))
            .await
            .is_err()
    );
    assert!(
        f.call(&first, "session_list", json!({"here":true}))
            .await
            .is_err()
    );
    let other = f.send("a", "other", "one", "another").await;
    assert!(f.search(&other, "passive").await.is_empty());
    sqlx::query("UPDATE runs SET status='completed' WHERE session_id=$1")
        .bind(&s.id)
        .execute(&f.db)
        .await
        .unwrap();
    let next = f.send("a", "topic", "one", "next").await;
    let prompt: String = sqlx::query_scalar("SELECT prompt FROM runs WHERE id=$1")
        .bind(&next)
        .fetch_one(&f.db)
        .await
        .unwrap();
    assert!(
        prompt.contains("passive-102")
            && !prompt.contains("passive-000")
            && prompt.contains("--source messages")
    );
    assert_eq!(sqlx::query_scalar::<_,i64>("SELECT count(*) FROM session_events WHERE session_id=$1 AND history_only AND delivered_run_id IS NULL").bind(&s.id).fetch_one(&f.db).await.unwrap(),0);
}

#[path = "retrieval/accounts.rs"]
mod accounts;

#[tokio::test]
async fn two_character_search_beyond_the_single_character_budget() {
    let f = Fixture::new().await;
    f.send("a", "first", "alice", "发布窗口").await;
    sqlx::query(
        "INSERT INTO visible_messages(source_id,session_id,external_id,label,author,body,recorded_at,recorded)
        SELECT source_id,session_id,'sample-'||n,label,author,'窗口发布',recorded_at,false
        FROM visible_messages CROSS JOIN generate_series(1,2001) n",
    )
    .execute(&f.db)
    .await
    .unwrap();
    let run = f.send("a", "second", "alice", "find").await;
    assert_eq!(f.search(&run, "布窗").await.len(), 1);
    assert!(f.search(&run, "发布窗口发布").await.is_empty());
    assert!(
        f.call(&run, "session_search", json!({"query":"窗"}))
            .await
            .is_err()
    );
}

#[path = "retrieval/windows.rs"]
mod window_tests;
