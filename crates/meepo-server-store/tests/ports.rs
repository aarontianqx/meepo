//! The PostgreSQL store through its ports: ownership, fencing, claiming, leases and affinity.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;
use meepo_core::{DomainError, Run, RunStatus};
use meepo_protocol::dispatch::{ModelKind, RejectReason};
use meepo_protocol::events::{CanonicalEvent, SequencedEvent};
use meepo_protocol::handshake::ReconcileRun;
use meepo_protocol::limits::MESSAGE_TEXT_BYTES;
use meepo_protocol::reasoning::ReasoningEffort;
use meepo_server_domain::{
    EnrollmentStore, ExpiredOutcome, FrozenIdentity, ImStore, IssueEnrollment, ModelChoice,
    ModelInput, NewSpace, PromptOrigin, ProviderInput, RegistryStore, SessionStore, SpaceStore,
    SpaceUpdate, Turn, WorkerInfo, WorkerStore, hash_token,
};
use meepo_server_store::{PgStore, SecretKey};
use serde_json::json;
use support::TestDb;

const LEASE: i64 = 45_000;

struct Fixture {
    _dir: TestDb,
    store: PgStore,
    space_id: String,
    session_id: String,
}

async fn fixture(with_model: bool) -> Fixture {
    let dir = TestDb::new().await;
    let store = open(&dir.url, KEY).await;
    let space = new_space(&store, "space").await;
    if with_model {
        provider(&store, &space.id, "p", "sk-test").await;
        store.upsert_model(model("m", "p"), 0).await.unwrap();
        choose(&store, &space.id, "m").await;
    }
    let session = new_session(&store, &space.id, 0).await;
    Fixture {
        _dir: dir,
        store,
        space_id: space.id,
        session_id: session.id,
    }
}

const KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

async fn open(path: &str, key: &str) -> PgStore {
    PgStore::open(path, SecretKey::parse(key).unwrap())
        .await
        .unwrap()
        .with_recovery(0)
}

async fn provider(store: &PgStore, space: &str, id: &str, api_key: &str) {
    store
        .upsert_provider(
            ProviderInput {
                id: id.to_owned(),
                name: format!("Provider {id}"),
                kind: ModelKind::Openai,
                base_url: "https://example.invalid".to_owned(),
            },
            0,
        )
        .await
        .unwrap();
    store
        .set_provider_key(
            space,
            id,
            "owner",
            Some(meepo_server_domain::ProviderKeyInput {
                kind: ModelKind::Openai,
                base_url: "https://example.invalid".to_owned(),
                api_key: api_key.to_owned(),
            }),
        )
        .await
        .unwrap();
}

fn model(id: &str, provider_id: &str) -> ModelInput {
    ModelInput {
        id: id.to_owned(),
        provider_id: provider_id.to_owned(),
        model: id.to_owned(),
        image_input: None,
        context_window: Some(8192),
        max_tokens: Some(1024),
        reasoning_efforts: None,
        default_effort: None,
        is_default: None,
    }
}

async fn choose(store: &PgStore, space_id: &str, model_id: &str) {
    let choice = ModelChoice {
        model_id: Some(model_id.to_owned()),
        thinking_level: None,
    };
    store.set_space_model(space_id, Some(choice)).await.unwrap();
}

fn info(worker_id: &str, slots: u32) -> WorkerInfo {
    WorkerInfo {
        worker_id: worker_id.to_owned(),
        hostname: "h".to_owned(),
        os: "linux".to_owned(),
        arch: "x86_64".to_owned(),
        tags: vec![],
        max_slots: slots,
        version: meepo_protocol::limits::BUILD_ID.to_owned(),
    }
}

/// Enrolls and authenticates `worker_id` for the fixture's space.
async fn enroll(f: &Fixture, worker_id: &str, slots: u32) {
    let token = format!("token-{worker_id}");
    issue(&f.store, &f.space_id, &hash_token(&token)).await;
    f.store
        .authenticate_worker(&hash_token(&token), &info(worker_id, slots), 0)
        .await
        .unwrap();
}

fn started(worker: &str) -> SequencedEvent {
    let event = CanonicalEvent::RunStarted {
        worker_id: worker.to_owned(),
        session_id: None,
        ticket_id: None,
    };
    SequencedEvent { seq: 1, event }
}

fn text(seq: u64, content: &str) -> SequencedEvent {
    SequencedEvent {
        seq,
        event: CanonicalEvent::AssistantText {
            content: content.to_owned(),
        },
    }
}

fn completed(seq: u64) -> SequencedEvent {
    SequencedEvent {
        seq,
        event: CanonicalEvent::RunCompleted {
            silent: false,
            result_summary: None,
            usage: None,
        },
    }
}

async fn post(f: &Fixture, text: &str, now: i64) -> Run {
    say(&f.store, &f.session_id, text, now).await.unwrap().1
}

async fn say(
    store: &PgStore,
    session_id: &str,
    text: &str,
    now: i64,
) -> Result<(meepo_core::SessionEvent, Run), DomainError> {
    let turn = Turn::User {
        generation: None,
        text: text.to_owned(),
        author_id: "u1".to_owned(),
        author_name: "U1".to_owned(),
    };
    store.post_turn(session_id, turn, now).await
}

async fn new_space(store: &PgStore, name: &str) -> meepo_core::Space {
    let input = NewSpace {
        name: name.to_owned(),
        ..NewSpace::default()
    };
    let space = store.create_space("owner", input, 0).await.unwrap();
    for user in ["u1", "u2"] {
        meepo_server_domain::MemberStore::add_member(store, &space.id, user, 0)
            .await
            .unwrap();
    }
    space
}

async fn new_session(store: &PgStore, space_id: &str, now: i64) -> meepo_core::Session {
    store.create_session(space_id, "u1", now).await.unwrap()
}

async fn issue(store: &PgStore, space_id: &str, hash: &str) {
    let input = IssueEnrollment {
        space_ids: vec![space_id.to_owned()],
        issued_by: "owner".to_owned(),
        label: None,
        expires_at: None,
    };
    store.issue_enrollment(input, hash, 0).await.unwrap();
}

async fn claim_one(f: &Fixture, worker: &str, now: i64) -> Run {
    let mut claimed = f.store.claim_runs(worker, LEASE, now).await.unwrap();
    assert_eq!(claimed.len(), 1, "expected exactly one claim");
    claimed.remove(0).run
}

mod authentication {
    use super::*;

    #[tokio::test]
    async fn a_token_binds_to_the_first_worker_that_uses_it() {
        let f = fixture(true).await;
        let hash = hash_token("secret");
        issue(&f.store, &f.space_id, &hash).await;

        let grant = f
            .store
            .authenticate_worker(&hash, &info("w1", 2), 1)
            .await
            .unwrap();
        assert_eq!(grant.space_ids, std::slice::from_ref(&f.space_id));
        assert!(f.store.token_is_valid(&hash, "w1", 0).await.unwrap());
        assert!(!f.store.token_is_valid(&hash, "w2", 0).await.unwrap());

        let other = f.store.authenticate_worker(&hash, &info("w2", 2), 2).await;
        assert!(matches!(other, Err(DomainError::Unauthorized(_))));
        let unknown = f
            .store
            .authenticate_worker(&hash_token("nope"), &info("w1", 2), 2)
            .await;
        assert!(matches!(unknown, Err(DomainError::Unauthorized(_))));
    }

    #[tokio::test]
    async fn a_worker_id_cannot_be_bound_to_two_tokens() {
        let f = fixture(true).await;
        enroll(&f, "w1", 1).await;
        let second = hash_token("second");
        issue(&f.store, &f.space_id, &second).await;
        let result = f
            .store
            .authenticate_worker(&second, &info("w1", 1), 1)
            .await;
        assert!(matches!(result, Err(DomainError::Unauthorized(_))));
    }
}

mod claiming {
    async fn dispatch(f: &Fixture, now: i64) -> meepo_protocol::dispatch::DispatchTarget {
        let mut claims = f.store.claim_runs("w1", LEASE, now).await.unwrap();
        assert_eq!(claims.len(), 1);
        let request = meepo_server_domain::build_dispatch(claims.remove(0), vec![], now).unwrap();
        f.store
            .finalize_dispatch(request, now)
            .await
            .unwrap()
            .unwrap()
            .target
    }

    use super::*;

    #[tokio::test]
    async fn a_run_without_a_configured_model_fails_instead_of_waiting_forever() {
        let f = fixture(false).await;
        enroll(&f, "w1", 1).await;
        let run = post(&f, "hi", 1).await;
        assert!(f.store.claim_runs("w1", LEASE, 2).await.unwrap().is_empty());
        let run = f.store.get_run(&run.id).await.unwrap();
        assert_eq!(
            (run.status, run.error_code.as_deref()),
            (RunStatus::Failed, Some("no_model_configured"))
        );
    }

    #[tokio::test]
    async fn a_blank_or_oversized_message_is_refused_before_it_can_become_a_run() {
        let f = fixture(true).await;
        let blank = say(&f.store, &f.session_id, "  \n", 1).await;
        assert!(matches!(blank, Err(DomainError::Validation(_))));
        let huge = "x".repeat(MESSAGE_TEXT_BYTES + 1);
        let oversized = say(&f.store, &f.session_id, &huge, 1).await;
        assert!(matches!(oversized, Err(DomainError::PayloadTooLarge(_))));
        assert!(
            f.store
                .session_events(&f.session_id, 0, 100)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn a_session_runs_one_turn_at_a_time_and_slots_bound_the_total() {
        let f = fixture(true).await;
        enroll(&f, "w1", 4).await;
        let first = post(&f, "one", 1).await;

        let claimed = claim_one(&f, "w1", 3).await;
        assert_eq!(
            (claimed.id.as_str(), claimed.dispatch_epoch),
            (first.id.as_str(), 1)
        );
        let second = post(&f, "two", 4).await;
        assert!(
            f.store.claim_runs("w1", LEASE, 4).await.unwrap().is_empty(),
            "same session is busy"
        );

        f.store
            .append_events("w1", &first.id, 1, vec![started("w1"), completed(2)], 5)
            .await
            .unwrap();
        assert_eq!(claim_one(&f, "w1", 6).await.id, second.id);

        let other = new_session(&f.store, &f.space_id, 0).await;
        say(&f.store, &other.id, "x", 7).await.unwrap();
        let third = f.store.claim_runs("w1", LEASE, 8).await.unwrap();
        assert_eq!(third.len(), 1, "a second session can run in parallel");
    }

    #[tokio::test]
    async fn merged_chat_inputs_keep_their_history_and_attachments_across_redispatch() {
        use meepo_protocol::dispatch::{Attachment, DispatchTarget, MediaKind};
        use meepo_server_domain::{ChatMessage, HistoryEntry, OpenWindow};
        let f = fixture(true).await;
        enroll(&f, "w1", 4).await;
        f._dir.bind(&f.space_id, "ch").await;
        let session = f
            .store
            .open_window(
                OpenWindow {
                    space_id: f.space_id.clone(),
                    channel_id: "ch".into(),
                    chat_id: "chat".into(),
                    thread_id: "t".into(),
                    kind: meepo_core::SessionKind::Thread,
                    anchor_message_id: Some("anchor".into()),
                    prewarm_card_id: None,
                },
                0,
            )
            .await
            .unwrap();
        let attachment = Attachment {
            message_id: "om_file".into(),
            file_key: "key".into(),
            kind: MediaKind::File,
            file_name: Some("data.csv".into()),
        };
        let message = |id: &str, attachments| ChatMessage {
            direct: None,
            message_id: id.into(),
            text: "read".into(),
            author_id: "u".into(),
            author_name: "User".into(),
            sent_at: None,
            chat_label: None,
            attachments,
        };
        let first = f
            .store
            .post_chat_turn("ch", &session.id, message("om_text", vec![]), 1)
            .await
            .unwrap()
            .unwrap();
        f.store
            .append_history(
                &session.id,
                vec![HistoryEntry {
                    external_id: "note".into(),
                    kind: "system_note".into(),
                    payload: serde_json::json!({"content":"between inputs"}),
                }],
                1,
            )
            .await
            .unwrap();
        f.store
            .post_chat_turn(
                "ch",
                &session.id,
                message("om_file", vec![attachment.clone()]),
                2,
            )
            .await
            .unwrap();
        let reference = attachment.reference();
        let channel = || f.store.run_attachment(&first.id, &reference);
        assert!(channel().await.unwrap().is_none());
        let DispatchTarget::Turn { prompt, .. } = dispatch(&f, 60_002).await else {
            panic!()
        };
        assert_eq!(prompt.matches(" time=").count(), 1);
        assert!(prompt.contains("message_id=\"om_text\" time="));
        assert_eq!(channel().await.unwrap().unwrap().0, "ch");
        f.store
            .release_rejected("w1", &first.id, 1, RejectReason::Draining, 60_003)
            .await
            .unwrap();
        let DispatchTarget::Turn {
            prompt,
            attachments,
            merged_source_ids,
            ..
        } = dispatch(&f, 60_004).await
        else {
            panic!()
        };
        assert_eq!(prompt.matches(" time=").count(), 2);
        assert_eq!(prompt.matches("[queued message").count(), 2);
        assert_eq!(prompt.matches("between inputs").count(), 1);
        assert!(prompt.contains("[queued message 2]\nbetween inputs"));
        assert_eq!(merged_source_ids, ["om_text", "om_file"]);
        assert_eq!(attachments, [attachment]);
        f.store
            .append_events("w1", &first.id, 2, vec![started("w1")], 60_005)
            .await
            .unwrap();
        f.store
            .post_chat_turn("ch", &session.id, message("om_new", vec![]), 60_006)
            .await
            .unwrap();
        let pull = |now| {
            f.store.take_input(
                "w1",
                meepo_protocol::notice::TakeInputParams {
                    finishing: false,
                    run_id: first.id.clone(),
                    dispatch_epoch: 2,
                    batch_id: "batch".into(),
                },
                now,
            )
        };
        let steering = pull(60_007).await.unwrap();
        assert_eq!(steering.len(), 1);
        assert!(steering[0].contains("message_id=\"om_new\" time="));
        assert_eq!(pull(60_008).await.unwrap(), steering);
    }

    #[tokio::test]
    async fn escaped_bytes_limit_merging_without_skipping_the_head() {
        use meepo_protocol::dispatch::DispatchTarget;
        let f = fixture(true).await;
        enroll(&f, "w1", 1).await;
        let escaped = "\u{0001}".repeat(100_000);
        post(&f, &escaped, 1).await;
        post(&f, "fits", 2).await;
        let large = post(&f, &escaped, 3).await;
        let small = post(&f, "wait", 4).await;
        let DispatchTarget::Turn {
            merged_source_ids,
            more_queued,
            prompt,
            ..
        } = dispatch(&f, 5).await
        else {
            panic!()
        };
        assert!(more_queued && prompt.ends_with("fits"));
        assert_eq!(merged_source_ids.len(), 2);
        for id in [large.id, small.id] {
            assert_eq!(
                f.store.get_run(&id).await.unwrap().status,
                RunStatus::Queued
            );
        }
    }

    #[tokio::test]
    async fn an_input_batch_replays_only_its_own_sources() {
        use meepo_protocol::notice::TakeInputParams;
        let f = fixture(true).await;
        enroll(&f, "w1", 1).await;
        let first = post(&f, "start", 1).await;
        dispatch(&f, 2).await;
        f.store
            .append_events("w1", &first.id, 1, vec![started("w1")], 3)
            .await
            .unwrap();
        let pull = |batch: &str| {
            f.store.take_input(
                "w1",
                TakeInputParams {
                    finishing: false,
                    run_id: first.id.clone(),
                    dispatch_epoch: 1,
                    batch_id: batch.into(),
                },
                10,
            )
        };
        let pending = |worker: &str| {
            let worker = worker.to_string();
            let request = meepo_protocol::notice::InputPendingParams {
                run_id: first.id.clone(),
                dispatch_epoch: 1,
            };
            let store = &f.store;
            async move { store.input_pending(&worker, request, 10).await }
        };
        assert!(!pending("w1").await.unwrap());
        let correction = post(&f, "correction", 4).await;
        assert!(pending("other").await.is_err());
        assert!(pending("w1").await.unwrap());
        assert!(pending("w1").await.unwrap());
        assert_eq!(
            f.store.get_run(&correction.id).await.unwrap().status,
            RunStatus::Queued
        );
        let batch = pull("a").await.unwrap();
        assert!(!pending("w1").await.unwrap());
        assert_eq!(batch.len(), 1);
        post(&f, "more", 5).await;
        assert_eq!(pull("a").await.unwrap(), batch);
        let later = pull("b").await.unwrap();
        assert_eq!(later.len(), 1);
        assert!(later[0].contains("more"));
        assert!(pull("c").await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn queued_turns_are_answered_together_by_the_oldest_of_them() {
        let f = fixture(true).await;
        enroll(&f, "w1", 4).await;
        let first = post(&f, "one", 1).await;
        let second = post(&f, "two", 2).await;
        let third = post(&f, "three", 3).await;

        let meepo_protocol::dispatch::DispatchTarget::Turn {
            prompt,
            merged_source_ids,
            ..
        } = dispatch(&f, 4).await
        else {
            panic!()
        };
        assert!(
            prompt.starts_with("[queued message 1]")
                && prompt.contains("two")
                && prompt.ends_with("three"),
            "{prompt}"
        );
        let sources = &merged_source_ids;
        assert_eq!(
            sources,
            &[first.id.clone(), second.id.clone(), third.id.clone()]
        );

        for id in [&second.id, &third.id] {
            let run = f.store.get_run(id).await.unwrap();
            assert_eq!(run.status, RunStatus::Merged);
            assert_eq!(run.merged_into_run_id.as_deref(), Some(first.id.as_str()));
        }
        // Nothing is left to dispatch behind the survivor.
        f.store
            .append_events("w1", &first.id, 1, vec![started("w1"), completed(2)], 5)
            .await
            .unwrap();
        assert!(f.store.claim_runs("w1", LEASE, 6).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn distinct_senders_never_share_a_dispatch_or_input_batch() {
        let f = fixture(true).await;
        enroll(&f, "w1", 4).await;
        let from = |author: &str, text: &str| Turn::User {
            generation: None,
            text: text.to_owned(),
            author_id: author.to_owned(),
            author_name: author.to_owned(),
        };
        let (_, first) = f
            .store
            .post_turn(&f.session_id, from("u1", "one"), 1)
            .await
            .unwrap();
        let (_, second) = f
            .store
            .post_turn(&f.session_id, from("u2", "two"), 2)
            .await
            .unwrap();
        let meepo_protocol::dispatch::DispatchTarget::Turn {
            more_queued,
            merged_source_ids,
            ..
        } = dispatch(&f, 3).await
        else {
            panic!()
        };
        assert!(more_queued);
        assert_eq!(merged_source_ids, std::slice::from_ref(&first.id));
        assert_eq!(
            f.store.get_run(&second.id).await.unwrap().status,
            RunStatus::Queued
        );
        f.store
            .append_events("w1", &first.id, 1, vec![started("w1")], 4)
            .await
            .unwrap();
        assert!(
            !f.store
                .input_pending(
                    "w1",
                    meepo_protocol::notice::InputPendingParams {
                        run_id: first.id.clone(),
                        dispatch_epoch: 1,
                    },
                    5
                )
                .await
                .unwrap()
        );
        let request = meepo_protocol::notice::TakeInputParams {
            finishing: false,
            run_id: first.id,
            dispatch_epoch: 1,
            batch_id: "one".into(),
        };
        assert!(
            f.store
                .take_input("w1", request, 5)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn a_session_stays_on_the_worker_that_started_it() {
        let f = fixture(true).await;
        enroll(&f, "w1", 1).await;
        enroll(&f, "w2", 1).await;
        let first = post(&f, "one", 1).await;
        claim_one(&f, "w1", 2).await;
        f.store
            .append_events("w1", &first.id, 1, vec![started("w1"), completed(2)], 3)
            .await
            .unwrap();

        post(&f, "two", 4).await;
        assert!(f.store.claim_runs("w2", LEASE, 5).await.unwrap().is_empty());
        assert_eq!(
            claim_one(&f, "w1", 6).await.worker_id.as_deref(),
            Some("w1")
        );
    }

    #[tokio::test]
    async fn a_worker_only_gets_runs_of_the_spaces_it_serves() {
        let f = fixture(true).await;
        enroll(&f, "w1", 1).await;
        let other_space = new_space(&f.store, "other").await;
        let other_session = new_session(&f.store, &other_space.id, 0).await;
        say(&f.store, &other_session.id, "x", 1).await.unwrap();
        assert!(f.store.claim_runs("w1", LEASE, 2).await.unwrap().is_empty());
    }
}

mod events {
    use super::*;

    #[tokio::test]
    async fn events_are_durable_idempotent_and_project_the_transcript() {
        let f = fixture(true).await;
        enroll(&f, "w1", 1).await;
        let run = post(&f, "hi", 1).await;
        claim_one(&f, "w1", 2).await;

        let batch = vec![started("w1"), text(2, "hello")];
        assert_eq!(
            f.store
                .append_events("w1", &run.id, 1, batch.clone(), 3)
                .await
                .unwrap()
                .acked_through,
            2
        );
        assert_eq!(
            f.store
                .append_events("w1", &run.id, 1, batch, 4)
                .await
                .unwrap()
                .acked_through,
            2,
            "duplicate"
        );
        assert_eq!(
            f.store
                .append_events("w1", &run.id, 1, vec![completed(3)], 5)
                .await
                .unwrap()
                .acked_through,
            3
        );

        let stored = f.store.run_events(&run.id).await.unwrap();
        assert_eq!(stored.iter().map(|e| e.seq).collect::<Vec<_>>(), [1, 2, 3]);
        let transcript = f.store.session_events(&f.session_id, 0, 100).await.unwrap();
        assert_eq!(
            transcript
                .iter()
                .map(|e| e.kind.as_str())
                .collect::<Vec<_>>(),
            [
                "user_message",
                "run_started",
                "assistant_text",
                "run_completed"
            ]
        );
        assert_eq!(
            transcript.iter().map(|e| e.seq).collect::<Vec<_>>(),
            [1, 2, 3, 4]
        );
        assert_eq!(transcript[2].payload["content"], "hello");
        assert_eq!(
            f.store.get_run(&run.id).await.unwrap().status,
            RunStatus::Completed
        );
    }

    #[tokio::test]
    async fn a_failed_batch_leaves_nothing_behind() {
        let f = fixture(true).await;
        enroll(&f, "w1", 1).await;
        let run = post(&f, "hi", 1).await;
        claim_one(&f, "w1", 2).await;
        // The second event is a gap relative to the first, so the whole batch is rejected.
        let result = f
            .store
            .append_events("w1", &run.id, 1, vec![started("w1"), text(3, "x")], 3)
            .await;
        assert!(matches!(result, Err(DomainError::Validation(_))));
        assert!(f.store.run_events(&run.id).await.unwrap().is_empty());
        assert_eq!(
            f.store.get_run(&run.id).await.unwrap().status,
            RunStatus::Dispatched
        );
    }

    #[tokio::test]
    async fn another_worker_or_a_stale_epoch_is_fenced() {
        let f = fixture(true).await;
        enroll(&f, "w1", 1).await;
        enroll(&f, "w2", 1).await;
        let run = post(&f, "hi", 1).await;
        claim_one(&f, "w1", 2).await;
        let intruder = f
            .store
            .append_events("w2", &run.id, 1, vec![started("w2")], 3)
            .await;
        assert!(matches!(intruder, Err(DomainError::Fenced(_))));
        let stale = f
            .store
            .append_events("w1", &run.id, 7, vec![started("w1")], 3)
            .await;
        assert!(matches!(stale, Err(DomainError::Fenced(_))));
    }
}

mod leases_and_reconcile {
    use super::*;

    #[tokio::test]
    async fn an_expired_dispatch_is_requeued_and_the_old_epoch_is_fenced() {
        let f = fixture(true).await;
        enroll(&f, "w1", 1).await;
        let run = post(&f, "hi", 1).await;
        claim_one(&f, "w1", 2).await;

        let expired = f.store.expire_leases(2 + LEASE).await.unwrap();
        assert_eq!(expired.len(), 1);
        assert_eq!(expired[0].outcome, ExpiredOutcome::Requeued);

        let again = claim_one(&f, "w1", 3 + LEASE).await;
        assert_eq!(
            (again.id.as_str(), again.dispatch_epoch),
            (run.id.as_str(), 2)
        );
        let stale = f
            .store
            .append_events("w1", &run.id, 1, vec![started("w1")], 4 + LEASE)
            .await;
        assert!(matches!(stale, Err(DomainError::Fenced(_))));
    }

    #[tokio::test]
    async fn an_expired_running_run_fails_as_lease_lost() {
        let f = fixture(true).await;
        enroll(&f, "w1", 1).await;
        let run = post(&f, "hi", 1).await;
        claim_one(&f, "w1", 2).await;
        f.store
            .append_events("w1", &run.id, 1, vec![started("w1")], 3)
            .await
            .unwrap();
        let expired = f.store.expire_leases(2 + LEASE).await.unwrap();
        assert_eq!(expired[0].outcome, ExpiredOutcome::Failed);
        let run = f.store.get_run(&run.id).await.unwrap();
        assert_eq!(
            (run.status, run.error_code.as_deref()),
            (RunStatus::Failed, Some("lease_lost"))
        );
    }

    #[tokio::test]
    async fn a_heartbeat_renews_the_lease_of_the_runs_it_lists() {
        let f = fixture(true).await;
        enroll(&f, "w1", 2).await;
        let run = post(&f, "hi", 1).await;
        claim_one(&f, "w1", 2).await;
        f.store
            .heartbeat(
                "w1",
                1,
                Default::default(),
                std::slice::from_ref(&run.id),
                LEASE,
                30_000,
            )
            .await
            .unwrap();
        assert!(f.store.expire_leases(2 + LEASE).await.unwrap().is_empty());
        assert_eq!(
            f.store.expire_leases(30_000 + LEASE).await.unwrap().len(),
            1
        );
    }

    #[tokio::test]
    async fn reconcile_fences_what_the_worker_does_not_hold() {
        let f = fixture(true).await;
        enroll(&f, "w1", 2).await;
        let started_run = post(&f, "a", 1).await;
        claim_one(&f, "w1", 2).await;
        f.store
            .append_events("w1", &started_run.id, 1, vec![started("w1")], 3)
            .await
            .unwrap();
        let other = new_session(&f.store, &f.space_id, 0).await;
        let (_, pending) = say(&f.store, &other.id, "b", 4).await.unwrap();
        claim_one(&f, "w1", 5).await;

        // The worker reports neither run: the started one is lost, the dispatched one requeued.
        let outcome = f.store.reconcile("w1", &[], &[], &[], 6).await.unwrap();
        assert!(outcome.valid.is_empty());
        let lost = f.store.get_run(&started_run.id).await.unwrap();
        assert_eq!(
            (lost.status, lost.error_code.as_deref()),
            (RunStatus::Failed, Some("worker_lost"))
        );
        assert_eq!(
            f.store.get_run(&pending.id).await.unwrap().status,
            RunStatus::Queued
        );
    }

    #[tokio::test]
    async fn reconcile_validates_matching_runs_and_rejects_stale_or_unknown_ones() {
        let f = fixture(true).await;
        enroll(&f, "w1", 2).await;
        let run = post(&f, "a", 1).await;
        claim_one(&f, "w1", 2).await;
        f.store
            .append_events("w1", &run.id, 1, vec![started("w1"), text(2, "x")], 3)
            .await
            .unwrap();

        let report = |id: &str, epoch| ReconcileRun {
            run_id: id.to_owned(),
            dispatch_epoch: epoch,
        };
        let outcome = f
            .store
            .reconcile(
                "w1",
                &[report(&run.id, 1), report("run_unknown", 1)],
                &[],
                &[],
                4,
            )
            .await
            .unwrap();
        assert_eq!(outcome.valid, std::slice::from_ref(&run.id));
        assert_eq!(outcome.invalid, ["run_unknown".to_owned()]);
        assert_eq!(outcome.acked_through[&run.id], 2);

        let stale = f
            .store
            .reconcile("w1", &[report(&run.id, 9)], &[], &[], 5)
            .await
            .unwrap();
        assert_eq!(stale.invalid, [run.id]);
    }

    #[tokio::test]
    async fn a_draining_rejection_requeues_and_an_unsupported_one_fails() {
        let f = fixture(true).await;
        enroll(&f, "w1", 2).await;
        let run = post(&f, "a", 1).await;
        claim_one(&f, "w1", 2).await;
        f.store
            .release_rejected("w1", &run.id, 1, RejectReason::Draining, 3)
            .await
            .unwrap();
        assert_eq!(
            f.store.get_run(&run.id).await.unwrap().status,
            RunStatus::Queued
        );

        claim_one(&f, "w1", 4).await;
        f.store
            .release_rejected("w1", &run.id, 1, RejectReason::Unsupported, 5)
            .await
            .unwrap();
        assert_eq!(
            f.store.get_run(&run.id).await.unwrap().status,
            RunStatus::Dispatched,
            "stale epoch ignored"
        );
        f.store
            .release_rejected("w1", &run.id, 2, RejectReason::Unsupported, 6)
            .await
            .unwrap();
        let failed = f.store.get_run(&run.id).await.unwrap();
        assert_eq!(
            (failed.status, failed.error_code.as_deref()),
            (RunStatus::Failed, Some("dispatch_rejected"))
        );
    }
}

mod tools {
    use super::*;

    #[tokio::test]
    async fn the_first_receipt_wins_and_the_gate_requires_a_started_run() {
        let f = fixture(true).await;
        enroll(&f, "w1", 1).await;
        let run = post(&f, "hi", 1).await;
        claim_one(&f, "w1", 2).await;
        assert!(matches!(
            f.store.run_gate("w1", &run.id, 1, 3).await,
            Err(DomainError::Fenced(_))
        ));
        f.store
            .append_events("w1", &run.id, 1, vec![started("w1")], 3)
            .await
            .unwrap();
        f.store.run_gate("w1", &run.id, 1, 4).await.unwrap();

        let first = f
            .store
            .save_tool_receipt(&run.id, "c1", &json!({"n": 1}))
            .await
            .unwrap();
        let second = f
            .store
            .save_tool_receipt(&run.id, "c1", &json!({"n": 2}))
            .await
            .unwrap();
        assert_eq!((first, second), (json!({"n": 1}), json!({"n": 1})));
        assert_eq!(
            f.store.tool_receipt(&run.id, "c1").await.unwrap(),
            Some(json!({"n": 1}))
        );
        assert_eq!(f.store.tool_receipt(&run.id, "other").await.unwrap(), None);
    }
}

mod prompt {
    use super::*;

    fn identity(base: &str) -> FrozenIdentity {
        FrozenIdentity {
            base: base.to_owned(),
            timezone: "UTC".to_owned(),
        }
    }

    #[tokio::test]
    async fn a_space_update_changes_only_what_it_names_and_empty_text_clears() {
        let f = fixture(true).await;
        let update = SpaceUpdate {
            description: Some("Notes".to_owned()),
            timezone: Some("Asia/Shanghai".to_owned()),
            ..SpaceUpdate::default()
        };
        let space = f.store.update_space(&f.space_id, update, 1).await.unwrap();
        assert_eq!(space.description.as_deref(), Some("Notes"));
        assert_eq!(space.timezone, "Asia/Shanghai");

        let cleared = SpaceUpdate {
            description: Some(String::new()),
            ..SpaceUpdate::default()
        };
        let space = f.store.update_space(&f.space_id, cleared, 1).await.unwrap();
        assert_eq!(space.description, None);
        assert_eq!(space.timezone, "Asia/Shanghai", "untouched settings stay");
    }

    #[tokio::test]
    async fn an_unknown_timezone_is_refused() {
        let f = fixture(true).await;
        let update = SpaceUpdate {
            timezone: Some("Mars/Olympus".to_owned()),
            ..SpaceUpdate::default()
        };
        assert!(matches!(
            f.store.update_space(&f.space_id, update, 1).await,
            Err(DomainError::Validation(_))
        ));
    }

    #[tokio::test]
    async fn the_first_frozen_identity_stands() {
        let f = fixture(true).await;
        enroll(&f, "w1", 1).await;
        let run = post(&f, "hi", 1).await;
        assert!(matches!(
            f.store.prompt_source(&run.id).await.unwrap().origin,
            PromptOrigin::Session { identity: None, .. }
        ));

        let first = f
            .store
            .freeze_identity(&run.id, identity("one"))
            .await
            .unwrap();
        let second = f
            .store
            .freeze_identity(&run.id, identity("two"))
            .await
            .unwrap();
        assert_eq!((first.base.as_str(), second.base.as_str()), ("one", "one"));
        let source = f.store.prompt_source(&run.id).await.unwrap();
        assert!(matches!(
            source.origin,
            PromptOrigin::Session { identity: Some(ref frozen), .. } if *frozen == identity("one")
        ));
        assert_eq!(source.space.id, f.space_id);
    }
}

mod capacity {
    use super::*;

    #[tokio::test]
    async fn a_worker_never_holds_more_runs_than_it_has_slots() {
        let f = fixture(true).await;
        enroll(&f, "w1", 1).await;
        for _ in 0..2 {
            let session = new_session(&f.store, &f.space_id, 0).await;
            say(&f.store, &session.id, "x", 1).await.unwrap();
        }
        let mut contenders = tokio::task::JoinSet::new();
        for _ in 0..8 {
            let store = f.store.clone();
            contenders.spawn(async move { store.claim_runs("w1", LEASE, 2).await.unwrap().len() });
        }
        let mut claimed = 0;
        while let Some(n) = contenders.join_next().await {
            claimed += n.unwrap();
        }
        assert_eq!(claimed, 1);
        assert!(f.store.claim_runs("w1", LEASE, 3).await.unwrap().is_empty());
    }
}

mod registry {
    use super::*;

    #[tokio::test]
    async fn a_providers_key_is_encrypted_on_disk_and_never_listed() {
        let f = fixture(true).await;
        let listed =
            serde_json::to_string(&f.store.space_providers(&f.space_id).await.unwrap()).unwrap();
        assert!(!listed.contains("sk-test"));
        assert!(listed.contains("\"hasApiKey\":true"));

        let disk = &f._dir.pool;
        let sealed: Vec<u8> =
            sqlx::query_scalar("SELECT api_key FROM space_provider_keys WHERE provider_id = 'p'")
                .fetch_one(disk)
                .await
                .unwrap();
        assert!(!sealed.windows(7).any(|w| w == b"sk-test"));
    }

    #[tokio::test]
    async fn a_dispatch_carries_the_decrypted_key_of_the_chosen_model() {
        let f = fixture(true).await;
        enroll(&f, "w1", 1).await;
        post(&f, "hi", 1).await;
        let claimed = f.store.claim_runs("w1", LEASE, 2).await.unwrap();
        assert_eq!(claimed[0].model.api_key, "sk-test");
        assert_eq!(claimed[0].model.model, "m");
        assert_eq!(claimed[0].model.context_window, 8192);
    }

    #[tokio::test]
    async fn a_space_without_a_choice_follows_the_registry_default() {
        let f = fixture(true).await;
        f.store.set_space_model(&f.space_id, None).await.unwrap();
        provider(&f.store, &f.space_id, "q", "sk-other").await;
        let mut second = model("m2", "q");
        second.is_default = Some(true);
        f.store.upsert_model(second, 1).await.unwrap();
        enroll(&f, "w1", 1).await;
        post(&f, "hi", 2).await;
        let claimed = f.store.claim_runs("w1", LEASE, 3).await.unwrap();
        assert_eq!(
            (
                claimed[0].model.model.as_str(),
                claimed[0].model.api_key.as_str()
            ),
            ("m2", "sk-other")
        );
    }

    #[tokio::test]
    async fn the_first_model_becomes_the_default_and_a_later_one_only_when_asked() {
        let f = fixture(true).await;
        provider(&f.store, &f.space_id, "q", "k").await;
        f.store.upsert_model(model("m2", "q"), 1).await.unwrap();
        let defaults: Vec<(String, bool)> = f
            .store
            .list_models()
            .await
            .unwrap()
            .into_iter()
            .map(|m| (m.id, m.is_default))
            .collect();
        assert_eq!(defaults, [("m".to_owned(), true), ("m2".to_owned(), false)]);
    }

    #[tokio::test]
    async fn space_keys_are_isolated_and_cannot_be_redirected() {
        let f = fixture(true).await;
        let other = new_space(&f.store, "other").await;
        assert_eq!(
            f.store.space_providers(&other.id).await.unwrap()[0].has_api_key,
            Some(false)
        );
        assert!(matches!(
            f.store
                .set_provider_key(&f.space_id, "p", "intruder", None)
                .await,
            Err(DomainError::Unauthorized(_))
        ));
        let redirect = ProviderInput {
            id: "p".to_owned(),
            name: "Renamed".to_owned(),
            kind: ModelKind::Openai,
            base_url: "https://other.invalid".to_owned(),
        };
        assert!(matches!(
            f.store.upsert_provider(redirect, 5).await,
            Err(DomainError::Conflict(_))
        ));
        let stale = meepo_server_domain::ProviderKeyInput {
            kind: ModelKind::Openai,
            base_url: "https://other.invalid".to_owned(),
            api_key: "wrong".into(),
        };
        assert!(matches!(
            f.store
                .set_provider_key(&other.id, "p", "owner", Some(stale))
                .await,
            Err(DomainError::Conflict(_))
        ));
        provider(&f.store, &other.id, "p", "another").await;
        f.store
            .set_provider_key(&f.space_id, "p", "owner", None)
            .await
            .unwrap();
        assert_eq!(
            f.store.space_providers(&other.id).await.unwrap()[0].has_api_key,
            Some(true)
        );
        assert_eq!(
            f.store.space_providers(&f.space_id).await.unwrap()[0].has_api_key,
            Some(false)
        );
    }

    #[tokio::test]
    async fn provider_names_are_unique() {
        let f = fixture(true).await;
        let clash = ProviderInput {
            id: "other".to_owned(),
            name: "Provider p".to_owned(),
            kind: ModelKind::Gemini,
            base_url: "https://x.invalid".to_owned(),
        };
        let error = f.store.upsert_provider(clash, 1).await.unwrap_err();
        assert!(matches!(error, DomainError::Conflict(_)));
    }

    #[tokio::test]
    async fn deletions_that_would_orphan_something_conflict() {
        let f = fixture(true).await;
        let conflict = |r: Result<(), DomainError>| matches!(r, Err(DomainError::Conflict(_)));
        assert!(conflict(f.store.delete_provider("p").await), "has a model");
        assert!(
            conflict(f.store.delete_model("m").await),
            "a space selects it"
        );

        f.store.set_space_model(&f.space_id, None).await.unwrap();
        provider(&f.store, &f.space_id, "q", "k").await;
        f.store.upsert_model(model("m2", "q"), 1).await.unwrap();
        assert!(
            conflict(f.store.delete_model("m").await),
            "the default, others exist"
        );

        let mut make_default = model("m2", "q");
        make_default.is_default = Some(true);
        f.store.upsert_model(make_default, 2).await.unwrap();
        f.store.delete_model("m").await.unwrap();
        f.store.delete_provider("p").await.unwrap();
        assert!(matches!(
            f.store.delete_model("m").await,
            Err(DomainError::NotFound(_))
        ));
    }

    #[tokio::test]
    async fn the_last_model_can_go_and_leaves_no_default() {
        let f = fixture(true).await;
        f.store.set_space_model(&f.space_id, None).await.unwrap();
        f.store.delete_model("m").await.unwrap();
        provider(&f.store, &f.space_id, "q", "k").await;
        let added = f.store.upsert_model(model("m3", "q"), 2).await.unwrap();
        assert!(
            added.is_default,
            "with no default left the next model takes the role"
        );
    }

    #[tokio::test]
    async fn a_model_needs_a_known_provider_and_consistent_capabilities() {
        let f = fixture(true).await;
        let orphan = f.store.upsert_model(model("x", "missing"), 1).await;
        assert!(matches!(orphan, Err(DomainError::Validation(_))));
        let mut tiny = model("x", "p");
        tiny.context_window = Some(100);
        assert!(matches!(
            f.store.upsert_model(tiny, 1).await,
            Err(DomainError::Validation(_))
        ));
    }

    #[tokio::test]
    async fn a_thinking_level_is_dispatched_only_for_a_model_that_supports_it() {
        let f = fixture(true).await;
        let high = ModelChoice {
            model_id: Some("m".to_owned()),
            thinking_level: Some(ReasoningEffort::High),
        };
        f.store
            .set_space_model(&f.space_id, Some(high))
            .await
            .unwrap();
        enroll(&f, "w1", 2).await;
        post(&f, "one", 1).await;
        let plain = f.store.claim_runs("w1", LEASE, 2).await.unwrap();
        assert_eq!(plain[0].model.thinking_level, None, "m does not reason");

        // Once the model reasons, the same choice reaches the worker.
        let mut reasoning = model("m", "p");
        reasoning.reasoning_efforts = Some(vec![ReasoningEffort::Low, ReasoningEffort::High]);
        reasoning.default_effort = Some(ReasoningEffort::Low);
        f.store.upsert_model(reasoning, 3).await.unwrap();
        let other = new_session(&f.store, &f.space_id, 3).await;
        say(&f.store, &other.id, "two", 4).await.unwrap();
        let next = f.store.claim_runs("w1", LEASE, 5).await.unwrap();
        assert_eq!(next[0].model.thinking_level, Some(ReasoningEffort::High));
        assert_eq!(next[0].model.default_effort, Some(ReasoningEffort::Low));
    }

    #[tokio::test]
    async fn a_space_choice_must_name_something_real() {
        let f = fixture(true).await;
        let empty = ModelChoice {
            model_id: None,
            thinking_level: None,
        };
        assert!(matches!(
            f.store.set_space_model(&f.space_id, Some(empty)).await,
            Err(DomainError::Validation(_))
        ));
        let unknown = ModelChoice {
            model_id: Some("nope".to_owned()),
            thinking_level: None,
        };
        assert!(matches!(
            f.store.set_space_model(&f.space_id, Some(unknown)).await,
            Err(DomainError::Validation(_))
        ));
        let space = f.store.set_space_model(&f.space_id, None).await.unwrap();
        assert_eq!(space.model, None);
    }

    #[tokio::test]
    async fn a_key_the_server_cannot_decrypt_fails_the_run_instead_of_stalling_the_queue() {
        let Fixture {
            _dir,
            store,
            space_id,
            session_id,
        } = fixture(true).await;
        drop(store);
        let store = open(&_dir.url, &"ff".repeat(32)).await;
        let f = Fixture {
            _dir,
            store,
            space_id,
            session_id,
        };
        enroll(&f, "w1", 1).await;
        let run = post(&f, "hi", 1).await;
        assert!(f.store.claim_runs("w1", LEASE, 2).await.unwrap().is_empty());
        let run = f.store.get_run(&run.id).await.unwrap();
        assert_eq!(
            (run.status, run.error_code.as_deref()),
            (RunStatus::Failed, Some("credentials_unreadable"))
        );
    }
}

#[tokio::test]
async fn dispatch_deadline_survives_replay_heartbeats_and_reconcile() {
    for limit in [None, Some(2)] {
        let mut f = fixture(true).await;
        f.store = f.store.with_timeouts(limit, 7200);
        enroll(&f, "w1", 1).await;
        let id = post(&f, "task", 1).await.id;
        assert_eq!(
            f.store.claim_runs("w1", LEASE, 2).await.unwrap()[0].timeout_seconds,
            limit
        );
        for now in [300, 1300] {
            let ack = f
                .store
                .append_events("w1", &id, 1, vec![started("w1")], now)
                .await
                .unwrap();
            assert_eq!(ack.remaining_ms, limit.map(|_| (2300 - now) as u64));
            f.store
                .heartbeat(
                    "w1",
                    1,
                    Default::default(),
                    std::slice::from_ref(&id),
                    LEASE,
                    now,
                )
                .await
                .unwrap();
        }
        let report = ReconcileRun {
            run_id: id.clone(),
            dispatch_epoch: 1,
        };
        let verdict = f
            .store
            .reconcile("w1", &[report], &[], &[], 2299)
            .await
            .unwrap();
        assert_eq!(verdict.remaining_ms.get(&id).copied(), limit.map(|_| 1));
        if limit.is_some() {
            assert!(f.store.run_gate("w1", &id, 1, 2300).await.is_err());
            assert!(
                f.store
                    .append_events("w1", &id, 1, vec![completed(2)], 2300)
                    .await
                    .is_err()
            );
            assert_eq!(f.store.expire_leases(2300).await.unwrap().len(), 1);
            assert_eq!(
                f.store.get_run(&id).await.unwrap().error_code.as_deref(),
                Some("timeout")
            );
        } else {
            for now in (30000..=7_230_000).step_by(30000) {
                f.store
                    .heartbeat(
                        "w1",
                        1,
                        Default::default(),
                        std::slice::from_ref(&id),
                        LEASE,
                        now,
                    )
                    .await
                    .unwrap();
            }
            f.store
                .append_events("w1", &id, 1, vec![completed(2)], 7_230_001)
                .await
                .unwrap();
        }
    }
}

#[tokio::test]
async fn retiring_offline_pins_needs_proof_and_stop_cannot_mask_expiry() {
    let mut f = fixture(true).await;
    f.store = f.store.with_timeouts(Some(2), 7200);
    enroll(&f, "w1", 1).await;
    let id = post(&f, "task", 1).await.id;
    claim_one(&f, "w1", 2).await;
    f.store
        .append_events("w1", &id, 1, vec![started("w1")], 3)
        .await
        .unwrap();
    f.store.abort_run(&f.session_id, &id, 2003).await.unwrap();
    assert_eq!(
        f.store.get_run(&id).await.unwrap().error_code.as_deref(),
        Some("timeout")
    );
    let held = vec![f.session_id.clone(), "unknown".into()];
    assert!(
        f.store
            .reconcile("w1", &[], &[], &held, 2004)
            .await
            .unwrap()
            .retired_sessions
            .is_empty()
    );
    f.store.close_session(&f.session_id, 2005).await.unwrap();
    assert_eq!(
        f.store
            .reconcile("w1", &[], &[], &held, 2006)
            .await
            .unwrap()
            .retired_sessions,
        [f.session_id]
    );
}

mod continuity {
    use super::*;
    use meepo_server_domain::{
        MaintenanceAction as Action, MaintenanceChange, PauseScope, WorkerViewer,
    };

    async fn running(seconds: u32) -> (Fixture, ReconcileRun) {
        let mut f = fixture(true).await;
        f.store = f.store.with_recovery(seconds);
        enroll(&f, "w1", 1).await;
        let run = post(&f, "first", 1).await;
        claim_one(&f, "w1", 2).await;
        f.store
            .append_events("w1", &run.id, 1, vec![started("w1")], 3)
            .await
            .unwrap();
        (
            f,
            ReconcileRun {
                run_id: run.id,
                dispatch_epoch: 1,
            },
        )
    }

    #[tokio::test]
    async fn recovery_reserves_ownership_and_survives_restart_without_extending_cutoff() {
        let (mut f, report) = running(60).await;
        let id = &report.run_id;
        let now = 2 + LEASE;
        assert!(f.store.expire_leases(now).await.unwrap().is_empty());
        assert!(f.store.run_gate("w1", id, 1, now).await.is_err());
        assert!(
            f.store
                .heartbeat(
                    "w1",
                    1,
                    Default::default(),
                    std::slice::from_ref(id),
                    LEASE,
                    now
                )
                .await
                .unwrap()
                .is_empty()
        );
        post(&f, "later", now).await;
        assert!(
            f.store
                .claim_runs("w1", LEASE, now)
                .await
                .unwrap()
                .is_empty()
        );
        f.store = open(&f._dir.url, KEY).await.with_recovery(600);
        let reply = f
            .store
            .reconcile("w1", std::slice::from_ref(&report), &[], &[], now + 59999)
            .await
            .unwrap();
        assert_eq!(reply.leases_ms[id], 1);
        assert_eq!(reply.acked_through[id], 1);
        f.store.run_gate("w1", id, 1, now + 59999).await.unwrap();
        assert_eq!(
            f.store
                .reconcile("w1", std::slice::from_ref(&report), &[], &[], now + 60000)
                .await
                .unwrap()
                .invalid,
            std::slice::from_ref(id)
        );
        assert_eq!(f.store.expire_leases(now + 60000).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn stop_revocation_and_process_loss_win_over_recovery() {
        for cause in ["stop", "revoke", "lost"] {
            let (f, report) = running(600).await;
            let now = LEASE + 10;
            match cause {
                "stop" => {
                    f.store
                        .abort_run(&f.session_id, &report.run_id, now)
                        .await
                        .unwrap();
                }
                "revoke" => {
                    let enrollment = f
                        .store
                        .list_enrollments(&f.space_id)
                        .await
                        .unwrap()
                        .remove(0);
                    assert_eq!(
                        f.store
                            .revoke_enrollment(&enrollment.id, "owner", now)
                            .await
                            .unwrap()
                            .interrupted
                            .len(),
                        1
                    );
                }
                _ => {
                    f.store.reconcile("w1", &[], &[], &[], now).await.unwrap();
                }
            }
            assert_eq!(
                f.store.get_run(&report.run_id).await.unwrap().status,
                RunStatus::Failed
            );
            assert!(
                f.store
                    .reconcile("w1", &[report], &[], &[], now + 1)
                    .await
                    .unwrap()
                    .valid
                    .is_empty()
            );
        }
    }

    #[tokio::test]
    async fn pauses_compose_across_restart_and_only_cancel_held_work() {
        let (mut f, report) = running(600).await;
        let other = post(&f, "second", 4).await;
        let change = |scope, action| MaintenanceChange {
            scope,
            action,
            space_id: (scope == PauseScope::Space).then(|| f.space_id.clone()),
            run_id: None,
        };
        let actor = |admin| WorkerViewer {
            user_id: if admin { "ops" } else { "owner" }.into(),
            admin,
        };
        for scope in [PauseScope::Space, PauseScope::Admin, PauseScope::Owner] {
            f.store
                .maintain_worker(
                    "w1",
                    actor(scope == PauseScope::Admin),
                    change(scope, Action::Pause),
                    5,
                )
                .await
                .unwrap();
        }
        assert!(
            f.store
                .maintain_worker(
                    "w1",
                    actor(false),
                    change(PauseScope::Admin, Action::Resume),
                    5
                )
                .await
                .is_err()
        );
        let input = meepo_protocol::notice::TakeInputParams {
            finishing: false,
            run_id: report.run_id.clone(),
            dispatch_epoch: 1,
            batch_id: "batch".into(),
        };
        assert!(f.store.take_input("w1", input, 6).await.unwrap().is_empty());
        f.store = open(&f._dir.url, KEY).await;
        let fallout = f
            .store
            .maintain_worker(
                "w1",
                actor(false),
                change(PauseScope::Space, Action::CancelAll),
                7,
            )
            .await
            .unwrap();
        assert_eq!(fallout.interrupted[0].run_id, report.run_id);
        assert_eq!(
            f.store.get_run(&other.id).await.unwrap().status,
            RunStatus::Queued
        );
        assert!(
            !f.store
                .get_worker("w1", 7, LEASE, actor(false))
                .await
                .unwrap()
                .maintenance
                .idle_confirmed
        );
        f.store
            .heartbeat("w1", 0, Default::default(), &[], LEASE, 8)
            .await
            .unwrap();
        assert!(
            f.store
                .get_worker("w1", 8, LEASE, actor(false))
                .await
                .unwrap()
                .maintenance
                .idle_confirmed
        );
        for scope in [PauseScope::Owner, PauseScope::Admin, PauseScope::Space] {
            assert!(f.store.claim_runs("w1", LEASE, 9).await.unwrap().is_empty());
            f.store
                .maintain_worker(
                    "w1",
                    actor(scope == PauseScope::Admin),
                    change(scope, Action::Resume),
                    10,
                )
                .await
                .unwrap();
        }
        assert_eq!(claim_one(&f, "w1", 11).await.id, other.id);
    }
}

#[tokio::test]
async fn process_wakes_are_atomic_scoped_and_not_replayed_after_close() {
    use meepo_protocol::process::{Process, Report, Status};
    let f = fixture(true).await;
    enroll(&f, "w1", 2).await;
    enroll(&f, "w2", 2).await;
    post(&f, "work", 1).await;
    let first = claim_one(&f, "w1", 2).await;
    f.store
        .append_events("w1", &first.id, 1, vec![started("w1"), completed(2)], 3)
        .await
        .unwrap();
    let item = Process {
        process_id: "proc_test".into(),
        session_id: Some(f.session_id.clone()),
        run_id: first.id,
        space_id: f.space_id.clone(),
        workspace_epoch: 0,
        status: Status::Failed,
        description: "not part of the prompt".into(),
        started_at: 2,
        deadline: 20,
        ended_at: Some(4),
        exit_code: Some(7),
    };
    let mut report = Report {
        processes: vec![item],
        notify: vec!["proc_test".into()],
    };
    assert_eq!(
        f.store
            .sync_processes("w2", report.clone(), 5)
            .await
            .unwrap()
            .retire,
        report.notify
    );
    report.processes[0].workspace_epoch = 1;
    assert_eq!(
        f.store
            .sync_processes("w1", report.clone(), 5)
            .await
            .unwrap()
            .retire,
        report.notify
    );
    report.processes[0].workspace_epoch = 0;
    for _ in 0..2 {
        assert_eq!(
            f.store
                .sync_processes("w1", report.clone(), 5)
                .await
                .unwrap()
                .acknowledged,
            report.notify
        );
    }
    let wake = claim_one(&f, "w1", 6).await;
    assert!(wake.prompt.contains("proc_test") && !wake.prompt.contains("not part"));
    f.store
        .append_events("w1", &wake.id, 1, vec![started("w1"), completed(2)], 7)
        .await
        .unwrap();
    assert!(f.store.claim_runs("w1", LEASE, 8).await.unwrap().is_empty());
    f.store.close_session(&f.session_id, 9).await.unwrap();
    assert_eq!(
        f.store
            .sync_processes("w1", report.clone(), 10)
            .await
            .unwrap()
            .retire,
        report.notify
    );
}

#[tokio::test]
async fn event_delivery_survives_pause_replay_steering_and_session_close() {
    use meepo_protocol::notice::TakeInputParams;
    use meepo_server_domain::events::{EventStore, EventUpdate, Operation, Request, Source};
    let f = fixture(true).await;
    enroll(&f, "w1", 2).await;
    let schema = sqlx::query_scalar::<_, String>("SELECT 'plugin_'||current_schema()")
        .fetch_one(&f._dir.pool)
        .await
        .unwrap();
    sqlx::raw_sql(&format!("CREATE SCHEMA {schema};
    CREATE FUNCTION {schema}.handle(text,text,jsonb,bigint) RETURNS jsonb LANGUAGE sql AS $$
    SELECT CASE WHEN $2='ingress' THEN $3->'body'
                WHEN $2='check' THEN jsonb_build_object('correction','Verify missing receipts')
                WHEN $2='settle' THEN jsonb_build_object('complete',true) ELSE '{{}}'::jsonb END $$"))
        .execute(&f._dir.pool).await.unwrap();
    let src = Source {
        id: "alerts".into(),
        namespace: schema.clone(),
        space: f.space_id.clone(),
    };
    f.store.install(src.clone()).await.unwrap();
    let set = |mode: &str, revision| {
        f.store.sources(
            &f.space_id,
            Some((
                "owner".into(),
                EventUpdate {
                    id: "alerts".into(),
                    mode: mode.into(),
                    revision,
                    audience: "members".into(),
                },
            )),
        )
    };
    set("paused", 1).await.unwrap();
    let send = |id: &str, busy: &str| {
        f.store.apply(Operation{source:src.clone(),now:1,input:json!({"deliveries":[{"id":id,"route":"desk","busy":busy,"check":true,"merge":"batch","instructions":"@memory(ops/rules)","prompt":format!("request {id} @memory(payload)")}]}),request:Request::Ingress{path:"input".into()}})
    };
    send("one", "wait").await.unwrap();
    send("one", "wait").await.unwrap();
    send("two", "wait").await.unwrap();
    assert!(f.store.claim_runs("w1", LEASE, 2).await.unwrap().is_empty());
    assert_eq!(set("active", 2).await.unwrap()[0].pending, 2);
    let tick = || {
        f.store.apply(Operation {
            source: src.clone(),
            now: 3,
            input: json!({}),
            request: Request::Tick,
        })
    };
    tick().await.unwrap();
    let r = claim_one(&f, "w1", 4).await;
    f.store
        .append_events("w1", &r.id, 1, vec![started("w1")], 5)
        .await
        .unwrap();
    let refs = f.store.prompt_source(&r.id).await.unwrap().memories;
    assert_eq!(refs.len(), 1);
    assert!(refs[0].task && refs[0].path == "ops/rules");
    send("three", "steer").await.unwrap();
    let pull = |batch: &str, finishing| {
        f.store.take_input(
            "w1",
            TakeInputParams {
                run_id: r.id.clone(),
                dispatch_epoch: 1,
                batch_id: batch.into(),
                finishing,
            },
            6,
        )
    };
    assert_eq!(
        pull("a", true).await.unwrap(),
        ["@memory(ops/rules)\nrequest three @memory(payload)"]
    );
    assert!(pull("b", false).await.unwrap().is_empty());
    assert_eq!(pull("c", true).await.unwrap(), ["Verify missing receipts"]);
    assert_eq!(pull("c", true).await.unwrap(), ["Verify missing receipts"]);
    send("late", "steer").await.unwrap();
    assert_eq!(pull("c", true).await.unwrap(), ["Verify missing receipts"]);
    assert_eq!(
        pull("d", true).await.unwrap(),
        ["@memory(ops/rules)\nrequest late @memory(payload)"]
    );
    assert!(pull("e", true).await.unwrap().is_empty());
    f.store
        .append_events("w1", &r.id, 1, vec![completed(2)], 7)
        .await
        .unwrap();
    tick().await.unwrap();
    assert_eq!(
        f.store.sources(&f.space_id, None).await.unwrap()[0].pending,
        0
    );
    f.store
        .close_session(r.session_id.as_ref().unwrap(), 8)
        .await
        .unwrap();
    let (a, b) = tokio::join!(send("four", "wait"), send("five", "wait"));
    a.unwrap();
    b.unwrap();
    let next = claim_one(&f, "w1", 9).await;
    assert_ne!(next.session_id, r.session_id);
    sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(&f._dir.pool)
        .await
        .unwrap();
}
