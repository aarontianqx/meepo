use super::*;
use meepo_core::{ScheduleAction, ScheduleStatus, ScheduleTiming};
use meepo_server_domain::windows::{Delivery, Handover, Letter, WindowChange};

impl Fixture {
    pub(super) async fn context(&self, run: &str) -> RunContext {
        let session_id = sqlx::query_scalar("SELECT session_id FROM runs WHERE id=$1")
            .bind(run)
            .fetch_one(&self.db)
            .await
            .unwrap();
        RunContext {
            run_id: run.into(),
            space_id: self.space.clone(),
            session_id: Some(session_id),
            ticket_id: None,
            author_id: None,
            call_key: "call".into(),
        }
    }
    async fn address(&self, c: &RunContext) -> String {
        self.store
            .session_item(c.session_id.as_ref().unwrap())
            .await
            .unwrap()
            .window_id
    }
    async fn mail(
        &self,
        c: &RunContext,
        target: &str,
        delivery: Delivery,
    ) -> Result<Value, DomainError> {
        self.store
            .send_letter(
                c,
                Letter {
                    target: target.into(),
                    delivery,
                    message: "check and report".into(),
                },
                80,
            )
            .await
    }
}
#[tokio::test]
async fn exact_private_reply_is_bound_to_the_receiving_turn() {
    let f = Fixture::new().await;
    let a = f
        .context(&f.send("dm", "alice", "alice", "request").await)
        .await;
    let b = f.context(&f.send("b", "work", "bob", "task").await).await;
    let private = f.address(&a).await;
    let group = f.address(&b).await;
    assert!(f.mail(&b, &private, Delivery::Wait).await.is_err());
    assert!(f.store.im_destination(&b, &private).await.is_err());
    assert!(f.store.im_destination(&a, &group).await.is_ok());
    assert!(
        !f.store
            .destinations(&b, String::new())
            .await
            .unwrap()
            .to_string()
            .contains(&private)
    );
    let skip = f.mail(&a, &group, Delivery::IfIdle).await.unwrap();
    assert_eq!(skip["status"], "skipped");
    let mut send = a.clone();
    send.call_key = "dispatch".into();
    let result = f.mail(&send, &group, Delivery::Steer).await.unwrap();
    assert_eq!(
        result,
        f.mail(&send, &group, Delivery::Steer).await.unwrap()
    );
    let run = result["runId"].as_str().unwrap();
    f.start(run).await;
    let mut reply = f.context(run).await;
    assert!(f.mail(&reply, &private, Delivery::Wait).await.is_err());
    let id = a.session_id.as_ref().unwrap();
    assert_eq!(
        f.mail(&reply, id, Delivery::Wait).await.unwrap()["status"],
        "queued"
    );
    f.store.close_session(id, 90).await.unwrap();
    reply.call_key = "late".into();
    assert!(matches!(
        f.mail(&reply, id, Delivery::Wait).await,
        Err(DomainError::Conflict(_))
    ));
    assert!(f.mail(&reply, &private, Delivery::Wait).await.is_err());
}
#[tokio::test]
async fn delivery_to_an_address_opens_once_and_respects_archive_and_links() {
    let f = Fixture::new().await;
    let mut c = f
        .context(&f.send("a", "discussion", "alice", "delegate").await)
        .await;
    let origin = f.address(&c).await;
    let work = f.store.create_session(&f.space, "owner", 12).await.unwrap();
    let id = f.store.session_item(&work.id).await.unwrap().window_id;
    let update = async |w: &str, revision, op| {
        f.store
            .windows("owner".into(), &f.space, Some((w.into(), revision, op)), 60)
            .await
    };
    update(
        &origin,
        1,
        WindowChange::Edit {
            title: "Discussion".into(),
            description: String::new(),
            links: vec![id.clone()],
        },
    )
    .await
    .unwrap();
    assert_eq!(
        f.store.destinations(&c, id.clone()).await.unwrap()["windows"][0]["linked"],
        true
    );
    f.store.close_session(&work.id, 28).await.unwrap();
    assert!(f.mail(&c, &work.id, Delivery::Wait).await.is_err());
    let result = f.mail(&c, &id, Delivery::Wait).await.unwrap();
    let active = f.context(result["runId"].as_str().unwrap()).await;
    assert_ne!(active.session_id.as_deref(), Some(work.id.as_str()));
    assert_eq!(f.address(&active).await, id);
    update(&id, 1, WindowChange::Archive).await.unwrap();
    assert_eq!(f.mail(&c, &id, Delivery::Wait).await.unwrap(), result);
    c.call_key = "retry".into();
    assert!(f.mail(&c, &id, Delivery::Wait).await.is_err());
    let (items, _) = update(&id, 2, WindowChange::Restore).await.unwrap();
    assert!(items.iter().any(|w| w.id == id && w.session_id.is_none()));
    assert_eq!(
        f.mail(&c, &id, Delivery::Wait).await.unwrap()["status"],
        "queued"
    );
}
#[tokio::test]
async fn personal_rule_survives_reset_and_handover_severs_personal_access() {
    let f = Fixture::new().await;
    let c = f
        .context(&f.send("dm", "alice", "alice", "personal input").await)
        .await;
    let w = f.address(&c).await;
    let s = f
        .store
        .create_schedule_as(
            NewSchedule {
                space_id: f.space.clone(),
                action: ScheduleAction::ResumeWindow {
                    window_id: w.clone(),
                    prompt: "check".into(),
                },
                timing: ScheduleTiming::Interval { seconds: 120 },
                policy: Default::default(),
                created_by_user_id: "alice".into(),
            },
            20,
            Initiator::Run(c.run_id),
        )
        .await
        .unwrap();
    assert!(!s.team);
    f.store
        .close_session(c.session_id.as_ref().unwrap(), 30)
        .await
        .unwrap();
    let a = f.send("a", "other", "alice", "list").await;
    let b = f.send("b", "second", "bob", "list").await;
    assert_eq!(
        f.store.managed_schedules(&a, "mine").await.unwrap().len(),
        1
    );
    assert!(
        f.store
            .managed_schedules(&b, "manageable")
            .await
            .unwrap()
            .is_empty()
    );
    let fire = |revision, fired_at, expected_last_fired_at| Fire {
        revision,
        schedule_id: s.id.clone(),
        fired_at,
        expected_last_fired_at,
        scheduled_at: fired_at,
        status_after: ScheduleStatus::Active,
        coalesced_count: 1,
        cursor: fired_at,
    };
    let Fired::Turn(first) = f
        .store
        .fire_schedule(fire(s.revision, 50, None))
        .await
        .unwrap()
    else {
        panic!()
    };
    f.start(&first.id).await;
    let rev = f.store.get_schedule(&s.id).await.unwrap().revision;
    let bob = f.context(&f.send("dm", "bob", "bob", "hello").await).await;
    let other = f.address(&bob).await;
    for invalid in [other, "win_missing".into()] {
        assert!(
            f.store
                .transfer(
                    &s.id,
                    "owner",
                    Handover {
                        revision: rev,
                        report_to: Some(invalid),
                        summary: None,
                    },
                    54
                )
                .await
                .is_err()
        );
    }
    let handover = f
        .store
        .transfer(
            &s.id,
            "owner",
            Handover {
                revision: rev,
                report_to: Some(w),
                summary: Some("new instructions".into()),
            },
            55,
        )
        .await
        .unwrap();
    assert!(handover.team);
    assert!(
        f.store
            .managed_schedules(&a, "mine")
            .await
            .unwrap()
            .is_empty()
    );
    let Fired::Turn(second) = f
        .store
        .fire_schedule(fire(handover.revision, 60, Some(50)))
        .await
        .unwrap()
    else {
        panic!()
    };
    assert_ne!(first.session_id, second.session_id);
    assert!(
        second.prompt.contains("new instructions") && !second.prompt.contains("personal input")
    );
    assert!(sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM access_origins WHERE subject_id=$1) AND NOT EXISTS(SELECT FROM access_origins WHERE subject_id=$2)").bind(first.id).bind(second.id).fetch_one(&f.db).await.unwrap());
    let ScheduleAction::ResumeWindow { window_id, .. } = handover.action else {
        panic!()
    };
    f.store
        .windows(
            "owner".into(),
            &f.space,
            Some((window_id, 1, WindowChange::Archive)),
            70,
        )
        .await
        .unwrap();
    assert_eq!(
        f.store.get_schedule(&s.id).await.unwrap().status,
        ScheduleStatus::Paused
    );
}

#[tokio::test]
async fn repeated_automated_round_trips_pause_without_capping_new_work() {
    let f = Fixture::new().await;
    let mut first = f
        .context(&f.send("a", "first", "alice", "request").await)
        .await;
    let second = f
        .context(&f.send("b", "second", "bob", "request").await)
        .await;
    let a = f.address(&first).await;
    let b = f.address(&second).await;
    for i in 0..6 {
        let target = if i % 2 == 0 { &b } else { &a };
        let result = f.mail(&first, target, Delivery::Wait).await.unwrap();
        assert_eq!(result["status"], "queued");
        let id = result["runId"].as_str().unwrap();
        f.start(id).await;
        first = f.context(id).await;
    }
    assert_eq!(
        f.mail(&first, &b, Delivery::Wait).await.unwrap()["status"],
        "loop_paused"
    );
    first.call_key = "new".into();
    let letter = Letter {
        target: b,
        message: "new evidence".into(),
        delivery: Delivery::Wait,
    };
    assert_eq!(
        f.store.send_letter(&first, letter, 90).await.unwrap()["status"],
        "queued"
    );
}

#[tokio::test]
async fn private_links_stay_hidden_and_foreign_targets_cannot_be_linked() {
    let f = Fixture::new().await;
    let alice = f
        .context(&f.send("dm", "alice", "alice", "start").await)
        .await;
    let group = f.context(&f.send("a", "thread", "bob", "hi").await).await;
    let src = f.address(&group).await;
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
        .unwrap();
    let dest = f
        .store
        .create_session(&other.id, "owner", 10)
        .await
        .unwrap();
    let foreign = f.store.session_item(&dest.id).await.unwrap().window_id;
    let link = async |id: String| {
        f.store
            .windows(
                "owner".into(),
                &f.space,
                Some((
                    src.clone(),
                    1,
                    WindowChange::Edit {
                        title: "group".into(),
                        description: String::new(),
                        links: vec![id],
                    },
                )),
                50,
            )
            .await
    };
    assert!(link(foreign.clone()).await.is_err());
    assert!(f.mail(&group, &foreign, Delivery::Wait).await.is_err());
    assert!(f.mail(&group, &dest.id, Delivery::Wait).await.is_err());
    let private = f.address(&alice).await;
    assert!(link(private.clone()).await.is_err());
    assert!(
        !f.store
            .destinations(&group, String::new())
            .await
            .unwrap()
            .to_string()
            .contains(&private)
    );
}
