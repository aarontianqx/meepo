//! A successful replacement is the snapshot. Keeping it in the tool result makes
//! the plan recoverable from history without a second mutable task store.
use crate::{Tool, ToolOutput, ToolSpec};
use async_trait::async_trait;
use meepo_core::TaskPlan as Plan;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

pub struct UpdatePlan;

pub(crate) const REMINDER: &str =
    "Check your current plan. Use update_plan only if progress or waiting conditions changed.";

#[async_trait]
impl Tool for UpdatePlan {
    fn exclusive(&self, _: &Value) -> Vec<String> {
        vec!["update_plan".into()]
    }
    fn spec(&self) -> ToolSpec {
        let label = json!({"type":"string","minLength":1,"maxLength":80});
        let step = json!({
            "type":"object",
            "required":["title","status"],
            "additionalProperties":false,
            "properties":{
                "title":label,
                "status":{"type":"string","enum":["pending","in_progress","waiting","completed"]},
                "reason":label
            }
        });
        ToolSpec {
            name: "update_plan".into(),
            description: include_str!("../prompts/plan.md").trim().into(),
            parameters: json!({
                "type":"object","required":["steps"],"additionalProperties":false,
                "properties":{"steps":{"type":"array","minItems":1,"maxItems":10,"items":step}}
            }),
        }
    }
    async fn call(&self, _: &str, args: Value, _: CancellationToken) -> ToolOutput {
        if let Ok(plan) = serde_json::from_value::<Plan>(args)
            && plan.valid()
            && let Ok(text) = serde_json::to_string(&plan)
        {
            ToolOutput {
                text,
                ..Default::default()
            }
        } else {
            ToolOutput {
                is_error:true,
                text:"Expected 1–10 public steps, at most one in_progress, reason required only for waiting. Use 1–80 characters per label, no paths, markup, mentions or line breaks.".into(),
                ..Default::default()
            }
        }
    }
}

#[derive(Default)]
pub(crate) struct Progress {
    pub snapshot: String,
    pub position: Option<usize>,
    batches: u8,
    unfinished: bool,
}

impl Progress {
    pub fn replace(&mut self, text: &str, position: usize) {
        self.position = Some(position);
        if text != self.snapshot {
            self.snapshot = text.to_owned();
            self.batches = 0;
            self.unfinished = serde_json::from_str::<Plan>(text).is_ok_and(|p| {
                p.steps
                    .iter()
                    .any(|s| s.status != meepo_core::StepStatus::Completed)
            });
        }
    }
    pub fn reminder_due(&self) -> bool {
        self.unfinished && self.batches == 11
    }
    pub fn reminder(&mut self) -> bool {
        self.batches = self.batches.saturating_add(1);
        // The replacement batch itself is the baseline.
        self.reminder_due()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reminders_count_batches_and_only_reset_on_changes() {
        let mut p = Progress::default();
        let snapshot =
            r#"{"steps":[{"title":"Read","status":"waiting","reason":"Needs approval"}]}"#;
        p.replace(snapshot, 0);
        for i in 0..30 {
            p.replace(snapshot, i);
            assert_eq!(p.reminder(), i == 10);
        }
        p.replace(r#"{"steps":[{"title":"Read","status":"completed"}]}"#, 31);
        assert!(!(0..30).any(|_| p.reminder()));
    }
    #[test]
    fn only_valid_public_snapshots_are_accepted() {
        for steps in [
            json!([]),
            json!([{"title":"x","status":"waiting"}]),
            json!([{"title":"x","status":"pending","reason":"later"}]),
            json!([{"title":"x","status":"in_progress"},{"title":"y","status":"in_progress"}]),
            json!([{"title":"<at>","status":"completed"}]),
        ] {
            assert!(
                !serde_json::from_value::<Plan>(json!({"steps":steps})).is_ok_and(|p| p.valid())
            );
        }
    }
}
