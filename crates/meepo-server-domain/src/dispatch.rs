//! Building the `run.dispatch` payload from a claimed run.

use meepo_core::DomainError;
use meepo_protocol::dispatch::{
    DeliveryMode, DispatchSource, DispatchTarget, RunDispatchParams, SessionKind,
};
use meepo_protocol::tool::ServerToolSpec;

use crate::ports::{ClaimedRun, TurnBrief};

/// The dispatch request for a claimed run, to be sent to the worker that now holds it.
pub fn build_dispatch(
    claimed: ClaimedRun,
    server_tools: Vec<ServerToolSpec>,
    now: i64,
) -> Result<RunDispatchParams, DomainError> {
    let ClaimedRun {
        private_share,
        retrieval: _,
        timeout_seconds,
        run,
        model,
        ticket,
        turn,
    } = claimed;
    let turn = turn.unwrap_or(TurnBrief {
        session_kind: meepo_core::SessionKind::Main,
        source: DispatchSource::System,
        attachments: vec![],
        merged_source_ids: vec![],
        workspace_epoch: 0,
    });
    let target = match (ticket, run.session_id) {
        (Some(ticket), _) => DispatchTarget::Ticket {
            ticket_id: ticket.ticket_id,
            attempt: run.attempt,
            objective: ticket.objective,
            context_summary: ticket.context_summary,
        },
        (None, Some(session_id)) => DispatchTarget::Turn {
            session_id,
            session_kind: match turn.session_kind {
                meepo_core::SessionKind::Main => SessionKind::Main,
                meepo_core::SessionKind::Thread => SessionKind::Thread,
            },
            prompt: run.prompt,
            workspace_epoch: turn.workspace_epoch,
            more_queued: false,
            merged_source_ids: turn.merged_source_ids.clone(),
            attachments: turn.attachments.clone(),
        },
        (None, None) => {
            return Err(DomainError::Internal(format!(
                "run {} belongs to neither a session nor a ticket",
                run.id
            )));
        }
    };
    Ok(RunDispatchParams {
        private_share,
        run_id: run.id,
        dispatch_epoch: run.dispatch_epoch,
        space_id: run.space_id,
        target,
        source: turn.source,
        delivery: DeliveryMode::Wait,
        current_time: now,
        system_prompt_contribution: None,
        model,
        server_tools,
        timeout_seconds,
    })
}
