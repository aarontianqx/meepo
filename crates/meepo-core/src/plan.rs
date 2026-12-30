//! A bounded, public snapshot of progress for a single execution.
use serde::{Deserialize, Serialize};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TaskPlan {
    pub steps: Vec<Step>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    pub title: String,
    pub status: StepStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Deserialize, Serialize, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub enum StepStatus {
    Pending,
    InProgress,
    Waiting,
    Completed,
}

fn public_label(text: &str) -> bool {
    !text.trim().is_empty()
        && text.chars().count() <= 80
        && !text.contains(['<', '>', '@', '`', '/', '\\'])
        && !text.chars().any(char::is_control)
}

impl TaskPlan {
    pub fn valid(&self) -> bool {
        (1..=10).contains(&self.steps.len())
            && self
                .steps
                .iter()
                .filter(|s| s.status == StepStatus::InProgress)
                .count()
                <= 1
            && self.steps.iter().all(|s| {
                public_label(&s.title)
                    && match s.status {
                        StepStatus::Waiting => s.reason.as_deref().is_some_and(public_label),
                        _ => s.reason.is_none(),
                    }
            })
    }
}
