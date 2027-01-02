//! Tickets, schedules and webhook dedup through the PostgreSQL store: the attempt state machine,
//! cancel fencing, receipts and the atomic schedule fire.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;
use meepo_core::{
    DomainError, ScheduleAction, ScheduleStatus, ScheduleTiming, Space, Ticket, TicketStatus,
};
use meepo_protocol::dispatch::ModelKind;
use meepo_protocol::events::{CanonicalEvent, SequencedEvent};
use meepo_server_domain::{
    EnrollmentStore, ExpiredOutcome, Fire, Fired, IssueEnrollment, ModelChoice, ModelInput,
    NewSchedule, NewSpace, NewTicket, ProviderInput, RegistryStore, ScheduleStore, SessionStore,
    SpaceStore, TicketStore, WebhookKey, WorkerInfo, WorkerStore, hash_token,
};
use meepo_server_store::{PgStore, SecretKey};
use support::TestDb;

const LEASE: i64 = 45_000;
const KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

struct Fixture {
    _dir: TestDb,
    store: PgStore,
    space: Space,
}

async fn fixture() -> Fixture {
    let dir = TestDb::new().await;
    let store = PgStore::open(&dir.url, SecretKey::parse(KEY).unwrap())
        .await
        .unwrap()
        .with_recovery(0);
    let space = store
        .create_space(
            "owner",
            NewSpace {
                name: "space".to_owned(),
                ..NewSpace::default()
            },
            0,
        )
        .await
        .unwrap();
    store
        .upsert_provider(
            ProviderInput {
                id: "p".to_owned(),
                name: "P".to_owned(),
                kind: ModelKind::Openai,
                base_url: "https://example.invalid".to_owned(),
            },
            0,
        )
        .await
        .unwrap();
    store
        .set_provider_key(
            &space.id,
            "p",
            "owner",
            Some(meepo_server_domain::ProviderKeyInput {
                kind: ModelKind::Openai,
                base_url: "https://example.invalid".to_owned(),
                api_key: "sk-test".to_owned(),
            }),
        )
        .await
        .unwrap();
    store
        .upsert_model(
            ModelInput {
                id: "m".to_owned(),
                provider_id: "p".to_owned(),
                model: "m".to_owned(),
                image_input: None,
                context_window: Some(8192),
                max_tokens: Some(1024),
                reasoning_efforts: None,
                default_effort: None,
                is_default: None,
            },
            0,
        )
        .await
        .unwrap();
    store
        .set_space_model(
            &space.id,
            Some(ModelChoice {
                model_id: Some("m".to_owned()),
                thinking_level: None,
            }),
        )
        .await
        .unwrap();
    store
        .issue_enrollment(
            IssueEnrollment {
                space_ids: vec![space.id.clone()],
                issued_by: "owner".to_owned(),
                label: None,
                expires_at: None,
            },
            &hash_token("token"),
            0,
        )
        .await
        .unwrap();
    store
        .authenticate_worker(
            &hash_token("token"),
            &WorkerInfo {
                worker_id: "w1".to_owned(),
                hostname: "h".to_owned(),
                os: "linux".to_owned(),
                arch: "x86_64".to_owned(),
                tags: vec![],
                max_slots: 2,
                version: meepo_protocol::limits::BUILD_ID.to_owned(),
            },
            0,
        )
        .await
        .unwrap();
    Fixture {
        _dir: dir,
        store,
        space,
    }
}

fn new_ticket(f: &Fixture, idempotent: bool) -> NewTicket {
    NewTicket {
        space_id: f.space.id.clone(),
        title: "title".to_owned(),
        objective: "do the thing".to_owned(),
        context_summary: None,
        required_tags: None,
        origin_session_id: None,
        idempotent,
    }
}

async fn ticket(f: &Fixture, idempotent: bool, now: i64) -> Ticket {
    f.store
        .create_ticket(new_ticket(f, idempotent), None, now)
        .await
        .unwrap()
}

/// Claims the one pending ticket and returns its run's id and epoch.
async fn claim(f: &Fixture, now: i64) -> (String, u32) {
    let mut claimed = f.store.claim_runs("w1", LEASE, now).await.unwrap();
    assert_eq!(claimed.len(), 1);
    let claimed = claimed.remove(0);
    assert!(claimed.ticket.is_some());
    (claimed.run.id, claimed.run.dispatch_epoch)
}

fn event(seq: u64, event: CanonicalEvent) -> SequencedEvent {
    SequencedEvent { seq, event }
}

fn started(ticket_id: &str) -> CanonicalEvent {
    CanonicalEvent::RunStarted {
        worker_id: "w1".to_owned(),
        session_id: None,
        ticket_id: Some(ticket_id.to_owned()),
    }
}

async fn start(f: &Fixture, ticket_id: &str, run: &(String, u32), now: i64) {
    f.store
        .append_events("w1", &run.0, run.1, vec![event(1, started(ticket_id))], now)
        .await
        .unwrap();
}

mod attempts {
    use super::*;

    #[tokio::test]
    async fn a_completed_attempt_completes_the_ticket_and_reports_to_the_origin_session() {
        let f = fixture().await;
        let session = f.store.create_session(&f.space.id, "u1", 0).await.unwrap();
        let mut input = new_ticket(&f, false);
        input.origin_session_id = Some(session.id.clone());
        let created = f.store.create_ticket(input, None, 1).await.unwrap();
        assert_eq!(created.status, TicketStatus::Pending);

        let run = claim(&f, 2).await;
        let claimed = f.store.get_ticket(&created.id).await.unwrap();
        assert_eq!(
            (claimed.status, claimed.attempt),
            (TicketStatus::Claimed, 1)
        );
        start(&f, &created.id, &run, 3).await;
        assert_eq!(
            f.store.get_ticket(&created.id).await.unwrap().status,
            TicketStatus::Running
        );

        let done = CanonicalEvent::RunCompleted {
            silent: false,
            result_summary: Some("all done".to_owned()),
            usage: None,
        };
        f.store
            .append_events("w1", &run.0, run.1, vec![event(2, done)], 4)
            .await
            .unwrap();
        let finished = f.store.get_ticket(&created.id).await.unwrap();
        assert_eq!(finished.status, TicketStatus::Completed);
        assert_eq!(finished.result.unwrap().summary, "all done");

        // The receipt wakes the origin session exactly once.
        let runs = f.store.session_runs(&session.id).await.unwrap();
        assert_eq!(runs.len(), 1);
        assert!(runs[0].prompt.contains("<ticket-result"));
        assert!(runs[0].prompt.contains("all done"));
        let attempts = f.store.ticket_attempts(&created.id).await.unwrap();
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0].events.len(), 2);
    }

    #[tokio::test]
    async fn only_confirmed_native_reads_allow_an_implicit_retry() {
        for (names, expected) in [
            (vec!["read", "grep", "find", "ls"], TicketStatus::Pending),
            (vec!["glob"], TicketStatus::ManualReview),
            (
                vec!["session_search", "session_list", "session_read"],
                TicketStatus::Pending,
            ),
            (vec!["read", "fetch_url"], TicketStatus::ManualReview),
            (vec!["web_search"], TicketStatus::ManualReview),
        ] {
            let f = fixture().await;
            let item = ticket(&f, false, 1).await;
            let run = claim(&f, 2).await;
            start(&f, &item.id, &run, 3).await;
            let events = names
                .into_iter()
                .enumerate()
                .map(|(i, name)| {
                    event(
                        (i + 2) as _,
                        CanonicalEvent::ToolCall {
                            tool_call_id: format!("c{i}"),
                            tool_name: name.into(),
                            args: serde_json::json!({}),
                        },
                    )
                })
                .collect();
            f.store
                .append_events("w1", &run.0, run.1, events, 4)
                .await
                .unwrap();
            f.store.expire_leases(LEASE + 10).await.unwrap();
            assert_eq!(f.store.get_ticket(&item.id).await.unwrap().status, expected);
        }
    }
    #[tokio::test]
    async fn a_lost_attempt_is_retried_when_idempotent_and_held_for_review_otherwise() {
        let f = fixture().await;
        let safe = ticket(&f, true, 1).await;
        let run = claim(&f, 2).await;
        start(&f, &safe.id, &run, 3).await;
        let expired = f.store.expire_leases(3 + LEASE + 1).await.unwrap();
        assert_eq!(expired[0].outcome, ExpiredOutcome::Failed);
        assert_eq!(
            f.store.get_ticket(&safe.id).await.unwrap().status,
            TicketStatus::Pending
        );

        // The retry is the second attempt; this time the ticket is cancelled to clear the queue.
        f.store.cancel_ticket(&safe.id, 100_000).await.unwrap();

        let risky = ticket(&f, false, 100_001).await;
        let run = claim(&f, 100_002).await;
        start(&f, &risky.id, &run, 100_003).await;
        let bash = CanonicalEvent::ToolCall {
            tool_call_id: "c1".to_owned(),
            tool_name: "bash".to_owned(),
            args: serde_json::json!({}),
        };
        f.store
            .append_events("w1", &run.0, run.1, vec![event(2, bash)], 100_004)
            .await
            .unwrap();
        f.store.expire_leases(200_000).await.unwrap();
        let held = f.store.get_ticket(&risky.id).await.unwrap();
        assert_eq!(held.status, TicketStatus::ManualReview);

        let requeued = f.store.requeue_ticket(&risky.id, 200_001).await.unwrap();
        assert_eq!(requeued.status, TicketStatus::Pending);
        let abandoned = f.store.abandon_ticket(&risky.id, 200_002).await;
        assert!(matches!(abandoned, Err(DomainError::Conflict(_))));
    }

    #[tokio::test]
    async fn an_attempt_that_never_started_goes_back_to_pending() {
        let f = fixture().await;
        let created = ticket(&f, false, 1).await;
        claim(&f, 2).await;
        let expired = f.store.expire_leases(2 + LEASE + 1).await.unwrap();
        assert_eq!(expired.len(), 1);
        let after = f.store.get_ticket(&created.id).await.unwrap();
        assert_eq!(after.status, TicketStatus::Pending);
        assert_eq!(after.attempt, 1);
    }

    #[tokio::test]
    async fn worker_error_details_stay_out_of_the_origin_receipt() {
        let f = fixture().await;
        let session = f.store.create_session(&f.space.id, "u1", 0).await.unwrap();
        let mut input = new_ticket(&f, false);
        input.origin_session_id = Some(session.id.clone());
        let t = f.store.create_ticket(input, None, 1).await.unwrap();
        let run = claim(&f, 2).await;
        start(&f, &t.id, &run, 3).await;
        let failed = CanonicalEvent::RunFailed {
            error: "internal diagnostic".into(),
            code: Some("workspace".into()),
        };
        f.store
            .append_events("w1", &run.0, run.1, vec![event(2, failed)], 4)
            .await
            .unwrap();
        let runs = f.store.session_runs(&session.id).await.unwrap();
        assert_eq!(runs.len(), 1);
        assert!(runs[0].prompt.contains("Ticket failed"));
        assert!(!runs[0].prompt.contains("internal diagnostic"));
        let ticket = f.store.get_ticket(&t.id).await.unwrap();
        assert_eq!(ticket.result.unwrap().summary, "internal diagnostic");
    }

    #[tokio::test]
    async fn an_agent_error_fails_the_ticket_and_the_third_lost_attempt_gives_up() {
        let f = fixture().await;
        let errored = ticket(&f, true, 1).await;
        let run = claim(&f, 2).await;
        start(&f, &errored.id, &run, 3).await;
        let failed = CanonicalEvent::RunFailed {
            error: "boom".to_owned(),
            code: None,
        };
        f.store
            .append_events("w1", &run.0, run.1, vec![event(2, failed)], 4)
            .await
            .unwrap();
        let after = f.store.get_ticket(&errored.id).await.unwrap();
        assert_eq!(after.status, TicketStatus::Failed);
        assert_eq!(after.terminal_reason.as_deref(), Some("error"));
        assert_eq!(after.result.unwrap().summary, "boom");

        let lost = ticket(&f, true, 10).await;
        let mut now = 11;
        for attempt in 1..=3u32 {
            let run = claim(&f, now).await;
            start(&f, &lost.id, &run, now + 1).await;
            now += LEASE + 10;
            f.store.expire_leases(now).await.unwrap();
            let after = f.store.get_ticket(&lost.id).await.unwrap();
            if attempt < 3 {
                assert_eq!(after.status, TicketStatus::Pending);
            } else {
                assert_eq!(after.status, TicketStatus::Failed);
                assert_eq!(after.terminal_reason.as_deref(), Some("max_attempts"));
            }
        }
        assert_eq!(f.store.ticket_attempts(&lost.id).await.unwrap().len(), 3);
    }

    #[tokio::test]
    async fn cancelling_stops_the_worker_and_fences_its_late_events() {
        let f = fixture().await;
        let created = ticket(&f, false, 1).await;
        let run = claim(&f, 2).await;
        start(&f, &created.id, &run, 3).await;

        let (cancelled, fallout) = f.store.cancel_ticket(&created.id, 4).await.unwrap();
        assert_eq!(cancelled.status, TicketStatus::Cancelled);
        assert_eq!(cancelled.terminal_reason.as_deref(), Some("cancelled"));
        assert_eq!(fallout.interrupted.len(), 1);
        assert_eq!(fallout.interrupted[0].run_id, run.0);

        let late = CanonicalEvent::RunCompleted {
            silent: false,
            result_summary: Some("late".to_owned()),
            usage: None,
        };
        let result = f
            .store
            .append_events("w1", &run.0, run.1, vec![event(3, late)], 5)
            .await;
        assert!(matches!(result, Err(DomainError::Fenced(_))));
        assert_eq!(
            f.store.get_ticket(&created.id).await.unwrap().status,
            TicketStatus::Cancelled
        );

        let again = f.store.cancel_ticket(&created.id, 6).await.unwrap();
        // Repeating the cancel tells the worker again, in case the first abort was lost.
        assert_eq!(again.1.interrupted, fallout.interrupted);
    }

    #[tokio::test]
    async fn a_finished_ticket_cannot_be_cancelled() {
        let f = fixture().await;
        let created = ticket(&f, false, 1).await;
        let run = claim(&f, 2).await;
        start(&f, &created.id, &run, 3).await;
        let done = CanonicalEvent::RunCompleted {
            silent: false,
            result_summary: None,
            usage: None,
        };
        f.store
            .append_events("w1", &run.0, run.1, vec![event(2, done)], 4)
            .await
            .unwrap();
        let result = f.store.cancel_ticket(&created.id, 5).await;
        assert!(matches!(result, Err(DomainError::Conflict(_))));
    }

    #[tokio::test]
    async fn a_ticket_nobody_claims_fails_after_a_day() {
        let f = fixture().await;
        let created = ticket(&f, false, 0).await;
        assert_eq!(f.store.expire_unclaimed_tickets(1_000).await.unwrap(), 0);
        let day = 24 * 60 * 60 * 1000;
        assert_eq!(f.store.expire_unclaimed_tickets(day + 1).await.unwrap(), 1);
        let after = f.store.get_ticket(&created.id).await.unwrap();
        assert_eq!(after.status, TicketStatus::Failed);
        assert_eq!(after.terminal_reason.as_deref(), Some("unclaimed"));
    }

    #[tokio::test]
    async fn a_ticket_without_a_model_stays_pending() {
        let f = fixture().await;
        f.store.set_space_model(&f.space.id, None).await.unwrap();
        f.store.delete_model("m").await.unwrap();
        let created = ticket(&f, false, 1).await;
        assert!(f.store.claim_runs("w1", LEASE, 2).await.unwrap().is_empty());
        assert_eq!(
            f.store.get_ticket(&created.id).await.unwrap().status,
            TicketStatus::Pending
        );
    }
}

mod webhooks {
    use super::*;

    fn key(fingerprint: &str) -> Option<WebhookKey> {
        Some(WebhookKey {
            key: "k1".to_owned(),
            fingerprint: fingerprint.to_owned(),
        })
    }

    #[tokio::test]
    async fn a_repeated_key_returns_the_first_ticket_and_a_changed_payload_conflicts() {
        let f = fixture().await;
        let first = f
            .store
            .create_ticket(new_ticket(&f, false), key("a"), 1)
            .await
            .unwrap();
        let again = f
            .store
            .create_ticket(new_ticket(&f, false), key("a"), 2)
            .await
            .unwrap();
        assert_eq!(first.id, again.id);
        let changed = f
            .store
            .create_ticket(new_ticket(&f, false), key("b"), 3)
            .await;
        assert!(matches!(changed, Err(DomainError::Conflict(_))));
        assert_eq!(
            f.store
                .list_tickets(std::slice::from_ref(&f.space.id), "owner")
                .await
                .unwrap()
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn keys_are_forgotten_after_the_window() {
        let f = fixture().await;
        f.store
            .create_ticket(new_ticket(&f, false), key("a"), 10)
            .await
            .unwrap();
        assert_eq!(f.store.purge_webhook_requests(5).await.unwrap(), 0);
        assert_eq!(f.store.purge_webhook_requests(11).await.unwrap(), 1);
        let fresh = f
            .store
            .create_ticket(new_ticket(&f, false), key("b"), 12)
            .await
            .unwrap();
        assert_eq!(fresh.status, TicketStatus::Pending);
    }
}

mod schedules {
    use super::*;

    fn cron() -> NewSchedule {
        NewSchedule {
            policy: Default::default(),
            space_id: String::new(),
            timing: ScheduleTiming::At { at: 1_000 },
            action: ScheduleAction::CreateTicket {
                objective: "audit".to_owned(),
                context_summary: None,
                required_tags: None,
                origin_session_id: None,
            },
            created_by_user_id: "owner".to_owned(),
        }
    }

    fn fire(schedule_id: &str, expected: Option<i64>, at: i64) -> Fire {
        Fire {
            schedule_id: schedule_id.to_owned(),
            expected_last_fired_at: expected,
            fired_at: at,
            coalesced_count: 1,
            revision: 0,
            scheduled_at: 1000,
            cursor: 1000,
            status_after: ScheduleStatus::Done,
        }
    }

    #[tokio::test]
    async fn busy_decisions_are_recorded_and_tickets_of_one_rule_are_serial() {
        use meepo_core::BusyPolicy;
        use meepo_server_domain::due_fire;
        for (policy, outcome, total) in [
            (BusyPolicy::Wait, "created", 2),
            (BusyPolicy::IfIdle, "skipped_busy", 1),
            (BusyPolicy::Coalesce, "coalesced", 1),
        ] {
            let f = fixture().await;
            let mut input = cron();
            input.space_id = f.space.id.clone();
            input.timing = ScheduleTiming::Interval { seconds: 60 };
            input.policy.busy_policy = Some(policy);
            input.policy.max_fires = Some(2);
            let rule = f.store.create_schedule(input, 0).await.unwrap();
            let stale = due_fire(&rule, 60_000).unwrap();
            let mut edit = rule.clone();
            edit.status = ScheduleStatus::Paused;
            let paused = f.store.revise_schedule(edit, None).await.unwrap();
            assert_eq!(f.store.fire_schedule(stale).await.unwrap(), Fired::Skipped);
            assert!(matches!(
                f.store.revise_schedule(rule, None).await,
                Err(DomainError::Conflict(_))
            ));
            let mut active = paused;
            active.status = ScheduleStatus::Active;
            let mut rule = f.store.revise_schedule(active, None).await.unwrap();
            for at in [60_000, 120_000] {
                f.store
                    .fire_schedule(due_fire(&rule, at).unwrap())
                    .await
                    .unwrap();
                rule = f.store.get_schedule(&rule.id).await.unwrap();
            }
            assert_eq!(rule.status, ScheduleStatus::Done);
            assert_eq!(rule.last_outcome.as_deref(), Some(outcome));
            assert_eq!(rule.fire_count, 2);
            assert_eq!(
                f.store
                    .list_tickets(std::slice::from_ref(&f.space.id), "owner")
                    .await
                    .unwrap()
                    .len(),
                total
            );
            claim(&f, 120_000).await;
            assert!(
                f.store
                    .claim_runs("w1", LEASE, 120_001)
                    .await
                    .unwrap()
                    .is_empty()
            );
        }
    }

    #[tokio::test]
    async fn a_fire_creates_its_ticket_once() {
        let f = fixture().await;
        let mut input = cron();
        input.space_id = f.space.id.clone();
        let schedule = f.store.create_schedule(input, 1).await.unwrap();

        let fired = f
            .store
            .fire_schedule(fire(&schedule.id, None, 1_000))
            .await
            .unwrap();
        assert!(matches!(fired, Fired::Ticket(_)));
        let again = f
            .store
            .fire_schedule(fire(&schedule.id, None, 1_000))
            .await
            .unwrap();
        assert_eq!(again, Fired::Skipped);
        let after = f.store.get_schedule(&schedule.id).await.unwrap();
        assert_eq!(after.status, ScheduleStatus::Done);
        assert_eq!(
            f.store
                .list_tickets(std::slice::from_ref(&f.space.id), "owner")
                .await
                .unwrap()
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn a_session_wakeup_queues_a_system_turn_and_closing_deletes_it() {
        let f = fixture().await;
        let session = f.store.create_session(&f.space.id, "u1", 0).await.unwrap();
        let mut input = cron();
        input.space_id = f.space.id.clone();
        input.action = ScheduleAction::ResumeSession {
            session_id: session.id.clone(),
            prompt: "check the build @memory(build/rules)".to_owned(),
        };
        let schedule = f.store.create_schedule(input, 1).await.unwrap();
        let fired = f
            .store
            .fire_schedule(fire(&schedule.id, None, 1_000))
            .await
            .unwrap();
        let Fired::Turn(run) = fired else {
            panic!("expected a turn")
        };
        assert!(run.prompt.contains("<schedule-fire"));
        assert!(run.prompt.contains("check the build"));
        let refs = f.store.prompt_source(&run.id).await.unwrap().memories;
        assert_eq!(refs.len(), 1);
        assert!(refs[0].task && refs[0].path == "build/rules");

        let mut input = cron();
        input.space_id = f.space.id.clone();
        input.action = ScheduleAction::ResumeSession {
            session_id: session.id.clone(),
            prompt: "later".to_owned(),
        };
        let other = f.store.create_schedule(input, 2).await.unwrap();
        f.store.close_session(&session.id, 3).await.unwrap();
        let after = f.store.get_schedule(&other.id).await.unwrap();
        assert_eq!(after.status, ScheduleStatus::Deleted);
    }

    #[tokio::test]
    async fn a_session_holds_at_most_fifty_active_schedules() {
        let f = fixture().await;
        let session = f.store.create_session(&f.space.id, "u1", 0).await.unwrap();
        for _ in 0..50 {
            let mut input = cron();
            input.space_id = f.space.id.clone();
            input.action = ScheduleAction::ResumeSession {
                session_id: session.id.clone(),
                prompt: "p".to_owned(),
            };
            f.store.create_schedule(input, 1).await.unwrap();
        }
        let mut input = cron();
        input.space_id = f.space.id.clone();
        input.action = ScheduleAction::ResumeSession {
            session_id: session.id.clone(),
            prompt: "p".to_owned(),
        };
        let result = f.store.create_schedule(input, 1).await;
        assert!(matches!(result, Err(DomainError::Validation(_))));
    }

    #[tokio::test]
    async fn deleting_a_space_removes_its_tickets_and_schedules() {
        let f = fixture().await;
        ticket(&f, false, 1).await;
        let mut input = cron();
        input.space_id = f.space.id.clone();
        let schedule = f.store.create_schedule(input, 1).await.unwrap();
        claim(&f, 2).await;
        f.store.delete_space(&f.space.id).await.unwrap();
        assert!(matches!(
            f.store.get_schedule(&schedule.id).await,
            Err(DomainError::NotFound(_))
        ));
    }
}

#[tokio::test]
async fn timeout_never_retries_and_only_unconfirmed_writes_require_review() {
    for (tool, expected) in [
        ("read", TicketStatus::Failed),
        ("session_list", TicketStatus::Failed),
        ("session_search", TicketStatus::Failed),
        ("session_read", TicketStatus::Failed),
        ("write", TicketStatus::ManualReview),
    ] {
        let mut f = fixture().await;
        f.store = f.store.with_timeouts(None, 1);
        let session = f.store.create_session(&f.space.id, "u1", 0).await.unwrap();
        let mut input = new_ticket(&f, true);
        input.origin_session_id = Some(session.id.clone());
        let t = f.store.create_ticket(input, None, 1).await.unwrap();
        let run = claim(&f, 2).await;
        start(&f, &t.id, &run, 3).await;
        f.store
            .append_events(
                "w1",
                &run.0,
                run.1,
                vec![event(
                    2,
                    CanonicalEvent::ToolCall {
                        tool_name: tool.into(),
                        tool_call_id: "c".into(),
                        args: serde_json::json!({}),
                    },
                )],
                4,
            )
            .await
            .unwrap();
        assert_eq!(f.store.expire_leases(1003).await.unwrap().len(), 1);
        assert!(f.store.expire_leases(1004).await.unwrap().is_empty());
        assert_eq!(f.store.get_ticket(&t.id).await.unwrap().status, expected);
        assert_eq!(f.store.session_runs(&session.id).await.unwrap().len(), 1);
    }
}

mod retrieval_authority {
    use super::*;
    use meepo_server_domain::{Initiator, MemberStore, RetrievalChange, WebhookStore};

    struct Clock;
    impl meepo_core::Clock for Clock {
        fn now_ms(&self) -> i64 {
            2_000
        }
    }
    async fn lookup(f: &Fixture, run: &(String, u32)) -> bool {
        f.store
            .session_lookup(
                "w1",
                meepo_protocol::tool::ToolCallParams {
                    run_id: run.0.clone(),
                    dispatch_epoch: run.1,
                    binding_id: None,
                    name: "session_list".into(),
                    args: serde_json::json!({"scope":"space"}),
                    idempotency_key: "read".into(),
                },
                std::sync::Arc::new(Clock),
            )
            .await
            .is_ok()
    }
    #[tokio::test]
    async fn webhook_access_requires_an_explicit_grant_on_this_credential() {
        let f = fixture().await;
        let store = &f.store;
        let token = hash_token("example");
        store
            .set_webhook_token(&f.space.id, &token, 5)
            .await
            .unwrap();
        let actor = || Initiator::Webhook(token.clone());
        let unapproved = store
            .create_ticket_as(new_ticket(&f, false), None, 6, actor())
            .await
            .unwrap();
        store
            .change_retrieval(
                &f.space.id,
                "owner",
                RetrievalChange::Webhook { enabled: true },
                7,
            )
            .await
            .unwrap();
        let first = claim(&f, 8).await;
        start(&f, &unapproved.id, &first, 9).await;
        assert!(!lookup(&f, &first).await);
        let approved = store
            .create_ticket_as(new_ticket(&f, false), None, 10, actor())
            .await
            .unwrap();
        let second = claim(&f, 11).await;
        start(&f, &approved.id, &second, 12).await;
        assert!(lookup(&f, &second).await);
        store
            .set_webhook_token(&f.space.id, &hash_token("replacement"), 13)
            .await
            .unwrap();
        assert!(!lookup(&f, &second).await);
        assert!(
            store
                .create_ticket_as(new_ticket(&f, false), None, 14, actor())
                .await
                .is_err()
        );
    }
    #[tokio::test]
    async fn scheduled_ticket_rechecks_the_original_member_generation() {
        let f = fixture().await;
        f.store.add_member(&f.space.id, "ops", 1).await.unwrap();
        let schedule = f
            .store
            .create_schedule_as(
                NewSchedule {
                    policy: Default::default(),
                    space_id: f.space.id.clone(),
                    timing: ScheduleTiming::At { at: 1_000 },
                    action: ScheduleAction::CreateTicket {
                        objective: "digest".into(),
                        context_summary: None,
                        required_tags: None,
                        origin_session_id: None,
                    },
                    created_by_user_id: "ops".into(),
                },
                2,
                Initiator::Console("ops".into(), None),
            )
            .await
            .unwrap();
        let Fired::Ticket(created) = f
            .store
            .fire_schedule(Fire {
                schedule_id: schedule.id,
                expected_last_fired_at: None,
                fired_at: 1000,
                coalesced_count: 1,
                revision: 0,
                scheduled_at: 1000,
                cursor: 1000,
                status_after: ScheduleStatus::Done,
            })
            .await
            .unwrap()
        else {
            panic!("expected a ticket")
        };
        let run = claim(&f, 1001).await;
        start(&f, &created.id, &run, 1002).await;
        assert!(lookup(&f, &run).await);
        f.store
            .change_membership(
                &f.space.id,
                "owner",
                "ops",
                meepo_server_domain::MembershipAction::Remove,
                99,
            )
            .await
            .unwrap();
        f.store.add_member(&f.space.id, "ops", 1003).await.unwrap();
        assert!(!lookup(&f, &run).await);
    }
}

#[tokio::test]
async fn maintenance_cancels_a_held_ticket_and_preserves_pending_work() {
    use meepo_server_domain::{MaintenanceAction, MaintenanceChange, PauseScope, WorkerViewer};
    let f = fixture().await;
    let active = ticket(&f, true, 1).await;
    let run = claim(&f, 2).await;
    start(&f, &active.id, &run, 3).await;
    let pending = ticket(&f, true, 4).await;
    let viewer = WorkerViewer {
        user_id: "owner".into(),
        admin: false,
    };
    let change = |action, run_id| MaintenanceChange {
        action,
        run_id,
        scope: PauseScope::Space,
        space_id: Some(f.space.id.clone()),
    };
    f.store
        .maintain_worker(
            "w1",
            viewer.clone(),
            change(MaintenanceAction::Pause, None),
            5,
        )
        .await
        .unwrap();
    assert!(f.store.claim_runs("w1", LEASE, 6).await.unwrap().is_empty());
    let stopped = f
        .store
        .maintain_worker(
            "w1",
            viewer,
            change(MaintenanceAction::Cancel, Some(run.0.clone())),
            7,
        )
        .await
        .unwrap();
    assert_eq!(stopped.interrupted[0].run_id, run.0);
    assert_eq!(
        f.store.get_ticket(&active.id).await.unwrap().status,
        TicketStatus::Cancelled
    );
    assert_eq!(f.store.get_ticket(&pending.id).await.unwrap().attempt, 0);
}
