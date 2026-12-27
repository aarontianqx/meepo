//! Schedules as the console, the agent's tools and the server's clock use them.

use std::sync::Arc;

use meepo_core::{
    Clock, DomainError, Schedule, ScheduleAction, ScheduleChange, ScheduleItem, SchedulePolicy,
    ScheduleStatus, ScheduleTiming,
};

use crate::ports::{Fired, NewSchedule, Store};
use crate::schedule_rules::{due_fire, next_fire_at, normalize_action, normalize_timing};

/// What one tick of the clock committed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TickReport {
    /// Tickets created by `create_ticket` fires.
    pub tickets: u32,
    /// Turns queued by `resume_session` fires.
    pub turns: u32,
    /// Schedules whose fire failed; the next tick retries them.
    pub failures: Vec<String>,
}

impl TickReport {
    /// Whether the tick produced work a worker could pick up.
    pub fn produced_work(&self) -> bool {
        self.tickets + self.turns > 0
    }
}

pub struct ScheduleService {
    store: Arc<dyn Store>,
    clock: Arc<dyn Clock>,
}

impl ScheduleService {
    pub fn new(store: Arc<dyn Store>, clock: Arc<dyn Clock>) -> ScheduleService {
        ScheduleService { store, clock }
    }

    /// Creates a schedule for the space; a cron timezone defaults to the space's.
    pub async fn create_as(
        &self,
        space_id: &str,
        timing: ScheduleTiming,
        action: ScheduleAction,
        policy: SchedulePolicy,
        created_by_user_id: &str,
        actor: crate::Initiator,
    ) -> Result<Schedule, DomainError> {
        let space = self.store.get_space(space_id).await?;
        let now = self.clock.now_ms();
        let timing = normalize_timing(timing, &space.timezone)?;
        crate::schedule_rules::validate_policy(policy, &timing, 0, now)?;
        self.store
            .create_schedule_as(
                NewSchedule {
                    space_id: space.id,
                    timing,
                    policy,
                    action: normalize_action(action)?,
                    created_by_user_id: created_by_user_id.to_owned(),
                },
                now,
                actor,
            )
            .await
    }

    /// The space's schedules with the instant each fires next.
    pub async fn list(&self, space_id: &str) -> Result<Vec<ScheduleItem>, DomainError> {
        Ok(self
            .store
            .list_schedules(space_id)
            .await?
            .into_iter()
            .map(item)
            .collect())
    }

    /// Active and paused rules managed by a session.
    pub async fn session_schedules(
        &self,
        session_id: &str,
    ) -> Result<Vec<ScheduleItem>, DomainError> {
        Ok(self
            .store
            .session_schedules(session_id)
            .await?
            .into_iter()
            .map(item)
            .collect())
    }

    pub async fn get(&self, schedule_id: &str) -> Result<Schedule, DomainError> {
        self.store.get_schedule(schedule_id).await
    }

    pub async fn cancel(&self, schedule_id: &str) -> Result<Schedule, DomainError> {
        self.store.cancel_schedule(schedule_id).await
    }

    pub async fn owned(&self, session_id: &str, id: &str) -> Result<Schedule, DomainError> {
        self.store
            .session_schedules(session_id)
            .await?
            .into_iter()
            .find(|s| s.id == id)
            .ok_or_else(|| DomainError::NotFound("Schedule not found in this session".into()))
    }

    pub async fn change(
        &self,
        mut s: Schedule,
        change: ScheduleChange,
        actor: crate::Initiator,
    ) -> Result<Schedule, DomainError> {
        let now = self.clock.now_ms();
        use ScheduleStatus::{Active, Paused};
        let mut editor = None;
        match (s.status, change) {
            (Active, ScheduleChange::Pause) => s.status = Paused,
            (Paused, ScheduleChange::Resume) => {
                s.cursor = now;
                s.status = Active;
            }
            (
                Active | Paused,
                ScheduleChange::Update {
                    timing,
                    instruction,
                    policy,
                },
            ) => {
                if timing.is_none() && instruction.is_none() && policy.is_none() {
                    return Err(DomainError::Validation(
                        "Supply at least one field to update".into(),
                    ));
                }
                if let Some(timing) = timing {
                    let zone = self.store.get_space(&s.space_id).await?.timezone;
                    let timing = normalize_timing(timing, &zone)?;
                    if s.timing != timing {
                        s.cursor = now;
                        s.timing = timing;
                    }
                }
                if let Some(text) = instruction {
                    let previous = s.action.clone();
                    match &mut s.action {
                        ScheduleAction::CreateTicket { objective, .. } => *objective = text,
                        ScheduleAction::ResumeSession { prompt, .. } => *prompt = text,
                    }
                    s.action = normalize_action(s.action)?;
                    if s.action != previous {
                        editor = Some(actor);
                    }
                }
                if let Some(policy) = policy {
                    if policy.end_at != s.policy.end_at
                        && policy.end_at.is_some_and(|end| end <= now)
                    {
                        return Err(DomainError::Validation("Choose a future end time".into()));
                    }
                    s.policy = policy;
                }
            }
            _ => return Err(DomainError::Conflict("Invalid schedule transition".into())),
        }
        crate::schedule_rules::validate_policy(s.policy, &s.timing, s.fire_count, s.cursor)?;
        self.store.revise_schedule(s, editor).await
    }

    /// Fires every schedule that is due. Each fire is its own transaction, so one failing
    /// schedule does not hold up the others.
    pub async fn tick(&self) -> Result<TickReport, DomainError> {
        let now = self.clock.now_ms();
        let mut report = TickReport::default();
        for schedule in self.store.active_schedules().await? {
            let Some(fire) = due_fire(&schedule, now) else {
                continue;
            };
            match self.store.fire_schedule(fire).await {
                Ok(Fired::Ticket(_)) => report.tickets += 1,
                Ok(Fired::Turn(_)) => report.turns += 1,
                Ok(Fired::Skipped) => {}
                Err(error) => report.failures.push(format!("{}: {error}", schedule.id)),
            }
        }
        Ok(report)
    }
}

/// A schedule with its next fire.
pub fn item(schedule: Schedule) -> ScheduleItem {
    ScheduleItem {
        next_fire_at: next_fire_at(&schedule),
        schedule,
    }
}
