//! The agent's orchestration tools: schedule wake-ups of its own session and start independent
//! background tickets. Sessions only; tickets cannot spawn more background work.

use std::sync::Arc;

use async_trait::async_trait;
use meepo_core::{
    BusyPolicy, Clock, DomainError, Notification, ScheduleAction, ScheduleChange, ScheduleItem,
    SchedulePolicy, ScheduleTiming, format_time, parse_instant,
};
use meepo_protocol::tool::{ServerToolSpec, ToolAvailability, ToolEffect};
use serde::Deserialize;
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

#[derive(Debug, Clone, Copy)]
enum Op {
    Send,
    Windows,
    Followup,
    Background,
    List,
    Update,
    Pause,
    Resume,
    Delete,
}
const OPS: [Op; 9] = [
    Op::Send,
    Op::Windows,
    Op::Followup,
    Op::Background,
    Op::List,
    Op::Update,
    Op::Pause,
    Op::Resume,
    Op::Delete,
];

pub fn orchestration_tools(orchestration: Arc<Orchestration>) -> Vec<Arc<dyn ServerTool>> {
    OPS.into_iter()
        .map(|op| {
            Arc::new(OrchestrationTool {
                op,
                orchestration: orchestration.clone(),
            }) as Arc<dyn ServerTool>
        })
        .collect()
}

struct OrchestrationTool {
    op: Op,
    orchestration: Arc<Orchestration>,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum TimingArg {
    Now,
    After {
        seconds: u32,
    },
    At {
        at: String,
    },
    Interval {
        seconds: u32,
    },
    Cron {
        expression: String,
        timezone: Option<String>,
    },
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Args {
    timing: Option<TimingArg>,
    instruction: Option<String>,
    objective: Option<String>,
    context_summary: Option<String>,
    required_tags: Option<Vec<String>>,
    target: Option<String>,
    message: Option<String>,
    delivery: Option<crate::windows::Delivery>,
    scope: Option<String>,
    query: Option<String>,
    schedule_id: Option<String>,
    notification: Option<Notification>,
    busy_policy: Option<BusyPolicy>,
    end_at: Option<String>,
    max_fires: Option<u32>,
}

impl Args {
    fn policy(&self, mut p: SchedulePolicy) -> Result<SchedulePolicy, DomainError> {
        if let Some(v) = self.busy_policy {
            p.busy_policy = Some(v)
        }
        if let Some(v) = self.notification {
            p.notification = v
        }
        if let Some(v) = &self.end_at {
            p.end_at = if v.is_empty() {
                None
            } else {
                Some(parse_instant(v)?)
            }
        }
        if let Some(v) = self.max_fires {
            p.max_fires = (v > 0).then_some(v);
        }
        Ok(p)
    }
}

fn schedule_fields(immediate: bool) -> Value {
    let seconds = |kind: &str, minimum: u32| {
        json!({
            "type": "object", "required": ["kind", "seconds"],
            "properties": {"kind":{"const":kind},"seconds":{"type":"integer","minimum":minimum}},
            "additionalProperties":false
        })
    };
    let mut forms = vec![
        seconds("after", 1),
        json!({
            "type":"object","required":["kind","at"],
            "properties":{
                "kind":{"const":"at"},
                "at":{"type":"string","description":"ISO 8601 including UTC offset"}
            },
            "additionalProperties":false
        }),
        seconds("interval", 60),
        json!({
            "type":"object","required":["kind","expression"],
            "properties":{
                "kind":{"const":"cron"},
                "expression":{"type":"string","description":"Five calendar fields: minute hour day month weekday"},
                "timezone":{"type":"string","description":"IANA timezone, defaults to Space timezone"}
            },
            "additionalProperties":false
        }),
    ];
    if immediate {
        forms.push(json!({
            "type":"object","required":["kind"],
            "properties":{"kind":{"const":"now"}},"additionalProperties":false
        }));
    }
    json!({
        "timing":{
            "oneOf":forms,
            "description":"after for a one-time delay, at for a specific instant, interval for elapsed time, cron for recurring wall clock times. For exactly one check prefer after or at."
        },
        "notification":{
            "enum":["always","when_needed"],
            "description":"Defaults to always. Use when_needed to report changes or exceptions only. Describe the conditions in the task."
        },
        "busyPolicy":{
            "enum":["wait","if_idle","coalesce"],
            "description":"Queue each (default once), skip if busy, or keep one pending (default recurring)."
        },
        "endAt":{
            "type":"string",
            "description":"Optional recurring cutoff ISO 8601 with offset. Empty string clears on update."
        },
        "maxFires":{
            "type":"integer","minimum":0,
            "description":"Set this for every bounded recurrence, even when reporting only changes. Count checks including skips, independently of messages. Omit only for indefinite recurrence or one-shot timing. Zero clears on update."
        }
    })
}

impl Op {
    fn spec(self) -> ServerToolSpec {
        let text = json!({"type":"string","minLength":1});
        let mut props = match self {
            Self::Background => schedule_fields(true),
            Self::Followup | Self::Update => schedule_fields(false),
            _ => json!({}),
        };
        if !matches!(
            self,
            Self::Background | Self::Followup | Self::List | Self::Send | Self::Windows
        ) {
            props["scheduleId"] = text.clone();
        }
        if matches!(self, Self::List) {
            props["scope"] = json!({"enum":["current","mine","team"]});
        }
        let (name, description, required) = match self {
            Self::Send => {
                props = json!({"target":text,"message":text,"delivery":{"enum":["steer","wait","if_idle"]}});
                (
                    "session_send",
                    "Ask another agent in this Space to act or report back. Use window_list to find a stable win_ address or an exact ses_ for replies. Its normal answer stays in its own conversation and may be public. Share only necessary information. Delivery is not completion. Default steer queues if incompatible. Avoid acknowledgements and thank-you loops.",
                    vec!["target", "message"],
                )
            }
            Self::Windows => {
                props = json!({"query":{"type":"string"}});
                (
                    "window_list",
                    "Find stable destinations for session_send or im_send by name or ID. Linked windows first. Does not read their history.",
                    vec![],
                )
            }
            Self::Followup => {
                props["scope"] = json!({"enum":["session","window"],"description":"session (default) ends on close. window survives resets, use a self-contained instruction."});
                props["instruction"] = text;
                (
                    "schedule_followup",
                    include_str!("../prompts/schedule_followup.md").trim(),
                    vec!["instruction", "timing"],
                )
            }
            Self::Background => {
                props["objective"] = text;
                props["contextSummary"] = json!({"type":"string","description":"Any context needed to work independently."});
                props["requiredTags"] = json!({"type":"array","items":{"type":"string"}});
                (
                    "create_background_task",
                    include_str!("../prompts/create_background_task.md").trim(),
                    vec!["objective", "timing"],
                )
            }
            Self::List => (
                "schedule_list",
                "List active and paused rules for this conversation (current), your delegated work across windows (mine), or team work (team, managers only). List on request or to resolve a missing ID. If given a schedule ID, use the requested operation directly.",
                vec![],
            ),
            Self::Pause => (
                "schedule_pause",
                "Pause future triggers of a rule owned by this conversation.",
                vec!["scheduleId"],
            ),
            Self::Resume => (
                "schedule_resume",
                "Resume future triggers without replaying paused occurrences.",
                vec!["scheduleId"],
            ),
            Self::Delete => (
                "schedule_delete",
                "Cancel future triggers only. Existing work continues.",
                vec!["scheduleId"],
            ),
            Self::Update => {
                props["instruction"] = json!({"type":"string","description":"Replace the follow-up instruction or background objective."});
                (
                    "schedule_update",
                    "Change supplied fields of this conversation's schedule. Preserve its execution context and target.",
                    vec!["scheduleId"],
                )
            }
        };
        ServerToolSpec {
            binding: None,
            upload: false,
            name: name.into(),
            description: description.into(),
            parameters: json!({"type":"object","properties":props,"additionalProperties":false,"required":required}),
            effect: if matches!(self, Self::List | Self::Windows) {
                ToolEffect::Read
            } else {
                ToolEffect::Write
            },
            availability: ToolAvailability::SessionOnly,
        }
    }
}

#[async_trait]
impl ServerTool for OrchestrationTool {
    fn spec(&self) -> ServerToolSpec {
        self.op.spec()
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
        let spec = self.op.spec();
        if input.as_object().is_none_or(|m| {
            m.keys()
                .any(|k| spec.parameters["properties"].get(k).is_none())
        }) {
            return Err(DomainError::Validation("Unexpected tool arguments".into()));
        }
        let mut a: Args = serde_json::from_value(input)
            .map_err(|e| DomainError::Validation(format!("arguments: {e}")))?;
        let missing = |key: &str| DomainError::Validation(format!("Missing {key}"));
        let action = match self.op {
            Op::Windows => return o.store.destinations(ctx, a.query.unwrap_or_default()).await,
            Op::Send => {
                let letter = crate::windows::Letter {
                    target: a.target.ok_or_else(|| missing("target"))?,
                    message: a.message.ok_or_else(|| missing("message"))?,
                    delivery: a.delivery.unwrap_or_default(),
                };
                return o.store.send_letter(ctx, letter, o.clock.now_ms()).await;
            }
            Op::List if !matches!(a.scope.as_deref(), None | Some("current" | "mine" | "team")) => {
                return Err(DomainError::Validation("Invalid schedule scope".into()));
            }
            Op::List => {
                return Ok(Value::Array(
                    o.store
                        .managed_schedules(&ctx.run_id, a.scope.as_deref().unwrap_or("current"))
                        .await?
                        .into_iter()
                        .map(crate::scheduler::item)
                        .map(|i| local.view(&i))
                        .collect(),
                ));
            }
            Op::Followup if a.scope.as_deref() == Some("window") => ScheduleAction::ResumeWindow {
                window_id: o.store.session_item(session_id).await?.window_id,
                prompt: a.instruction.take().ok_or_else(|| missing("instruction"))?,
            },
            Op::Followup if a.scope.as_deref().is_some_and(|v| v != "session") => {
                return Err(DomainError::Validation("Invalid follow-up scope".into()));
            }
            Op::Followup => ScheduleAction::ResumeSession {
                session_id: session_id.into(),
                prompt: a.instruction.take().ok_or_else(|| missing("instruction"))?,
            },
            Op::Background => {
                let objective = a
                    .objective
                    .take()
                    .filter(|s| !s.trim().is_empty())
                    .ok_or_else(|| missing("objective"))?;
                if matches!(a.timing, Some(TimingArg::Now)) {
                    if a.notification == Some(Notification::WhenNeeded)
                        || a.busy_policy.is_some()
                        || a.end_at.is_some()
                        || a.max_fires.is_some()
                    {
                        return Err(DomainError::Validation(
                            "Scheduling options require future timing".into(),
                        ));
                    }
                    let ticket = o
                        .store
                        .create_ticket_as(
                            NewTicket {
                                space_id: ctx.space_id.clone(),
                                title: derived_title(&objective),
                                objective,
                                context_summary: a.context_summary,
                                required_tags: a.required_tags,
                                origin_session_id: Some(session_id.into()),
                                idempotent: false,
                            },
                            None,
                            o.clock.now_ms(),
                            crate::Initiator::Run(ctx.run_id.clone()),
                        )
                        .await?;
                    return Ok(
                        json!({"kind":"background_task","ticketId":ticket.id,"status":ticket.status}),
                    );
                }
                ScheduleAction::CreateTicket {
                    objective,
                    context_summary: a.context_summary.take(),
                    required_tags: a.required_tags.take(),
                    origin_session_id: Some(session_id.into()),
                }
            }
            op => {
                let id = a
                    .schedule_id
                    .as_deref()
                    .ok_or_else(|| missing("scheduleId"))?;
                let mut s = o
                    .store
                    .managed_schedules(&ctx.run_id, "manageable")
                    .await?
                    .into_iter()
                    .find(|s| s.id == id)
                    .ok_or_else(|| DomainError::NotFound("Schedule unavailable".into()))?;
                let change = match op {
                    Op::Delete => {
                        s.status = meepo_core::ScheduleStatus::Deleted;
                        o.store.revise_schedule(s, None).await?;
                        return Ok(json!({"deleted":true}));
                    }
                    Op::Resume => ScheduleChange::Resume,
                    Op::Pause => ScheduleChange::Pause,
                    _ => ScheduleChange::Update {
                        policy: (a.busy_policy.is_some()
                            || a.notification.is_some()
                            || a.end_at.is_some()
                            || a.max_fires.is_some())
                        .then(|| a.policy(s.policy))
                        .transpose()?,
                        timing: a
                            .timing
                            .take()
                            .map(|t| o.timing(t, &timezone))
                            .transpose()?,
                        instruction: a.instruction,
                    },
                };
                let updated = o
                    .schedules
                    .change(s, change, crate::Initiator::Run(ctx.run_id.clone()))
                    .await?;
                return Ok(local.view(&crate::scheduler::item(updated)));
            }
        };
        if a.max_fires == Some(0) || a.end_at.as_deref() == Some("") {
            return Err(DomainError::Validation(
                "Use positive limits or omit them".into(),
            ));
        }
        let policy = a.policy(Default::default())?;
        let timing = o.timing(a.timing.ok_or_else(|| missing("timing"))?, &timezone)?;
        let s = o
            .schedules
            .create_as(
                &ctx.space_id,
                timing,
                action,
                policy,
                author,
                crate::Initiator::Run(ctx.run_id.clone()),
            )
            .await?;
        Ok(local.view(&crate::scheduler::item(s)))
    }
}

impl Orchestration {
    fn timing(&self, arg: TimingArg, timezone: &str) -> Result<ScheduleTiming, DomainError> {
        let now = self.clock.now_ms();
        match arg {
            TimingArg::Now => Err(DomainError::Validation(
                "A schedule requires a future timing".into(),
            )),
            TimingArg::Cron {
                expression,
                timezone,
            } => Ok(ScheduleTiming::Cron {
                expression,
                timezone,
            }),
            TimingArg::Interval { seconds } => Ok(ScheduleTiming::Interval { seconds }),
            TimingArg::After { seconds } if seconds > 0 => Ok(ScheduleTiming::At {
                at: now.saturating_add(i64::from(seconds) * 1000),
            }),
            TimingArg::After { .. } => {
                Err(DomainError::Validation("Delay must be positive".into()))
            }
            TimingArg::At { at } => {
                let at = parse_instant(&at)?;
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
            "team":schedule.team,
            "scheduleId": schedule.id,
            "status": schedule.status,
            "busyPolicy": schedule.policy.busy(&schedule.timing),
            "notification": schedule.policy.notification,
            // Report the effective limit so the model can verify a one-shot without editing it.
            "maxFires": if matches!(schedule.timing, ScheduleTiming::At { .. }) {
                Some(schedule.fire_count.saturating_add(1))
            } else {
                schedule.policy.max_fires
            },
            "endAt": local(schedule.policy.end_at),
            "fireCount": schedule.fire_count,
            "lastOutcome": schedule.last_outcome,
            "lastScheduledAtLocal": local(schedule.last_scheduled_at),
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
                ScheduleAction::ResumeWindow { prompt, window_id } => {
                    fields.insert("action".into(), json!("followup"));
                    fields.insert("scope".into(), json!("window"));
                    fields.insert("windowId".into(), json!(window_id));
                    fields.insert("instruction".into(), json!(prompt));
                }
                ScheduleAction::ResumeSession { prompt, .. } => {
                    fields.insert("scope".into(), json!("session"));
                    fields.insert("action".to_owned(), json!("followup"));
                    fields.insert("instruction".to_owned(), json!(prompt));
                }
                ScheduleAction::CreateTicket { objective, .. } => {
                    fields.insert("action".to_owned(), json!("background_task"));
                    fields.insert("objective".to_owned(), json!(objective));
                }
            }
        }
        view
    }
}
