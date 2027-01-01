//! Schedules: creation, listing and the atomic fire.

use async_trait::async_trait;
use meepo_core::{
    DomainError, Run, Schedule, ScheduleAction, ScheduleStatus, ScheduleTiming, Ticket,
};

/// A validated request for a new schedule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewSchedule {
    pub space_id: String,
    pub timing: ScheduleTiming,
    pub action: ScheduleAction,
    pub policy: meepo_core::SchedulePolicy,
    pub created_by_user_id: String,
}

/// What firing a schedule commits, decided by the scheduler from one look at the schedule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fire {
    pub schedule_id: String,
    /// The schedule's `last_fired_at` as the scheduler read it; the fire is skipped when another
    /// fire got there first.
    pub expected_last_fired_at: Option<i64>,
    pub fired_at: i64,
    /// How many due instants this fire stands for.
    pub coalesced_count: u32,
    pub revision: u32,
    pub scheduled_at: i64,
    pub cursor: i64,
    pub status_after: ScheduleStatus,
}

/// What a committed fire produced.
#[derive(Debug, Clone, PartialEq)]
pub enum Fired {
    Ticket(Ticket),
    Turn(Run),
    /// The busy policy suppressed work, or the observed schedule was no longer current.
    Skipped,
}

#[async_trait]
pub trait ScheduleStore: Send + Sync {
    /// Creates an active schedule. A `resume_session` action must name an open session of the
    /// space and stays within the per-session limit.
    async fn create_schedule_as(
        &self,
        schedule: NewSchedule,
        now: i64,
        actor: super::Initiator,
    ) -> Result<Schedule, DomainError>;
    async fn create_schedule(
        &self,
        schedule: NewSchedule,
        now: i64,
    ) -> Result<Schedule, DomainError> {
        self.create_schedule_as(schedule, now, super::Initiator::System)
            .await
    }

    async fn get_schedule(&self, schedule_id: &str) -> Result<Schedule, DomainError>;

    /// The schedules of the space in every status, oldest first.
    async fn list_schedules(
        &self,
        space_id: &str,
        viewer: &str,
    ) -> Result<Vec<Schedule>, DomainError>;

    /// Changes only editable fields under a revision fence.
    async fn revise_schedule(
        &self,
        schedule: Schedule,
        editor: Option<super::Initiator>,
    ) -> Result<Schedule, DomainError>;

    async fn managed_schedules(&self, run: &str, scope: &str)
    -> Result<Vec<Schedule>, DomainError>;
    async fn transfer(
        &self,
        id: &str,
        actor: &str,
        request: crate::windows::Handover,
        now: i64,
    ) -> Result<Schedule, DomainError>;

    /// Every active schedule, for the scheduler's tick.
    async fn active_schedules(&self) -> Result<Vec<Schedule>, DomainError>;

    /// Marks the schedule `deleted`; a schedule that is already deleted or done is returned as it is.
    async fn cancel_schedule(&self, schedule_id: &str) -> Result<Schedule, DomainError>;

    /// Commits a fire: advances the schedule, records it and creates its ticket or turn.
    async fn fire_schedule(&self, fire: Fire) -> Result<Fired, DomainError>;
}
