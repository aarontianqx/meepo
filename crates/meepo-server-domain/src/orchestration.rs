//! The agent's orchestration tools: schedule wake-ups of its own session and start independent
//! background tickets. Sessions only; tickets cannot spawn more background work.

use std::sync::Arc;

use async_trait::async_trait;
use meepo_core::{
    Clock, DomainError, ScheduleAction, ScheduleItem, ScheduleTiming, format_time, parse_instant,
};
use meepo_protocol::tool::{ServerToolSpec, ToolAvailability, ToolEffect};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::ports::{NewTicket, RunContext, Store};
use crate::scheduler::ScheduleService;
use crate::server_tools::ServerTool;
use crate::ticket_rules::derived_title;

/// What the orchestration tools work on.
pub struct Orchestration {
    store: Arc<dyn Store>,
    schedules: Arc<ScheduleService>,
    clock: Arc<dyn Clock>,
}

impl Orchestration {
    pub fn new(
        store: Arc<dyn Store>,
        schedules: Arc<ScheduleService>,
        clock: Arc<dyn Clock>,
    ) -> Orchestration {
        Orchestration {
            store,
            schedules,
            clock,
        }
    }
}

/// The four tools over one `Orchestration`.
pub fn orchestration_tools(orchestration: Arc<Orchestration>) -> Vec<Arc<dyn ServerTool>> {
    [
        Op::CronCreate,
        Op::CronList,
        Op::CronDelete,
        Op::TicketCreate,
    ]
    .into_iter()
    .map(|op| {
        Arc::new(OrchestrationTool {
            op,
            orchestration: orchestration.clone(),
        }) as Arc<dyn ServerTool>
    })
    .collect()
}

#[derive(Debug, Clone, Copy)]
enum Op {
    CronCreate,
    CronList,
    CronDelete,
    TicketCreate,
}

struct OrchestrationTool {
    op: Op,
    orchestration: Arc<Orchestration>,
}

/// When to fire: an ISO 8601 time with an offset (or epoch milliseconds) once, or a cron
/// expression repeatedly.
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum TimingArg {
    At {
        at: AtArg,
    },
    Cron {
        expression: String,
        timezone: Option<String>,
    },
}

#[derive(Deserialize)]
#[serde(untagged)]
enum AtArg {
    Iso(String),
    Millis(f64),
}

#[derive(Deserialize)]
struct CronCreateArgs {
    prompt: String,
    timing: TimingArg,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CronDeleteArgs {
    schedule_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TicketCreateArgs {
    objective: String,
    context_summary: Option<String>,
    required_tags: Option<Vec<String>>,
    timing: Option<TimingArg>,
}

fn args<T: DeserializeOwned>(value: Value) -> Result<T, DomainError> {
    serde_json::from_value(value).map_err(|e| DomainError::Validation(format!("arguments: {e}")))
}

#[async_trait]
impl ServerTool for OrchestrationTool {
    fn spec(&self) -> ServerToolSpec {
        let timing = json!({
            "oneOf": [
                {"type": "object", "required": ["kind", "at"], "properties": {
                    "kind": {"const": "at"},
                    "at": {"description": "When to fire once: an ISO 8601 time with a UTC offset, e.g. \"2026-11-17T09:00:00+08:00\" (preferred, use the timezone of the times you were shown), or Unix epoch milliseconds"}}},
                {"type": "object", "required": ["kind", "expression"], "properties": {
                    "kind": {"const": "cron"},
                    "expression": {"type": "string", "description": "5-field cron expression, e.g. \"30 9 * * 1-5\""},
                    "timezone": {"type": "string", "description": "IANA timezone, e.g. \"Asia/Shanghai\""}}},
            ]
        });
        let (name, description, parameters, effect) = match self.op {
            Op::CronCreate => (
                "schedule_create",
                "Schedule a future wakeup of THIS session with a prompt, preserving this \
                 conversation's context. Use timing kind \"at\" for a one-shot wakeup and kind \
                 \"cron\" for a recurring wakeup. For independent background work that does not \
                 need this context, use ticket_create.",
                json!({"type": "object", "required": ["prompt", "timing"], "properties": {
                    "prompt": {"type": "string", "description": "Prompt injected into this session when the schedule fires"},
                    "timing": timing}}),
                ToolEffect::Write,
            ),
            Op::CronList => (
                "schedule_list",
                "List all schedules (wakeups) registered for this session.",
                json!({"type": "object", "properties": {}}),
                ToolEffect::Read,
            ),
            Op::CronDelete => (
                "schedule_delete",
                "Cancel a schedule previously created for this session.",
                json!({"type": "object", "required": ["scheduleId"], "properties": {
                    "scheduleId": {"type": "string", "description": "ID of the schedule to cancel"}}}),
                ToolEffect::Write,
            ),
            Op::TicketCreate => (
                "ticket_create",
                "Create an independent background task with a self-contained objective \
                 (optionally scheduled via timing). It runs in a fresh context with no access to \
                 this conversation. Use for heavy multi-step work, PR-producing changes, or \
                 recurring audits. In contrast, schedule_create wakes up THIS session and preserves \
                 its context.",
                json!({"type": "object", "required": ["objective"], "properties": {
                    "objective": {"type": "string", "description": "Self-contained objective; the ticket has no access to this conversation"},
                    "contextSummary": {"type": "string", "description": "Extra context the ticket needs to accomplish the objective"},
                    "requiredTags": {"type": "array", "items": {"type": "string"}, "description": "Worker tags required to run the ticket"},
                    "timing": timing}}),
                ToolEffect::Write,
            ),
        };
        ServerToolSpec {
            binding: None,
            upload: false,
            name: name.to_owned(),
            description: description.to_owned(),
            parameters,
            effect,
            availability: ToolAvailability::SessionOnly,
        }
    }

    async fn call(&self, ctx: &RunContext, input: Value) -> Result<Value, DomainError> {
        let Some(session_id) = ctx.session_id.as_deref() else {
            return Err(DomainError::Validation(
                "orchestration tools belong to sessions".to_owned(),
            ));
        };
        let o = &self.orchestration;
        let author = ctx.author_id.as_deref().unwrap_or("agent");
        let timezone = o.store.get_space(&ctx.space_id).await?.timezone;
        let local = Local {
            timezone: &timezone,
        };
        match self.op {
            Op::CronCreate => {
                let a: CronCreateArgs = args(input)?;
                let timing = o.timing(a.timing, &timezone)?;
                let schedule = o
                    .schedules
                    .create_as(
                        &ctx.space_id,
                        timing,
                        ScheduleAction::ResumeSession {
                            session_id: session_id.to_owned(),
                            prompt: a.prompt,
                        },
                        author,
                        crate::Initiator::Run(ctx.run_id.clone()),
                    )
                    .await?;
                Ok(local.view(&crate::scheduler::item(schedule)))
            }
            Op::CronList => {
                let items = o.schedules.session_schedules(session_id).await?;
                Ok(Value::Array(items.iter().map(|i| local.view(i)).collect()))
            }
            Op::CronDelete => {
                let a: CronDeleteArgs = args(input)?;
                o.schedules
                    .cancel_in_session(session_id, &a.schedule_id)
                    .await?;
                Ok(json!({"deleted": true}))
            }
            Op::TicketCreate => {
                let a: TicketCreateArgs = args(input)?;
                if a.objective.trim().is_empty() {
                    return Err(DomainError::Validation(
                        "a ticket objective must not be empty".to_owned(),
                    ));
                }
                let Some(timing) = a.timing else {
                    let ticket = o
                        .store
                        .create_ticket_as(
                            NewTicket {
                                space_id: ctx.space_id.clone(),
                                title: derived_title(a.objective.trim()),
                                objective: a.objective,
                                context_summary: a.context_summary,
                                required_tags: a.required_tags,
                                origin_session_id: Some(session_id.to_owned()),
                                idempotent: false,
                            },
                            None,
                            o.clock.now_ms(),
                            crate::Initiator::Run(ctx.run_id.clone()),
                        )
                        .await?;
                    return Ok(json!({
                        "kind": "ticket",
                        "ticket": {
                            "id": ticket.id,
                            "objective": ticket.objective,
                            "status": ticket.status,
                        }
                    }));
                };
                let schedule = o
                    .schedules
                    .create_as(
                        &ctx.space_id,
                        o.timing(timing, &timezone)?,
                        ScheduleAction::CreateTicket {
                            objective: a.objective,
                            context_summary: a.context_summary,
                            required_tags: a.required_tags,
                            origin_session_id: Some(session_id.to_owned()),
                        },
                        author,
                        crate::Initiator::Run(ctx.run_id.clone()),
                    )
                    .await?;
                Ok(json!({
                    "kind": "schedule",
                    "schedule": local.view(&crate::scheduler::item(schedule)),
                }))
            }
        }
    }
}

impl Orchestration {
    /// The timing an agent asked for, with a one-shot resolved to a future instant: a model
    /// cannot see the clock, and a silently accepted past time would fire at once and look like
    /// success.
    fn timing(&self, arg: TimingArg, timezone: &str) -> Result<ScheduleTiming, DomainError> {
        match arg {
            TimingArg::Cron {
                expression,
                timezone,
            } => Ok(ScheduleTiming::Cron {
                expression,
                timezone,
            }),
            TimingArg::At { at } => {
                let at = match at {
                    AtArg::Iso(text) => parse_instant(&text)?,
                    AtArg::Millis(ms) if ms.is_finite() => ms as i64,
                    AtArg::Millis(_) => {
                        return Err(DomainError::Validation(
                            "at must be a finite timestamp".to_owned(),
                        ));
                    }
                };
                let now = self.clock.now_ms();
                if at <= now {
                    return Err(DomainError::Validation(format!(
                        "the time is not in the future: the server time is {} (epoch ms {now})",
                        format_time(now, timezone)
                    )));
                }
                Ok(ScheduleTiming::At { at })
            }
        }
    }
}

/// Renders schedules the way the model reads them: epoch fields plus the same instants in the
/// session's timezone.
struct Local<'a> {
    timezone: &'a str,
}

impl Local<'_> {
    fn view(&self, item: &ScheduleItem) -> Value {
        let schedule = &item.schedule;
        let local = |ms: Option<i64>| ms.map(|ms| format_time(ms, self.timezone));
        let mut view = json!({
            "id": schedule.id,
            "timing": schedule.timing,
            "nextFireAt": item.next_fire_at,
            "nextFireAtLocal": local(item.next_fire_at),
            "createdAt": schedule.created_at,
            "createdAtLocal": local(Some(schedule.created_at)),
            "lastFiredAt": schedule.last_fired_at,
            "lastFiredAtLocal": local(schedule.last_fired_at),
        });
        if let Some(fields) = view.as_object_mut() {
            match &schedule.action {
                ScheduleAction::ResumeSession { prompt, .. } => {
                    fields.insert("action".to_owned(), json!("resume_session"));
                    fields.insert("prompt".to_owned(), json!(prompt));
                }
                ScheduleAction::CreateTicket { objective, .. } => {
                    fields.insert("action".to_owned(), json!("create_ticket"));
                    fields.insert("objective".to_owned(), json!(objective));
                }
            }
        }
        view
    }
}
