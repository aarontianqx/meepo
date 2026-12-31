//! The console API: every operation a signed-in person can ask for, with its authorization.
//! Transports translate requests into these calls and apply the [`Fallout`] they return.

use std::sync::Arc;

use meepo_core::{
    Clock, DomainError, EnrollmentRecord, MemoryActor, MemoryMetadata, MemorySearchHit, Run,
    RunView, Schedule, ScheduleAction, ScheduleItem, ScheduleTiming, Session, SessionEvent, Space,
    SpaceMember, SpaceRole, StoredEvent, Ticket, WorkerNode,
};
use serde::Serialize;

use crate::auth::{Identity, generate_token, hash_token};
use crate::memory::{MemoryService, MemoryWindow, MemoryWriteInput, ReadWindow};
use crate::ports::{
    AbortOutcome, Channel, ChannelInput, ChannelPatch, Fallout, IssueEnrollment, NewSpace,
    NewTicket, SessionItem, SpaceUpdate, SpaceUsage, Store, TicketAttempt, Turn,
};
use crate::registry::{ModelChoice, ModelInput, ModelOption, ProviderInput, ProviderView};
use crate::scheduler::ScheduleService;
use crate::webhook::{WebhookAuth, WebhookService, WebhookTicket};

/// Who the caller is, as `GET /api/me` shows it.
#[derive(schemars::JsonSchema, Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Me {
    pub user_id: String,
    pub display_name: String,
    pub is_admin: bool,
}

/// A space as the console shows it: with the group chats its channels route to it.
#[derive(schemars::JsonSchema, Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SpaceView {
    #[serde(flatten)]
    pub space: Space,
    pub bound_chat_ids: Vec<String>,
}

/// A freshly issued enrollment: the record and the one-time plaintext token.
#[derive(schemars::JsonSchema, Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IssuedEnrollment {
    #[serde(flatten)]
    pub record: EnrollmentRecord,
    pub token: String,
}

/// A turn the console posted: the transcript entry and the run it queued.
#[derive(schemars::JsonSchema, Debug, Clone, PartialEq, Serialize)]
pub struct PostedTurn {
    pub event: SessionEvent,
    pub run: RunView,
}

/// The console's operations over the store, each authorized against the caller.
pub struct ConsoleApi {
    store: Arc<dyn Store>,
    memory: Arc<MemoryService>,
    schedules: Arc<ScheduleService>,
    webhooks: Arc<WebhookService>,
    clock: Arc<dyn Clock>,
    admins: Vec<String>,
    /// A worker silent for longer than this counts as offline.
    offline_after_ms: i64,
}

impl ConsoleApi {
    pub fn new(
        store: Arc<dyn Store>,
        memory: Arc<MemoryService>,
        schedules: Arc<ScheduleService>,
        webhooks: Arc<WebhookService>,
        clock: Arc<dyn Clock>,
        admins: Vec<String>,
        offline_after_ms: i64,
    ) -> ConsoleApi {
        ConsoleApi {
            store,
            memory,
            schedules,
            webhooks,
            clock,
            admins,
            offline_after_ms,
        }
    }

    pub fn is_admin(&self, user_id: &str) -> bool {
        self.admins.iter().any(|admin| admin == user_id)
    }

    pub fn me(&self, who: &Identity) -> Me {
        Me {
            user_id: who.user_id.clone(),
            display_name: who.display_name.clone(),
            is_admin: self.is_admin(&who.user_id),
        }
    }

    /// Fails unless the caller is a global administrator.
    pub fn require_admin(&self, who: &Identity) -> Result<(), DomainError> {
        if self.is_admin(&who.user_id) {
            Ok(())
        } else {
            Err(DomainError::Unauthorized(
                "global administrator required".to_owned(),
            ))
        }
    }

    /// Only owners and operators may administer the space.
    pub async fn require_manager(
        &self,
        space_id: &str,
        who: &Identity,
    ) -> Result<SpaceRole, DomainError> {
        self.store
            .role_of(space_id, &who.user_id)
            .await?
            .filter(|r| matches!(r, SpaceRole::Owner | SpaceRole::Operator))
            .ok_or_else(|| {
                DomainError::Unauthorized(format!(
                    "management access required for space {space_id}"
                ))
            })
    }

    async fn require_owner(&self, space_id: &str, who: &Identity) -> Result<(), DomainError> {
        match self.require_manager(space_id, who).await? {
            SpaceRole::Owner => Ok(()),
            SpaceRole::Operator | SpaceRole::Member => {
                Err(DomainError::Unauthorized("space owner required".to_owned()))
            }
        }
    }

    // --- spaces ---

    pub async fn list_spaces(&self, who: &Identity) -> Result<Vec<SpaceView>, DomainError> {
        let spaces = self.store.list_spaces(&who.user_id).await?;
        let channels = self.store.list_channels().await?;
        Ok(spaces
            .into_iter()
            .map(|space| view(space, &channels))
            .collect())
    }

    pub async fn get_space(
        &self,
        space_id: &str,
        who: &Identity,
    ) -> Result<SpaceView, DomainError> {
        self.require_manager(space_id, who).await?;
        self.space_view(space_id).await
    }

    pub async fn create_space(
        &self,
        who: &Identity,
        input: NewSpace,
    ) -> Result<SpaceView, DomainError> {
        let space = self
            .store
            .create_space(&who.user_id, input, self.clock.now_ms())
            .await?;
        Ok(view(space, &[]))
    }

    pub async fn update_space(
        &self,
        space_id: &str,
        who: &Identity,
        update: SpaceUpdate,
    ) -> Result<SpaceView, DomainError> {
        self.require_manager(space_id, who).await?;
        self.store
            .update_space(space_id, update, self.clock.now_ms())
            .await?;
        self.space_view(space_id).await
    }

    /// Deletes the space with everything in it; the owner only.
    pub async fn delete_space(
        &self,
        space_id: &str,
        who: &Identity,
    ) -> Result<Fallout, DomainError> {
        self.require_owner(space_id, who).await?;
        self.store.delete_space(space_id).await
    }

    pub async fn set_space_model(
        &self,
        space_id: &str,
        who: &Identity,
        choice: Option<ModelChoice>,
    ) -> Result<SpaceView, DomainError> {
        self.require_manager(space_id, who).await?;
        self.store.set_space_model(space_id, choice).await?;
        self.space_view(space_id).await
    }

    /// Moves the space's main sessions to `worker_id`, which must be enrolled for it.
    pub async fn switch_binding(
        &self,
        space_id: &str,
        who: &Identity,
        worker_id: &str,
    ) -> Result<(SpaceView, Fallout), DomainError> {
        self.require_manager(space_id, who).await?;
        let (_, fallout) = self
            .store
            .switch_binding(space_id, worker_id, self.clock.now_ms())
            .await?;
        Ok((self.space_view(space_id).await?, fallout))
    }

    pub async fn space_usage(
        &self,
        space_id: &str,
        who: &Identity,
    ) -> Result<SpaceUsage, DomainError> {
        self.require_manager(space_id, who).await?;
        self.store.space_usage(space_id).await
    }

    pub async fn space_channels(
        &self,
        space_id: &str,
        who: &Identity,
    ) -> Result<Vec<Channel>, DomainError> {
        self.require_manager(space_id, who).await?;
        let channels = self.store.list_channels().await?;
        Ok(channels
            .into_iter()
            .filter(|c| c.space_id == space_id)
            .collect())
    }

    pub async fn bind_chats(
        &self,
        space_id: &str,
        who: &Identity,
        channel_id: &str,
        chat_ids: Vec<String>,
    ) -> Result<(), DomainError> {
        self.require_manager(space_id, who).await?;
        self.store
            .bind_chats(space_id, channel_id, chat_ids, self.clock.now_ms())
            .await
    }

    async fn space_view(&self, space_id: &str) -> Result<SpaceView, DomainError> {
        let space = self.store.get_space(space_id).await?;
        let channels = self.store.list_channels().await?;
        Ok(view(space, &channels))
    }

    // --- members ---

    pub async fn retrieval_settings(
        &self,
        id: &str,
        who: &Identity,
    ) -> Result<crate::RetrievalSettings, DomainError> {
        self.require_manager(id, who).await?;
        self.store.retrieval_settings(id).await
    }
    pub async fn change_retrieval(
        &self,
        id: &str,
        who: &Identity,
        change: crate::RetrievalChange,
    ) -> Result<crate::RetrievalSettings, DomainError> {
        self.require_owner(id, who).await?;
        self.store
            .change_retrieval(id, &who.user_id, change, self.clock.now_ms())
            .await?;
        self.retrieval_settings(id, who).await
    }

    pub async fn list_members(
        &self,
        space_id: &str,
        who: &Identity,
    ) -> Result<Vec<SpaceMember>, DomainError> {
        self.require_manager(space_id, who).await?;
        self.store.list_members(space_id).await
    }

    pub async fn add_member(
        &self,
        space_id: &str,
        who: &Identity,
        user_id: &str,
    ) -> Result<SpaceMember, DomainError> {
        self.require_manager(space_id, who).await?;
        let user_id = user_id.trim();
        if user_id.is_empty() {
            return Err(DomainError::Validation(
                "userId must not be empty".to_owned(),
            ));
        }
        self.store
            .add_member(space_id, user_id, self.clock.now_ms())
            .await
    }

    pub async fn remove_member(
        &self,
        space_id: &str,
        who: &Identity,
        user_id: &str,
    ) -> Result<(), DomainError> {
        self.require_owner(space_id, who).await?;
        self.store.remove_member(space_id, user_id).await
    }

    pub async fn transfer_owner(
        &self,
        space_id: &str,
        who: &Identity,
        to: &str,
    ) -> Result<(), DomainError> {
        self.require_owner(space_id, who).await?;
        if to.trim().is_empty() {
            return Err(DomainError::Validation(
                "the new owner's userId is required".to_owned(),
            ));
        }
        self.store
            .transfer_owner(space_id, &who.user_id, to.trim())
            .await
    }

    // --- workers and enrollments ---

    fn viewer(&self, who: &Identity) -> crate::WorkerViewer {
        crate::WorkerViewer {
            user_id: who.user_id.clone(),
            admin: self.is_admin(&who.user_id),
        }
    }

    pub async fn list_workers(
        &self,
        who: &Identity,
        space_id: Option<&str>,
    ) -> Result<Vec<WorkerNode>, DomainError> {
        if let Some(id) = space_id {
            self.require_manager(id, who).await?;
        }
        self.store
            .list_workers(
                space_id,
                self.clock.now_ms(),
                self.offline_after_ms,
                self.viewer(who),
            )
            .await
    }

    pub async fn get_worker(
        &self,
        who: &Identity,
        worker_id: &str,
    ) -> Result<WorkerNode, DomainError> {
        self.store
            .get_worker(
                worker_id,
                self.clock.now_ms(),
                self.offline_after_ms,
                self.viewer(who),
            )
            .await
    }

    pub async fn maintain_worker(
        &self,
        who: &Identity,
        worker_id: &str,
        change: crate::MaintenanceChange,
    ) -> Result<Fallout, DomainError> {
        self.store
            .maintain_worker(worker_id, self.viewer(who), change, self.clock.now_ms())
            .await
    }

    /// Tokens covering `space_id`, or every token the caller issued.
    pub async fn list_enrollments(
        &self,
        who: &Identity,
        space_id: Option<&str>,
    ) -> Result<Vec<EnrollmentRecord>, DomainError> {
        match space_id {
            Some(space_id) => {
                self.require_manager(space_id, who).await?;
                self.store.list_enrollments(space_id).await
            }
            None => self.store.list_enrollments_issued_by(&who.user_id).await,
        }
    }

    pub async fn issue_enrollment(
        &self,
        who: &Identity,
        space_ids: Vec<String>,
        label: Option<String>,
        expires_at: Option<i64>,
    ) -> Result<IssuedEnrollment, DomainError> {
        let token = generate_token();
        let input = IssueEnrollment {
            space_ids,
            issued_by: who.user_id.clone(),
            label: label.map(|l| l.trim().to_owned()).filter(|l| !l.is_empty()),
            expires_at,
        };
        let record = self
            .store
            .issue_enrollment(input, &hash_token(&token), self.clock.now_ms())
            .await?;
        Ok(IssuedEnrollment { record, token })
    }

    pub async fn add_enrollment_space(
        &self,
        who: &Identity,
        enrollment_id: &str,
        space_id: &str,
    ) -> Result<EnrollmentRecord, DomainError> {
        self.store
            .add_enrollment_space(enrollment_id, space_id, &who.user_id, self.clock.now_ms())
            .await
    }

    pub async fn revoke_enrollment(
        &self,
        who: &Identity,
        enrollment_id: &str,
    ) -> Result<crate::Fallout, DomainError> {
        self.store
            .revoke_enrollment(enrollment_id, &who.user_id, self.clock.now_ms())
            .await
    }

    async fn managed_space_ids(&self, who: &Identity) -> Result<Vec<String>, DomainError> {
        let memberships = self.store.managed_memberships(&who.user_id).await?;
        Ok(memberships.into_iter().map(|m| m.space_id).collect())
    }

    // --- sessions and runs ---

    pub async fn open_session(
        &self,
        who: &Identity,
        space_id: &str,
    ) -> Result<Session, DomainError> {
        self.require_manager(space_id, who).await?;
        self.store
            .create_session(space_id, &who.user_id, self.clock.now_ms())
            .await
    }

    pub async fn windows(
        &self,
        who: &Identity,
        space: &str,
        change: Option<(String, i64, crate::windows::WindowChange)>,
    ) -> Result<(Vec<crate::windows::WindowInfo>, Fallout), DomainError> {
        self.require_manager(space, who).await?;
        self.store.windows(space, change, self.clock.now_ms()).await
    }
    pub async fn list_sessions(
        &self,
        who: &Identity,
        space_id: &str,
        filter: crate::SessionFilter,
    ) -> Result<crate::SessionPage, DomainError> {
        self.require_manager(space_id, who).await?;
        self.store.list_sessions(space_id, filter).await
    }

    pub async fn session_item(&self, who: &Identity, id: &str) -> Result<SessionItem, DomainError> {
        let item = self.store.session_item(id).await?;
        self.require_manager(&item.session.space_id, who).await?;
        Ok(item)
    }

    pub async fn session_changes(
        &self,
        who: &Identity,
        id: &str,
        after: i64,
    ) -> Result<Vec<SessionItem>, DomainError> {
        self.require_manager(id, who).await?;
        self.store.session_changes(id, after).await
    }

    pub async fn overview(
        &self,
        who: &Identity,
        id: &str,
    ) -> Result<crate::SpaceOverview, DomainError> {
        self.require_manager(id, who).await?;
        self.store.overview(id).await
    }

    /// The session, once the caller is known to belong to its space.
    pub async fn session_for(
        &self,
        who: &Identity,
        session_id: &str,
    ) -> Result<Session, DomainError> {
        let session = self.store.get_session(session_id).await?;
        self.require_manager(&session.space_id, who).await?;
        Ok(session)
    }

    pub async fn session_events(
        &self,
        who: &Identity,
        session_id: &str,
        after_seq: u64,
        limit: u32,
    ) -> Result<Vec<SessionEvent>, DomainError> {
        self.session_for(who, session_id).await?;
        self.store
            .session_events(session_id, after_seq, limit)
            .await
    }

    pub async fn session_runs(
        &self,
        who: &Identity,
        session_id: &str,
    ) -> Result<Vec<Run>, DomainError> {
        self.session_for(who, session_id).await?;
        self.store.session_runs(session_id).await
    }

    /// Posts a message of the caller's own (`user`) or an attributed note (`note`).
    pub async fn post_user_turn(
        &self,
        who: &Identity,
        session_id: &str,
        text: String,
    ) -> Result<PostedTurn, DomainError> {
        let turn = Turn::User {
            text,
            author_id: who.user_id.clone(),
            author_name: who.display_name.clone(),
        };
        self.post(who, session_id, turn).await
    }

    pub async fn post_console_note(
        &self,
        who: &Identity,
        session_id: &str,
        text: String,
    ) -> Result<PostedTurn, DomainError> {
        let turn = Turn::ConsoleNote {
            author_id: who.user_id.clone(),
            text,
            from: who.display_name.clone(),
        };
        self.post(who, session_id, turn).await
    }

    async fn post(
        &self,
        who: &Identity,
        session_id: &str,
        turn: Turn,
    ) -> Result<PostedTurn, DomainError> {
        self.session_for(who, session_id).await?;
        let (event, run) = self
            .store
            .post_turn(session_id, turn, self.clock.now_ms())
            .await?;
        Ok(PostedTurn {
            event,
            run: run.into(),
        })
    }

    pub async fn abort_run(
        &self,
        who: &Identity,
        session_id: &str,
        run_id: &str,
    ) -> Result<AbortOutcome, DomainError> {
        self.session_for(who, session_id).await?;
        self.store
            .abort_run(session_id, run_id, self.clock.now_ms())
            .await
    }

    pub async fn close_session(
        &self,
        who: &Identity,
        session_id: &str,
    ) -> Result<(Session, Fallout), DomainError> {
        self.session_for(who, session_id).await?;
        self.store
            .close_session(session_id, self.clock.now_ms())
            .await
    }

    pub async fn run_for(&self, who: &Identity, run_id: &str) -> Result<Run, DomainError> {
        let run = self.store.get_run(run_id).await?;
        self.require_manager(&run.space_id, who).await?;
        Ok(run)
    }

    pub async fn run_events(
        &self,
        who: &Identity,
        run_id: &str,
    ) -> Result<Vec<StoredEvent>, DomainError> {
        self.run_for(who, run_id).await?;
        self.store.run_events(run_id).await
    }

    // --- tickets ---

    /// Creates a ticket in the space the caller belongs to.
    pub async fn create_ticket(
        &self,
        who: &Identity,
        ticket: NewTicket,
    ) -> Result<Ticket, DomainError> {
        self.require_manager(&ticket.space_id, who).await?;
        self.store
            .create_ticket_as(
                ticket,
                None,
                self.clock.now_ms(),
                crate::Initiator::Console(who.user_id.clone()),
            )
            .await
    }

    /// The tickets of one space, or of every space the caller belongs to.
    pub async fn list_tickets(
        &self,
        who: &Identity,
        space_id: Option<&str>,
    ) -> Result<Vec<Ticket>, DomainError> {
        let spaces = match space_id {
            Some(space_id) => {
                self.require_manager(space_id, who).await?;
                vec![space_id.to_owned()]
            }
            None => self.managed_space_ids(who).await?,
        };
        self.store.list_tickets(&spaces).await
    }

    pub async fn get_ticket(&self, who: &Identity, ticket_id: &str) -> Result<Ticket, DomainError> {
        let ticket = self.store.get_ticket(ticket_id).await?;
        self.require_manager(&ticket.space_id, who).await?;
        Ok(ticket)
    }

    pub async fn ticket_attempts(
        &self,
        who: &Identity,
        ticket_id: &str,
    ) -> Result<Vec<TicketAttempt>, DomainError> {
        self.get_ticket(who, ticket_id).await?;
        self.store.ticket_attempts(ticket_id).await
    }

    pub async fn requeue_ticket(
        &self,
        who: &Identity,
        ticket_id: &str,
    ) -> Result<Ticket, DomainError> {
        self.get_ticket(who, ticket_id).await?;
        self.store
            .requeue_ticket(ticket_id, self.clock.now_ms())
            .await
    }

    pub async fn abandon_ticket(
        &self,
        who: &Identity,
        ticket_id: &str,
    ) -> Result<Ticket, DomainError> {
        self.get_ticket(who, ticket_id).await?;
        self.store
            .abandon_ticket(ticket_id, self.clock.now_ms())
            .await
    }

    /// Cancels the ticket; the fallout lists the runs whose workers must be told to stop.
    pub async fn cancel_ticket(
        &self,
        who: &Identity,
        ticket_id: &str,
    ) -> Result<(Ticket, Fallout), DomainError> {
        self.get_ticket(who, ticket_id).await?;
        self.store
            .cancel_ticket(ticket_id, self.clock.now_ms())
            .await
    }

    // --- schedules ---

    pub async fn list_schedules(
        &self,
        who: &Identity,
        space_id: &str,
    ) -> Result<Vec<ScheduleItem>, DomainError> {
        self.require_manager(space_id, who).await?;
        self.schedules.list(space_id).await
    }

    pub async fn create_schedule(
        &self,
        who: &Identity,
        space_id: &str,
        timing: ScheduleTiming,
        action: ScheduleAction,
        policy: meepo_core::SchedulePolicy,
    ) -> Result<Schedule, DomainError> {
        self.require_manager(space_id, who).await?;
        self.schedules
            .create_as(
                space_id,
                timing,
                action,
                policy,
                &who.user_id,
                crate::Initiator::Console(who.user_id.clone()),
            )
            .await
    }

    pub async fn transfer_schedule(
        &self,
        who: &Identity,
        id: &str,
        body: crate::windows::Handover,
    ) -> Result<Schedule, DomainError> {
        let schedule = self.schedules.get(id).await?;
        self.require_manager(&schedule.space_id, who).await?;
        self.store
            .transfer(id, &who.user_id, body, self.clock.now_ms())
            .await
    }

    pub async fn change_schedule(
        &self,
        who: &Identity,
        id: &str,
        revision: u32,
        change: meepo_core::ScheduleChange,
    ) -> Result<Schedule, DomainError> {
        let schedule = self.schedules.get(id).await?;
        self.require_manager(&schedule.space_id, who).await?;
        if revision != schedule.revision {
            return Err(DomainError::Conflict(
                "Schedule changed, refresh and retry".into(),
            ));
        }
        self.schedules
            .change(
                schedule,
                change,
                crate::Initiator::Console(who.user_id.clone()),
            )
            .await
    }

    pub async fn cancel_schedule(
        &self,
        who: &Identity,
        schedule_id: &str,
    ) -> Result<Schedule, DomainError> {
        let schedule = self.schedules.get(schedule_id).await?;
        self.require_manager(&schedule.space_id, who).await?;
        self.schedules.cancel(schedule_id).await
    }

    // --- webhook token ---

    /// Creates a ticket from a webhook request on behalf of a signed-in manager.
    pub async fn create_webhook_ticket(
        &self,
        who: &Identity,
        space_id: &str,
        request: WebhookTicket,
        idempotency_key: Option<&str>,
    ) -> Result<Ticket, DomainError> {
        self.require_manager(space_id, who).await?;
        self.webhooks
            .create_ticket(
                space_id,
                WebhookAuth::Manager(who.user_id.clone()),
                request,
                idempotency_key,
            )
            .await
    }

    /// Creates a ticket from a webhook request carrying the space's token.
    pub async fn create_token_ticket(
        &self,
        space_id: &str,
        token: String,
        request: WebhookTicket,
        idempotency_key: Option<&str>,
    ) -> Result<Ticket, DomainError> {
        self.webhooks
            .create_ticket(
                space_id,
                WebhookAuth::Token(token),
                request,
                idempotency_key,
            )
            .await
    }

    /// Issues or rotates the space's webhook token; the plaintext is returned once.
    pub async fn issue_webhook_token(
        &self,
        who: &Identity,
        space_id: &str,
    ) -> Result<String, DomainError> {
        self.require_manager(space_id, who).await?;
        self.webhooks.issue_token(space_id).await
    }

    pub async fn revoke_webhook_token(
        &self,
        who: &Identity,
        space_id: &str,
    ) -> Result<(), DomainError> {
        self.require_manager(space_id, who).await?;
        self.webhooks.revoke_token(space_id).await?;
        Ok(())
    }

    // --- memory ---

    pub async fn memory_list(
        &self,
        who: &Identity,
        space_id: &str,
        prefix: Option<&str>,
        limit: Option<u64>,
    ) -> Result<Vec<MemoryMetadata>, DomainError> {
        self.require_manager(space_id, who).await?;
        self.memory.list(space_id, prefix, limit).await
    }

    pub async fn memory_search(
        &self,
        who: &Identity,
        space_id: &str,
        query: &str,
        prefix: Option<&str>,
        limit: Option<u64>,
    ) -> Result<Vec<MemorySearchHit>, DomainError> {
        self.require_manager(space_id, who).await?;
        self.memory.search(space_id, query, prefix, limit).await
    }

    pub async fn memory_read(
        &self,
        who: &Identity,
        space_id: &str,
        path: &str,
        window: ReadWindow,
    ) -> Result<MemoryWindow, DomainError> {
        self.require_manager(space_id, who).await?;
        self.memory.read(space_id, path, window).await
    }

    pub async fn memory_write(
        &self,
        who: &Identity,
        space_id: &str,
        path: &str,
        input: MemoryWriteInput,
    ) -> Result<MemoryMetadata, DomainError> {
        self.require_manager(space_id, who).await?;
        let actor = MemoryActor::Console {
            user_id: who.user_id.clone(),
        };
        self.memory.write(space_id, path, input, actor).await
    }

    /// Deletes an entry; returns the tombstone's revision.
    pub async fn memory_delete(
        &self,
        who: &Identity,
        space_id: &str,
        path: &str,
        expected_revision: u64,
    ) -> Result<u64, DomainError> {
        self.require_manager(space_id, who).await?;
        self.memory.delete(space_id, path, expected_revision).await
    }

    // --- administrator registries ---

    pub async fn list_providers(&self, who: &Identity) -> Result<Vec<ProviderView>, DomainError> {
        self.require_admin(who)?;
        self.store.list_providers().await
    }

    pub async fn upsert_provider(
        &self,
        who: &Identity,
        input: ProviderInput,
    ) -> Result<ProviderView, DomainError> {
        self.require_admin(who)?;
        self.store.upsert_provider(input, self.clock.now_ms()).await
    }

    pub async fn delete_provider(&self, who: &Identity, id: &str) -> Result<(), DomainError> {
        self.require_admin(who)?;
        self.store.delete_provider(id).await
    }

    /// Open to every signed-in user: the selector of a space's settings.
    pub async fn list_models(&self) -> Result<Vec<ModelOption>, DomainError> {
        self.store.list_models().await
    }

    pub async fn upsert_model(
        &self,
        who: &Identity,
        input: ModelInput,
    ) -> Result<ModelOption, DomainError> {
        self.require_admin(who)?;
        self.store.upsert_model(input, self.clock.now_ms()).await
    }

    pub async fn delete_model(&self, who: &Identity, id: &str) -> Result<(), DomainError> {
        self.require_admin(who)?;
        self.store.delete_model(id).await
    }

    pub async fn global_instructions(&self, who: &Identity) -> Result<String, DomainError> {
        self.require_admin(who)?;
        self.store.global_instructions().await
    }

    pub async fn set_global_instructions(
        &self,
        who: &Identity,
        text: &str,
    ) -> Result<String, DomainError> {
        self.require_admin(who)?;
        self.store.set_global_instructions(text).await
    }

    pub async fn list_channels(&self, who: &Identity) -> Result<Vec<Channel>, DomainError> {
        self.require_admin(who)?;
        self.store.list_channels().await
    }

    pub async fn create_channel(
        &self,
        who: &Identity,
        input: ChannelInput,
    ) -> Result<Channel, DomainError> {
        self.require_admin(who)?;
        self.store.create_channel(input, self.clock.now_ms()).await
    }

    pub async fn update_channel(
        &self,
        who: &Identity,
        id: &str,
        patch: ChannelPatch,
    ) -> Result<Channel, DomainError> {
        self.require_admin(who)?;
        self.store
            .update_channel(id, patch, self.clock.now_ms())
            .await
    }

    pub async fn delete_channel(&self, who: &Identity, id: &str) -> Result<(), DomainError> {
        self.require_admin(who)?;
        self.store.delete_channel(id).await
    }
}

fn view(space: Space, channels: &[Channel]) -> SpaceView {
    let mut bound_chat_ids: Vec<String> = Vec::new();
    for channel in channels.iter().filter(|c| c.space_id == space.id) {
        for chat in &channel.bound_chat_ids {
            if !bound_chat_ids.contains(chat) {
                bound_chat_ids.push(chat.clone());
            }
        }
    }
    SpaceView {
        space,
        bound_chat_ids,
    }
}
