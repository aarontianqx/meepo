//! Schedules as the console, the agent's tools and the server's clock use them.

use std::sync::Arc;

use meepo_core::{Clock, DomainError, Schedule, ScheduleAction, ScheduleItem, ScheduleTiming};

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
    pub async fn create(
        &self,
        space_id: &str,
        timing: ScheduleTiming,
        action: ScheduleAction,
        created_by_user_id: &str,
    ) -> Result<Schedule, DomainError> {
        self.create_as(
            space_id,
            timing,
            action,
            created_by_user_id,
            crate::Initiator::Console(created_by_user_id.to_owned()),
        )
        .await
    }
    pub async fn create_as(
        &self,
        space_id: &str,
        timing: ScheduleTiming,
        action: ScheduleAction,
        created_by_user_id: &str,
        actor: crate::Initiator,
    ) -> Result<Schedule, DomainError> {
        let space = self.store.get_space(space_id).await?;
        self.store
            .create_schedule_as(
                NewSchedule {
                    space_id: space.id,
                    timing: normalize_timing(timing, &space.timezone)?,
                    action: normalize_action(action)?,
                    created_by_user_id: created_by_user_id.to_owned(),
                },
                self.clock.now_ms(),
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

    /// The active wake-ups of a session.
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

    /// Cancels a wake-up of `session_id`; any other schedule is reported as not found, so a
    /// session cannot probe or delete the schedules of others.
    pub async fn cancel_in_session(
        &self,
        session_id: &str,
        schedule_id: &str,
    ) -> Result<(), DomainError> {
        let owned = self
            .store
            .session_schedules(session_id)
            .await?
            .iter()
            .any(|schedule| schedule.id == schedule_id);
        if !owned {
            return Err(DomainError::NotFound(format!(
                "schedule {schedule_id} in session {session_id}"
            )));
        }
        self.store.cancel_schedule(schedule_id).await?;
        Ok(())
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
