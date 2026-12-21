//! A run as the console and the REST API show it.

use serde::Serialize;

use crate::{Run, RunStatus};

/// What a run executes: the REST contract keeps the two kinds apart.
#[derive(schemars::JsonSchema, Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum RunWork {
    Ticket { ticket_id: String },
    Turn { turn_ref: TurnRef },
}

/// The session a turn belongs to and the input that started it.
#[derive(schemars::JsonSchema, Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnRef {
    pub session_id: String,
    /// The run's own id: a turn is identified by the run that answers it.
    pub source_id: String,
}

/// Token usage the model provider reported for a run.
#[derive(schemars::JsonSchema, Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
}

/// The REST shape of [`Run`]: `work` tells turns from ticket attempts, the failure code is
/// `terminalReason`, and the stored prompt stays on the server.
#[derive(schemars::JsonSchema, Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunView {
    pub id: String,
    pub work: RunWork,
    pub attempt: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worker_id: Option<String>,
    pub status: RunStatus,
    pub dispatch_epoch: u32,
    /// Present while a worker holds the run.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lease_expires_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub terminal_reason: Option<String>,
    pub acked_seq: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merged_into_run_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delivery: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delivery_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<RunUsage>,
    pub created_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<i64>,
}

impl From<Run> for RunView {
    fn from(run: Run) -> RunView {
        let work = match run.ticket_id {
            Some(ticket_id) => RunWork::Ticket { ticket_id },
            None => RunWork::Turn {
                turn_ref: TurnRef {
                    session_id: run.session_id.unwrap_or_default(),
                    source_id: run.id.clone(),
                },
            },
        };
        let usage = match (run.input_tokens, run.output_tokens) {
            (Some(input_tokens), Some(output_tokens)) => Some(RunUsage {
                input_tokens,
                output_tokens,
            }),
            _ => None,
        };
        RunView {
            id: run.id,
            work,
            attempt: run.attempt,
            worker_id: run.worker_id,
            status: run.status,
            dispatch_epoch: run.dispatch_epoch,
            lease_expires_at: run.status.is_held().then_some(run.lease_expires_at),
            terminal_reason: run.error_code,
            acked_seq: run.acked_seq,
            merged_into_run_id: run.merged_into_run_id,
            delivery: run.delivery,
            delivery_error: run.delivery_error,
            usage,
            created_at: run.created_at,
            started_at: run.started_at,
            completed_at: run.completed_at,
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn run(ticket_id: Option<&str>) -> Run {
        Run {
            id: "run_1".to_owned(),
            space_id: "sp".to_owned(),
            session_id: ticket_id.is_none().then(|| "ses_1".to_owned()),
            ticket_id: ticket_id.map(str::to_owned),
            attempt: 1,
            prompt: "secret prompt".to_owned(),
            status: RunStatus::Failed,
            worker_id: None,
            dispatch_epoch: 2,
            lease_expires_at: 99,
            acked_seq: 3,
            error_code: Some("lease_lost".to_owned()),
            merged_into_run_id: None,
            delivery: None,
            delivery_error: None,
            input_tokens: Some(5),
            output_tokens: Some(1),
            created_at: 1,
            started_at: None,
            completed_at: Some(4),
            updated_at: 4,
        }
    }

    #[test]
    fn a_turn_names_its_session_and_a_ticket_attempt_its_ticket() {
        let turn = serde_json::to_value(RunView::from(run(None))).unwrap();
        assert_eq!(
            turn["work"],
            json!({"kind": "turn", "turnRef": {"sessionId": "ses_1", "sourceId": "run_1"}})
        );
        let attempt = serde_json::to_value(RunView::from(run(Some("tkt_1")))).unwrap();
        assert_eq!(
            attempt["work"],
            json!({"kind": "ticket", "ticketId": "tkt_1"})
        );
    }

    #[test]
    fn failure_usage_and_lease_follow_the_console_contract() {
        let shown = serde_json::to_value(RunView::from(run(None))).unwrap();
        assert_eq!(shown["terminalReason"], "lease_lost");
        assert_eq!(shown["usage"], json!({"inputTokens": 5, "outputTokens": 1}));
        assert!(shown.get("prompt").is_none() && shown.get("errorCode").is_none());
        assert!(
            shown.get("leaseExpiresAt").is_none(),
            "a finished run holds no lease"
        );
    }
}
