//! Use the same authenticated IM intake as message retrieval.
use super::Fixture;
use meepo_protocol::tool::{AccessRequest, Operation};
use meepo_server_domain::access::*;

impl Fixture {
    async fn enroll_worker(&self) {
        sqlx::raw_sql(
            "INSERT INTO workers(id,hostname,os,arch,tags,max_slots,version,last_seen_at)
         VALUES('w','test','linux','test','[]',2,'test',1);
         INSERT INTO enrollments(id,token_hash,issued_by_user_id,worker_id,created_at)
         VALUES('e','example','owner','w',1);",
        )
        .execute(&self.db)
        .await
        .unwrap();
        sqlx::query("INSERT INTO enrollment_spaces(enrollment_id,space_id) VALUES('e',$1)")
            .bind(&self.space)
            .execute(&self.db)
            .await
            .unwrap();
    }

    async fn actor(&self, sender: &str) -> Actor {
        let identity = self
            .store
            .verified_identity(Window {
                channel: self.channel.clone(),
                app: "app".into(),
                space: self.space.clone(),
                chat: "a".into(),
                thread: true,
                direct: false,
                sender: sender.into(),
                anchor: "message".into(),
            })
            .await
            .unwrap();
        Actor {
            owner: identity.principal,
            space: self.space.clone(),
            proof: AccountProof::ExternalGeneration(identity.generation),
        }
    }
    async fn policy(&self) {
        self.store
            .change(
                Actor::manager(self.space.clone(), "owner".into()),
                "demo".into(),
                Mutation::Configure(Policy {
                    enabled: true,
                    allow_shared: true,
                    automation_only: false,
                    allow_exec: true,
                }),
                12,
            )
            .await
            .unwrap();
    }
    async fn grant(&self, a: Actor, label: &str) -> String {
        self.grant_for_client(a, label, None).await
    }
    async fn grant_for_client(&self, a: Actor, label: &str, client: Option<&str>) -> String {
        let account = Account {
            id: label.into(),
            label: label.into(),
            fields: client
                .into_iter()
                .map(|id| ("client_id".into(), id.into()))
                .collect(),
            refresh: None,
            expires: None,
        };
        self.store
            .change(a.clone(), "demo".into(), Mutation::Save(account, None), 13)
            .await
            .unwrap();
        let d = self.store.dashboard(a.clone(), 14).await.unwrap();
        let c = d
            .connections
            .into_iter()
            .find(|c| c.label == label)
            .unwrap();
        self.store
            .change(a, "demo".into(), Mutation::Grant(c.id.clone(), false), 15)
            .await
            .unwrap();
        c.id
    }
    async fn resolve(&self, run: &str) -> Decision {
        self.store
            .authorize("w".into(), request(run), vec![], None, 100)
            .await
            .unwrap()
    }
    async fn finish(&self, id: &str) {
        sqlx::query("UPDATE sessions SET anchor_message_id='anchor' WHERE id=(SELECT session_id FROM runs WHERE id=$1)").bind(id).execute(&self.db).await.unwrap();
        sqlx::query("UPDATE runs SET status='completed',completed_at=101 WHERE id=$1")
            .bind(id)
            .execute(&self.db)
            .await
            .unwrap();
    }
}
fn request(id: &str) -> AccessRequest {
    AccessRequest {
        run_id: id.into(),
        dispatch_epoch: 2,
        provider: "demo".into(),
        command: "example".into(),
        operation: Operation::Managed,
    }
}
#[tokio::test]
async fn owner_pins_fences_and_no_fallback_after_revoke() {
    let f = Fixture::new().await;
    f.policy().await;
    f.grant(Actor::manager(f.space.clone(), "owner".into()), "shared")
        .await;
    let a = f.actor("alice").await;
    let c = f.grant(a.clone(), "first").await;
    let run = f.send("a", "thread", "alice", "first turn").await;
    assert!(matches!(f.resolve(&run).await,Decision::Allow(p) if p.account.id=="first"));
    let db = &f.store;
    assert!(
        db.authorize("other".into(), request(&run), vec![], None, 99)
            .await
            .is_err()
    );
    assert!(
        db.authorize("w".into(), request(&run), vec![], None, 500)
            .await
            .is_err()
    );
    assert!(matches!(
        db.authorize("w".into(), request(&run), vec!["other".into()], None, 99)
            .await,
        Ok(Decision::Block(_))
    ));
    let mut probe = request(&run);
    probe.operation = Operation::Status;
    assert!(matches!(
        db.authorize("w".into(), probe, vec![], None, 99).await,
        Ok(Decision::Binding {
            shared: false,
            exec: false
        })
    ));
    assert!(
        db.change(
            f.actor("bob").await,
            "demo".into(),
            Mutation::Grant(c, false),
            100
        )
        .await
        .is_err()
    );
    f.grant(a.clone(), "next").await;
    assert!(matches!(f.resolve(&run).await, Decision::Block(_)));
    f.finish(&run).await;
    let other = f.send("a", "thread", "bob", "other turn").await;
    assert!(matches!(f.resolve(&other).await,Decision::Allow(p) if p.account.id=="shared"));
    let mut custom = request(&other);
    custom.operation = Operation::Exec;
    assert!(matches!(
        db.authorize("w".into(), custom, vec![], None, 99).await,
        Ok(Decision::Missing)
    ));
    f.finish(&other).await;
    db.change(a, "demo".into(), Mutation::Revoke, 105)
        .await
        .unwrap();
    let next = f.send("a", "thread", "alice", "after revocation").await;
    assert!(matches!(f.resolve(&next).await, Decision::Missing));
}
#[tokio::test]
async fn only_an_explicit_block_resumes_once_for_the_same_person() {
    let f = Fixture::new().await;
    f.policy().await;
    let db = &f.store;
    for (thread, arm) in [("skipped", false), ("blocked", true), ("superseded", true)] {
        let run = f.send("a", thread, "alice", "read").await;
        assert!(matches!(f.resolve(&run).await, Decision::Missing));
        if arm {
            let mut q = request(&run);
            q.operation = Operation::Wait;
            assert!(matches!(
                db.authorize("w".into(), q, vec![], None, 100).await,
                Ok(Decision::Missing)
            ));
        }
        f.finish(&run).await;
    }
    f.send("a", "superseded", "bob", "new goal").await;
    let due = db.advance(110).await.unwrap();
    assert_eq!(due.len(), 1);
    db.notified(due[0].run.clone()).await.unwrap();
    f.grant(f.actor("bob").await, "another").await;
    assert!(db.advance(120).await.unwrap().is_empty());
    assert_eq!(
        db.dashboard(f.actor("alice").await, 130)
            .await
            .unwrap()
            .pending,
        ["demo"]
    );
    f.grant(f.actor("alice").await, "first").await;
    for _ in 0..2 {
        assert!(db.advance(140).await.unwrap().is_empty())
    }
    let resumed: String = sqlx::query_scalar("SELECT id FROM runs WHERE status='queued'")
        .fetch_one(&f.db)
        .await
        .unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM runs WHERE status='queued'")
            .fetch_one(&f.db)
            .await
            .unwrap(),
        1
    );
    f.start(&resumed).await;
    assert!(matches!(f.resolve(&resumed).await,Decision::Allow(p) if p.account.id=="first"));
}

#[tokio::test]
async fn switching_away_from_shared_stops_only_the_switching_senders_processes() {
    use meepo_protocol::tool::AccessCheck;
    let f = Fixture::new().await;
    f.enroll_worker().await;
    f.policy().await;
    f.grant(Actor::manager(f.space.clone(), "owner".into()), "shared")
        .await;
    let mut report = AccessCheck {
        grants: vec![],
        adapters: Default::default(),
    };
    for sender in ["alice", "bob"] {
        let run = f.send("a", "thread", sender, "work").await;
        let Decision::Allow(p) = f.resolve(&run).await else {
            panic!("shared grant missing")
        };
        report.grants.push(format!("{}/{}", p.grant, run));
        f.finish(&run).await;
    }
    assert_eq!(
        f.store
            .check("w".into(), report.clone())
            .await
            .unwrap()
            .len(),
        2
    );
    f.grant(f.actor("alice").await, "personal").await;
    let live = f.store.check("w".into(), report.clone()).await.unwrap();
    assert_eq!(live.len(), 1);
    assert_eq!(live[0].handle, report.grants[1]);
}

#[tokio::test]
async fn binding_probes_never_arm_waits_or_record_usage_and_require_the_lease() {
    let f = Fixture::new().await;
    f.policy().await;
    let run = f.send("a", "thread", "alice", "inspect").await;
    let mut probe = request(&run);
    probe.operation = Operation::Status;
    assert!(matches!(
        f.store
            .authorize("w".into(), probe.clone(), vec![], None, 99)
            .await,
        Ok(Decision::Missing)
    ));
    for table in ["access_pending", "access_audit"] {
        assert_eq!(
            sqlx::query_scalar::<_, i64>(&format!("SELECT count(*) FROM {table}"))
                .fetch_one(&f.db)
                .await
                .unwrap(),
            0
        );
    }
    let mut wait = probe.clone();
    wait.operation = Operation::Wait;
    assert!(matches!(
        f.store.authorize("w".into(), wait, vec![], None, 99).await,
        Ok(Decision::Block(_))
    ));
    f.finish(&run).await;
    assert!(
        f.store
            .authorize("w".into(), probe, vec![], None, 101)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn shared_identity_requires_the_space_switch_and_exec_is_separately_granted() {
    let f = Fixture::new().await;
    f.policy().await;
    let admin = Actor::manager(f.space.clone(), "owner".into());
    let id = f.grant(admin.clone(), "shared").await;
    let run = f.send("a", "thread", "alice", "one").await;
    let mut probe = request(&run);
    probe.operation = Operation::Status;
    assert!(matches!(
        f.store.authorize("w".into(), probe, vec![], None, 99).await,
        Ok(Decision::Binding {
            shared: true,
            exec: false
        })
    ));
    f.store
        .change(
            admin.clone(),
            "demo".into(),
            Mutation::Configure(Policy {
                enabled: true,
                allow_shared: false,
                automation_only: false,
                allow_exec: true,
            }),
            100,
        )
        .await
        .unwrap();
    assert!(matches!(f.resolve(&run).await, Decision::Missing));
    assert!(
        f.store
            .change(admin, "demo".into(), Mutation::Grant(id, false), 101)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn application_identity_tracks_channel_between_runs_only() {
    use meepo_server_domain::{ChannelInput, ChannelKind, ChannelPatch, ChannelStore};
    let f = Fixture::new().await;
    f.enroll_worker().await;
    f.policy().await;
    let run = f.send("a", "thread", "guest", "first").await;
    let mut r = request(&run);
    r.operation = Operation::Application;
    let kind = Some(ChannelKind::Feishu);
    assert!(matches!(f.resolve(&run).await, Decision::Missing));
    assert!(matches!(
        f.store
            .authorize("w".into(), r.clone(), vec![], None, 100)
            .await
            .unwrap(),
        Decision::Block(_)
    ));
    let check = |r| f.store.authorize("w".into(), r, vec![], kind, 100);
    let Decision::Application(app) = check(r.clone()).await.unwrap() else {
        panic!("expected the channel application")
    };
    assert_eq!(app.app, "app");
    let report = meepo_protocol::tool::AccessCheck {
        grants: vec![app.handle("demo", &run)],
        adapters: Default::default(),
    };
    assert!(matches!(
        f.store
            .create_channel(
                ChannelInput {
                    kind: ChannelKind::Feishu,
                    name: "second".into(),
                    space_id: f.space.clone(),
                    app_id: "new".into(),
                    app_secret: Some("secret".into()),
                    allowed_open_ids: vec![],
                    bound_chat_ids: vec![]
                },
                101
            )
            .await,
        Err(meepo_core::DomainError::Conflict(_))
    ));
    assert!(matches!(
        f.store
            .update_channel(
                &f.channel,
                ChannelPatch {
                    app_id: Some("new".into()),
                    app_secret: Some("  ".into()),
                    ..Default::default()
                },
                101
            )
            .await,
        Err(meepo_core::DomainError::Validation(_))
    ));
    f.store
        .update_channel(
            &f.channel,
            ChannelPatch {
                app_secret: Some("rotated".into()),
                ..Default::default()
            },
            101,
        )
        .await
        .unwrap();
    assert!(matches!(check(r.clone()).await.unwrap(), Decision::Application(a) if a.app == "app"));
    assert_eq!(
        f.store
            .check("w".into(), report.clone())
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        f.store
            .client(f.space.clone(), ChannelKind::Feishu)
            .await
            .unwrap()
            .secret,
        "rotated"
    );
    f.store
        .update_channel(
            &f.channel,
            ChannelPatch {
                app_id: Some("new".into()),
                app_secret: Some("replacement".into()),
                ..Default::default()
            },
            102,
        )
        .await
        .unwrap();
    assert!(matches!(
        check(r.clone()).await.unwrap(),
        Decision::Block(_)
    ));
    assert!(f.store.check("w".into(), report).await.unwrap().is_empty());
    f.finish(&run).await;
    r.run_id = f
        .send_on((&f.space, &f.channel, "new"), "a", "again", "guest", "next")
        .await;
    assert!(matches!(check(r.clone()).await.unwrap(), Decision::Application(a) if a.app == "new"));
    assert!(
        f.store
            .authorize("other".into(), r.clone(), vec![], kind, 100)
            .await
            .is_err()
    );
    f.store.delete_channel(&f.channel).await.unwrap();
    assert!(matches!(check(r).await.unwrap(), Decision::Block(_)));
}

#[tokio::test]
async fn channel_oauth_requires_the_matching_personal_grant_even_when_sharing_is_enabled() {
    let f = Fixture::new().await;
    f.policy().await;
    f.grant_for_client(
        Actor::manager(f.space.clone(), "owner".into()),
        "shared",
        Some("app"),
    )
    .await;
    f.grant_for_client(f.actor("alice").await, "old", Some("another"))
        .await;
    f.grant_for_client(f.actor("bob").await, "personal", Some("app"))
        .await;
    for sender in ["guest", "alice", "bob"] {
        let run = f.send("a", "thread", sender, "personal action").await;
        let decision = f
            .store
            .authorize(
                "w".into(),
                request(&run),
                vec![],
                Some(meepo_server_domain::ChannelKind::Feishu),
                100,
            )
            .await
            .unwrap();
        match sender {
            "guest" => assert!(matches!(decision, Decision::Missing)),
            "alice" => assert!(matches!(decision, Decision::Block(_))),
            _ => assert!(matches!(decision, Decision::Allow(p) if p.account.id == "personal")),
        }
        f.finish(&run).await;
    }
}

#[tokio::test]
async fn unattended_account_and_exec_require_separate_grants() {
    let f = Fixture::new().await;
    let a = Actor::manager(f.space.clone(), "owner".into());
    f.store
        .change(
            a.clone(),
            "demo".into(),
            Mutation::Configure(Policy {
                enabled: true,
                allow_shared: true,
                automation_only: true,
                allow_exec: true,
            }),
            12,
        )
        .await
        .unwrap();
    let id = f.grant(a.clone(), "service").await;
    f.store
        .change(a.clone(), "demo".into(), Mutation::Grant(id, true), 17)
        .await
        .unwrap();
    let run = f.send("a", "thread", "alice", "one").await;
    assert!(matches!(f.resolve(&run).await, Decision::Missing));
    let mut exec = request(&run);
    exec.operation = Operation::Exec;
    assert!(!matches!(
        f.store
            .authorize("w".into(), exec.clone(), vec![], None, 100)
            .await
            .unwrap(),
        Decision::Allow(_)
    ));
    f.finish(&run).await;
    sqlx::query("INSERT INTO runs(id,space_id,session_id,prompt,status,worker_id,dispatch_epoch,lease_expires_at,created_at,updated_at) SELECT 'automated',space_id,session_id,'task','dispatched','w',2,10000,102,102 FROM runs WHERE id=$1").bind(&run).execute(&f.db).await.unwrap();
    sqlx::query(
        "INSERT INTO event_sources(id,space_id,namespace) VALUES('demo',$1,'plugin_example')",
    )
    .bind(&f.space)
    .execute(&f.db)
    .await
    .unwrap();
    sqlx::raw_sql("INSERT INTO event_deliveries(source_id,delivery,route,busy,prompt,run_id,check_completion,created_at) VALUES('demo','message','queue','wait','task','automated',false,102); UPDATE runs SET status='running' WHERE id='automated'").execute(&f.db).await.unwrap();
    exec.run_id = "automated".into();
    assert!(matches!(
        f.store
            .authorize("w".into(), exec, vec![], None, 110)
            .await
            .unwrap(),
        Decision::Allow(_)
    ));
}

#[tokio::test]
async fn a_relay_keeps_the_personal_principal_without_falling_back_to_shared() {
    use meepo_server_domain::{
        SessionStore,
        windows::{Delivery, Letter},
    };
    let f = Fixture::new().await;
    f.policy().await;
    f.grant(Actor::manager(f.space.clone(), "owner".into()), "shared")
        .await;
    let work = f.store.create_session(&f.space, "owner", 10).await.unwrap();
    let run = f
        .send("a", "main", "alice", "ask another conversation")
        .await;
    let sender = f.context(&run).await;
    let relay = f
        .store
        .send_letter(
            &sender,
            Letter {
                target: work.id,
                message: "investigate".into(),
                delivery: Delivery::Wait,
            },
            80,
        )
        .await
        .unwrap();
    let recipient = relay["runId"].as_str().unwrap();
    f.start(recipient).await;
    assert!(!matches!(f.resolve(recipient).await, Decision::Allow(_)));
    let original =
        sqlx::query_scalar::<_, String>("SELECT principal FROM access_origins WHERE subject_id=$1")
            .bind(recipient)
            .fetch_one(&f.db)
            .await
            .unwrap();
    assert_eq!(original, f.actor("alice").await.owner);
}

#[tokio::test]
async fn matching_upstream_accounts_do_not_rotate_each_others_credentials() {
    let f = Fixture::new().await;
    f.policy().await;
    let a = f.actor("alice").await;
    let first = f.grant(a.clone(), "account").await;
    let save = |who, account: &str, replacement| {
        f.store.change(
            who,
            "demo".into(),
            Mutation::Save(
                Account {
                    id: account.into(),
                    label: "another".into(),
                    fields: Default::default(),
                    refresh: None,
                    expires: None,
                },
                replacement,
            ),
            100,
        )
    };
    save(a.clone(), "account", None).await.unwrap();
    let d = f.store.dashboard(a.clone(), 101).await.unwrap();
    assert_eq!(d.connections.len(), 2);
    assert_eq!(d.bindings[0].connection.as_ref(), Some(&first));
    let other = d
        .connections
        .iter()
        .find(|c| c.id != first)
        .unwrap()
        .id
        .clone();
    assert!(
        save(f.actor("bob").await, "account", Some(first.clone()))
            .await
            .is_err()
    );
    assert!(
        save(a.clone(), "different", Some(first.clone()))
            .await
            .is_err()
    );
    let run = f.send("a", "thread", "alice", "test").await;
    assert!(matches!(f.resolve(&run).await,Decision::Allow(p) if p.connection==first));
    save(a.clone(), "account", Some(other)).await.unwrap();
    assert!(matches!(f.resolve(&run).await,Decision::Allow(p) if p.connection==first));
    save(a, "account", Some(first)).await.unwrap();
    assert!(matches!(f.resolve(&run).await, Decision::Block(_)));
}

#[tokio::test]
async fn verified_origin_rotation_fences_old_runs_including_after_reactivation() {
    let f = Fixture::new().await;
    f.policy().await;
    let (alice, again) = tokio::join!(f.actor("alice"), f.actor("alice"));
    assert_eq!(alice.owner, again.owner);
    f.grant(alice.clone(), "personal").await;
    let run = f.send("a", "thread", "alice", "work").await;
    assert!(matches!(f.resolve(&run).await, Decision::Allow(_)));
    for disabled in [true, false] {
        sqlx::query("UPDATE external_identities SET disabled=$1 WHERE principal=$2")
            .bind(disabled)
            .bind(&alice.owner)
            .execute(&f.db)
            .await
            .unwrap();
        assert!(f.store.dashboard(alice.clone(), 100).await.is_err());
        assert!(
            f.store
                .change(alice.clone(), "demo".into(), Mutation::Revoke, 100)
                .await
                .is_err()
        );
        assert!(
            f.store
                .authorize("w".into(), request(&run), vec![], None, 100)
                .await
                .is_err()
        );
    }
    f.finish(&run).await;
    let next = f.send("a", "thread", "alice", "work again").await;
    assert!(matches!(f.resolve(&next).await, Decision::Allow(_)));
}

#[tokio::test]
async fn dual_proof_preserves_grants_fences_old_sessions_and_blocks_replay() {
    use meepo_server_domain::{MemberStore, MembershipAction, SessionStore, Turn};
    let f = Fixture::new().await;
    let (a, b) = tokio::join!(
        f.store.console_identity("directory", "subject"),
        f.store.console_identity("directory", "subject")
    );
    let login = a.unwrap();
    assert!(login == b.unwrap());
    assert!(login != f.store.console_identity("second", "subject").await.unwrap());
    f.policy().await;
    let old = f.actor("alice").await;
    let grant = f.grant(old.clone(), "first").await;
    f.store
        .associate(old.clone(), login.clone(), false)
        .await
        .unwrap();
    assert!(
        f.store
            .associate(old.clone(), login.clone(), false)
            .await
            .is_err()
    );
    assert!(f.store.dashboard(old, 100).await.is_err());
    let linked = f.actor("alice").await;
    assert_eq!(linked.owner, login.principal);
    let dashboard = f.store.dashboard(linked.clone(), 100).await.unwrap();
    assert_eq!(dashboard.connections[0].id, grant);
    f.store
        .change_membership(
            &f.space,
            "owner",
            &login.principal,
            MembershipAction::Member,
            101,
        )
        .await
        .unwrap();
    let private = f
        .store
        .create_private(&f.space, &login.principal, 102)
        .await
        .unwrap();
    let (_, run) = f
        .store
        .post_turn(
            &private.id,
            Turn::User {
                generation: Some(login.generation.clone()),
                author_id: login.principal.clone(),
                author_name: "Test".into(),
                text: "check".into(),
            },
            103,
        )
        .await
        .unwrap();
    f.start(&run.id).await;
    let requester = f
        .call(
            &run.id,
            meepo_protocol::tool::REQUESTER,
            serde_json::json!({}),
        )
        .await
        .unwrap();
    assert_eq!(requester["principal"], login.principal);
    assert_eq!(requester["source"], "console");
    assert_eq!(requester["role"], "member");
    assert!(matches!(f.resolve(&run.id).await,Decision::Allow(p) if p.account.id=="first"));
    f.finish(&run.id).await;
    assert!(
        f.call(
            &run.id,
            meepo_protocol::tool::REQUESTER,
            serde_json::json!({})
        )
        .await
        .is_err()
    );
    f.store
        .associate(linked, login.clone(), true)
        .await
        .unwrap();
    assert!(
        f.store
            .active_login(&login.principal, &login.generation)
            .await
            .unwrap()
    );
    assert!(
        meepo_server_domain::ImStore::sender_blocked(&f.store, &f.channel, "alice")
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn removing_membership_freezes_private_work_but_suspension_revokes_personal_grants() {
    use meepo_server_domain::{
        ImStore, MemberStore, MembershipAction, SessionFilter, SessionStore,
    };
    let f = Fixture::new().await;
    f.policy().await;
    let actor = f.actor("alice").await;
    f.grant(actor.clone(), "personal").await;
    let change = async |action| {
        f.store
            .change_membership(&f.space, "owner", &actor.owner, action, 100)
            .await
            .unwrap()
    };
    change(MembershipAction::Member).await;
    let private = f
        .store
        .create_private(&f.space, &actor.owner, 3)
        .await
        .unwrap();
    let second = f
        .store
        .create_private(&f.space, &actor.owner, 4)
        .await
        .unwrap();
    assert_ne!(private.id, second.id);
    let run = f.send("dm", "alice", "alice", "hello").await;
    let page = async |viewer: String| {
        f.store
            .list_sessions(viewer, &f.space, SessionFilter::default())
            .await
            .unwrap()
    };
    assert_eq!(page(actor.owner.clone()).await.open, 3);
    assert_eq!(page("owner".into()).await.open, 0);
    assert!(
        f.store
            .session_changes("owner".into(), &f.space, 0)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        f.store
            .overview("owner".into(), &f.space)
            .await
            .unwrap()
            .recent
            .is_empty()
    );
    change(MembershipAction::Remove).await;
    assert_eq!(page(actor.owner.clone()).await.open, 0);
    assert!(matches!(f.resolve(&run).await, Decision::Allow(_)));
    change(MembershipAction::Member).await;
    assert_eq!(page(actor.owner.clone()).await.open, 3);
    let stopped = change(MembershipAction::Suspend).await;
    assert_eq!(stopped.interrupted.len(), 1);
    assert!(f.store.sender_blocked(&f.channel, "alice").await.unwrap());
    assert!(f.store.dashboard(actor.clone(), 101).await.is_err());
    assert!(
        f.store
            .authorize("w".into(), request(&run), vec![], None, 101)
            .await
            .is_err()
    );
    change(MembershipAction::Restore).await;
    assert!(!f.store.sender_blocked(&f.channel, "alice").await.unwrap());
    assert_eq!(page(actor.owner.clone()).await.open, 0);
    assert_eq!(
        f.store
            .dashboard(actor.clone(), 102)
            .await
            .unwrap()
            .connections
            .len(),
        1
    );
    let next = f.send("dm", "alice", "alice", "hello again").await;
    assert!(!matches!(f.resolve(&next).await, Decision::Allow(_)));
}
