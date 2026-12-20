//! Executing one dispatched run: validation, the agent turn and the terminal event.

mod publication;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};

use meepo_agent::{Agent, ModelClient, Outcome, Tool, Usage as ModelUsage};
use meepo_protocol::dispatch::{Attachment, DispatchTarget, RejectReason, RunDispatchParams};
use meepo_protocol::events::{CanonicalEvent, Usage};
use meepo_protocol::tool::ServerToolSpec;
use meepo_tools::{Budgeted, InstructionLedger, InstructionLimits, Workspace, local_tools};
use tokio::sync::mpsc::UnboundedSender;
use tokio_util::sync::CancellationToken;

use crate::link::Link;
use crate::live::{Lease, LiveConfig};
use crate::media::MediaClient;
use crate::models::ModelProvider;
use crate::prompt::{self, Delivery};
use crate::restore::{Restore, restore};
use crate::run_channel::RunChannel;
use crate::server_tool::ServerToolProxy;
use crate::settings::{Tuning, tuning};
use crate::sink::ChannelSink;
use crate::turn_input::{frame, ticket_prompt};

/// What a run needs from the worker.
pub struct RunEnv {
    pub subagent_tools: Vec<String>,
    pub child_pool: Option<meepo_agent::Pool>,
    pub model_pool: meepo_agent::Pool,
    pub worker_id: String,
    pub link: Arc<Link>,
    pub models: Arc<dyn ModelProvider>,
    pub live: Arc<LiveConfig>,
    pub media: Arc<MediaClient>,
    pub data_dir: PathBuf,
    pub instruction_limits: InstructionLimits,
}

/// What a run does: one turn of a session, or one attempt at a ticket.
enum Task {
    Session {
        session_id: String,
        prompt: String,
        attachments: Vec<Attachment>,
        reset_context: bool,
    },
    Ticket {
        ticket_id: String,
        attempt: u32,
        objective: String,
        context_summary: Option<String>,
    },
}

/// A run the worker has accepted.
pub struct RunHandle {
    pub run_id: String,
    /// The session of a session turn; a ticket attempt has none.
    pub session_id: Option<String>,
    pub ticket_id: Option<String>,
    pub epoch: u32,
    pub cancel: CancellationToken,
    pub channel: Arc<RunChannel>,
    /// The server fenced or aborted the run; it says nothing more about it.
    silenced: AtomicBool,
    steer: Mutex<Steer>,
}

/// Where steering messages of a run go: held until its agent exists, then forwarded to it.
enum Steer {
    Waiting(Vec<String>),
    Live(UnboundedSender<String>),
}

impl RunHandle {
    /// Queues a steering message for the run's turn. Once the turn ended nobody reads it.
    pub fn steer(&self, text: String) {
        let mut steer = self.steer.lock().unwrap_or_else(PoisonError::into_inner);
        match &mut *steer {
            Steer::Waiting(held) => held.push(text),
            Steer::Live(agent) => {
                let _ = agent.send(text);
            }
        }
    }

    /// Hands the steering messages held so far, and all later ones, to the agent.
    fn attach_steer(&self, agent: UnboundedSender<String>) {
        let mut steer = self.steer.lock().unwrap_or_else(PoisonError::into_inner);
        if let Steer::Waiting(held) = &mut *steer {
            for text in held.drain(..) {
                let _ = agent.send(text);
            }
        }
        *steer = Steer::Live(agent);
    }

    /// Stops the run without reporting an outcome: the server already decided it.
    pub fn abort(&self) {
        self.silenced.store(true, Ordering::SeqCst);
        self.channel.fenced.cancel();
        self.cancel.cancel();
    }
}

/// A dispatch that passed validation.
pub struct AcceptedRun {
    private_share: Option<meepo_protocol::dispatch::PrivateShare>,
    timeout_seconds: Option<u32>,
    pub handle: Arc<RunHandle>,
    task: Task,
    current_time: i64,
    model: Arc<dyn ModelClient>,
    context_window: u32,
    image_input: bool,
    tuning: Tuning,
    /// The MCP tools and default thinking level this run was started with.
    snapshot: Arc<Lease>,
    extensions: Vec<meepo_extensions::Export>,
    contribution: Option<String>,
    server_tools: Vec<ServerToolSpec>,
}

/// Validates a dispatch; the error is the answer to send instead of `accepted`.
pub fn accept(
    env: &RunEnv,
    dispatch: RunDispatchParams,
) -> Result<AcceptedRun, (RejectReason, String)> {
    let contribution = dispatch.system_prompt_contribution.clone();
    let (session_id, ticket_id, task) = match dispatch.target {
        DispatchTarget::Turn {
            session_id,
            prompt,
            attachments,
            reset_context,
            ..
        } => {
            check_id(&session_id, "session")?;
            let task = Task::Session {
                session_id: session_id.clone(),
                prompt,
                attachments,
                reset_context,
            };
            (Some(session_id), None, task)
        }
        DispatchTarget::Ticket {
            ticket_id,
            attempt,
            objective,
            context_summary,
        } => {
            check_id(&ticket_id, "ticket")?;
            let task = Task::Ticket {
                ticket_id: ticket_id.clone(),
                attempt,
                objective,
                context_summary,
            };
            (None, Some(ticket_id), task)
        }
    };
    if matches!(
        &task,
        Task::Session {
            reset_context: true,
            ..
        }
    ) && let Some(id) = session_id.as_deref()
    {
        env.live.release(id);
    }
    let snapshot = env.live.lease(session_id.as_deref());
    let extensions: Vec<_> = snapshot
        .generation
        .iter()
        .filter(|e| {
            !e.revoke.is_cancelled()
                && (e.spaces.is_empty() || e.spaces.contains(&dispatch.space_id))
                && (ticket_id.is_none() || e.tickets)
        })
        .cloned()
        .collect();
    let mut names = std::collections::HashSet::new();
    for name in extensions
        .iter()
        .map(|e| e.spec.name.clone())
        .chain(dispatch.server_tools.iter().map(|t| t.name.clone()))
    {
        if meepo_protocol::tool::LOCAL.contains(&name.as_str())
            || meepo_protocol::tool::COOPERATION.contains(&name.as_str())
            || !names.insert(name.clone())
        {
            return Err((RejectReason::Invalid, format!("duplicate tool {name}")));
        }
    }
    let tuning = tuning(&dispatch.model, snapshot.settings.thinking_level);
    let model = env
        .models
        .client(&dispatch.model)
        .map_err(|reason| (RejectReason::Unsupported, reason))?;
    let model: Arc<dyn ModelClient> = Arc::new(crate::team::Limited {
        inner: model,
        pool: env.model_pool.clone(),
        owner: dispatch.run_id.clone(),
        endpoint: dispatch.model.base_url.clone(),
    });
    let channel = Arc::new(RunChannel::new(
        dispatch.run_id.clone(),
        dispatch.dispatch_epoch,
        env.link.clone(),
    ));
    let handle = Arc::new(RunHandle {
        run_id: dispatch.run_id,
        session_id,
        ticket_id,
        epoch: dispatch.dispatch_epoch,
        cancel: CancellationToken::new(),
        channel,
        silenced: AtomicBool::new(false),
        steer: Mutex::new(Steer::Waiting(Vec::new())),
    });
    Ok(AcceptedRun {
        private_share: dispatch.private_share,
        timeout_seconds: dispatch.timeout_seconds,
        handle,
        task,
        current_time: dispatch.current_time,
        model,
        context_window: dispatch.model.context_window,
        image_input: dispatch.model.image_input,
        tuning,
        snapshot,
        extensions,
        contribution,
        server_tools: dispatch.server_tools,
    })
}

/// Ids become path components, so they are restricted to a safe alphabet.
pub(crate) fn check_id(id: &str, what: &str) -> Result<(), (RejectReason, String)> {
    let safe = !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if safe {
        Ok(())
    } else {
        Err((RejectReason::Invalid, format!("invalid {what} id")))
    }
}

/// Runs the turn and reports its outcome. Returns when the run's last event is durable or the
/// server fenced the run.
pub async fn execute(env: &RunEnv, run: AcceptedRun) {
    let handle = &run.handle;
    let started = CanonicalEvent::RunStarted {
        worker_id: env.worker_id.clone(),
        session_id: handle.session_id.clone(),
        ticket_id: handle.ticket_id.clone(),
    };
    if handle.cancel.is_cancelled() {
        return;
    }
    if let Some(seconds) = run.timeout_seconds {
        handle
            .channel
            .tighten(tokio::time::Instant::now(), u64::from(seconds) * 1000);
    }
    let work = async {
        handle.channel.append(vec![started]).await.ok()?;
        Some(turn(env, &run).await)
    };
    tokio::pin!(work);
    let terminal = tokio::select! {
        biased;
        ()=handle.channel.expired()=>{
            handle.cancel.cancel();
            if env.link.peer().is_none(){handle.channel.fenced.cancel();}
            // Let tools reap their processes and release file guards before releasing the slot.
            let _=work.await;
            failed("Run deadline exceeded".into(),"timeout")
        }
        result=&mut work=>match result {Some(event)=>event,None=>return}
    };
    if handle.silenced.load(Ordering::SeqCst) || handle.channel.has_failed() {
        return;
    }
    if let Err(failure) = handle.channel.append(vec![terminal]).await {
        tracing::warn!(run = %handle.run_id, ?failure, "the final event was not accepted");
    }
}

/// The agent turn; its result is the run's terminal event.
async fn turn(env: &RunEnv, run: &AcceptedRun) -> CanonicalEvent {
    let handle = &run.handle;
    if let Some(share) = &run.private_share {
        return publication::answer(env, run, share).await;
    }
    let place = place(&env.data_dir, &run.task);
    if place.fresh {
        if let Err(e) = std::fs::remove_file(&place.journal)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            return failed(e.to_string(), "journal");
        }
        if matches!(run.task, Task::Session { .. })
            && let Err(e) = std::fs::remove_dir_all(place.journal.with_extension("agents"))
            && e.kind() != std::io::ErrorKind::NotFound
        {
            return failed(e.to_string(), "agent_context");
        }
    }
    if let Some(parent) = place.journal.parent()
        && let Err(error) = std::fs::create_dir_all(parent)
    {
        return failed(error.to_string(), "journal");
    }
    if let Err(error) = std::fs::create_dir_all(&place.task_dir) {
        return failed(error.to_string(), "workspace");
    }
    let (path, task_dir) = (place.journal, place.task_dir);
    let ledger = InstructionLedger::new(env.instruction_limits);
    let started = std::time::Instant::now();
    let mut prepared = tokio::select! {
        () = handle.cancel.cancelled() => return failed("cancelled".to_owned(), "cancelled"),
        reply = prompt::prepare(&env.link, &handle.run_id, handle.epoch) => match reply {
            Ok(prepared) => prepared,
            Err(error) => return failed(error, "prompt"),
        },
    };
    let (current_version, remind) = run
        .snapshot
        .directory
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .prepare(&mut prepared.memory_map);
    let mut additional_usage = ModelUsage::default();
    if matches!(run.task, Task::Session { .. }) {
        let cold = Restore {
            channel: &handle.channel,
            started,
            link: &env.link,
            run_id: &handle.run_id,
            epoch: handle.epoch,
            timezone: &prepared.timezone,
            context_window: run.context_window,
            model: run.model.as_ref(),
            effort: run.tuning.effort,
            ledger: &ledger,
            cancel: &handle.cancel,
        };
        match tokio::select! {
            ()=handle.cancel.cancelled()=>return failed("cancelled".into(),"cancelled"),
            result=restore(&cold,&path)=>result
        } {
            Ok(restored) => {
                additional_usage = restored.spent;
                if restored.messages > 0 {
                    tracing::info!(run = %handle.run_id, messages = restored.messages, "rebuilt the session's context from the transcript");
                }
            }
            Err(_) if handle.cancel.is_cancelled() => {
                return failed("cancelled".to_owned(), "cancelled");
            }
            Err(error) => return failed(error, "transcript"),
        }
    }
    let files = meepo_tools::SharedFiles::default();
    let mut tools = tools(env, run, &task_dir, &ledger, &prepared.timezone, &files);
    let team = if let (Some(pool), Task::Session { .. }) = (&env.child_pool, &run.task) {
        let root = path.with_extension("agents");
        let ctx = crate::team::Context {
            parent: handle.clone(),
            root,
            dir: task_dir.canonicalize().unwrap_or_else(|_| task_dir.clone()),
            files,
            model: run.model.clone(),
            pool: pool.clone(),
            window: run.context_window,
            tuning: run.tuning,
            image_input: run.image_input,
            timezone: prepared.timezone.clone(),
            limits: env.instruction_limits,
            base: prepared.base.clone(),
            inherited: tools
                .iter()
                .filter(|(name, _)| {
                    matches!(name.as_str(), "web_search" | "fetch_url")
                        || (env.subagent_tools.contains(name)
                            && (run.extensions.iter().any(|e| e.spec.name == **name)
                                || run
                                    .server_tools
                                    .iter()
                                    .any(|e| e.binding.is_some() && e.name == **name)))
                })
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        };
        match crate::team::Team::open(ctx) {
            Ok(team) => {
                team.register(&mut tools);
                Some(team)
            }
            Err(error) => return failed(error, "agent_context"),
        }
    } else {
        None
    };
    let discovery = if run.snapshot.settings.tool_discovery {
        let local = run.extensions.iter().map(|e| e.spec.name.clone());
        let remote = run
            .server_tools
            .iter()
            .filter(|s| s.binding.is_some())
            .map(|s| s.name.clone());
        meepo_agent::Discovery::defer(&mut tools, local.chain(remote))
    } else {
        None
    };
    let mut catalog: Vec<_> = tools.values().map(|tool| tool.spec()).collect();
    catalog.sort_by(|a, b| a.name.cmp(&b.name));
    let delivery = match run.task {
        Task::Session { .. } => Delivery::Chat,
        Task::Ticket { .. } => Delivery::TicketResult,
    };
    let system = prompt::render(
        &prepared,
        &task_dir,
        delivery,
        run.snapshot.skills.as_deref(),
        &catalog,
        run.contribution.as_deref(),
    );
    tokio::select! {
        ()=handle.cancel.cancelled()=>return failed("cancelled".into(),"cancelled"),
        ()=prompt::record(
        &env.link,
        &handle.run_id,
        handle.epoch,
        &prepared,
        current_version.clone(),
        &system,
        &catalog,
    )=>{}
    }
    let resumed = Agent::resume(
        run.model.clone(),
        tools,
        &path,
        u64::from(run.context_window),
        run.tuning.settings(system),
    );
    let (mut agent, steer) = match resumed {
        Ok(agent) => agent,
        Err(error) => return failed(error.to_string(), "journal"),
    };
    agent.set_discovery(discovery);
    handle.attach_steer(steer);
    // What the conversation already holds decides which project instructions are sent again.
    ledger.restore(agent.messages());
    agent.set_carry_over(ledger.clone());
    let sink = ChannelSink {
        pending: None,
        started,
        directory: run.snapshot.directory.clone(),
        version: current_version,
        channel: handle.channel.clone(),
        cancel: handle.cancel.clone(),
    };
    let mut images = Vec::new();
    let text = match &run.task {
        Task::Session {
            prompt,
            attachments: references,
            ..
        } => {
            let attached = env
                .media
                .attach(
                    &handle.run_id,
                    handle.epoch,
                    references,
                    &task_dir,
                    run.image_input,
                )
                .await;
            images = attached.images;
            std::iter::once(prompt.as_str())
                .chain(attached.notes.iter().map(String::as_str))
                .collect::<Vec<_>>()
                .join("\n")
        }
        Task::Ticket {
            ticket_id,
            attempt,
            objective,
            context_summary,
        } => ticket_prompt(
            objective,
            context_summary.as_deref(),
            &idempotency_key(ticket_id, *attempt),
        ),
    };
    let text = if remind {
        format!(
            "<memory-update>The shared memory directory changed. Search memory for current entries when relevant.</memory-update>\n{text}"
        )
    } else {
        text
    };
    let input = frame(
        &text,
        run.current_time,
        &prepared.timezone,
        ledger.active_project_note().as_deref(),
    );
    let outcome = agent
        .run_turn_with_images(&input, images, handle.cancel.clone(), sink)
        .await;
    if let Some(team) = team {
        additional_usage += team.drain().await;
    }
    let summary = agent
        .final_answer()
        .map(|text| text.chars().take(RESULT_SUMMARY_CHARS).collect());
    if matches!(run.task, Task::Ticket { .. }) {
        // An attempt never resumes: its journal has served.
        let _ = std::fs::remove_file(&path);
    }
    match outcome {
        Outcome::Completed => {
            let mut spent = agent.usage();
            spent += additional_usage;
            CanonicalEvent::RunCompleted {
                result_summary: summary,
                usage: Some(Usage {
                    // Cached tokens are input too; the protocol has no finer breakdown yet.
                    input_tokens: spent.input + spent.cache_read + spent.cache_write,
                    output_tokens: spent.output,
                }),
            }
        }
        Outcome::Cancelled => failed("cancelled".to_owned(), "cancelled"),
        Outcome::Failed(reason) => {
            let code = match reason.as_str() {
                "model_first_packet_timeout" => "model_first_packet_timeout",
                "model_stream_idle" => "model_stream_idle",
                "output_limit" => "output_limit",
                "context_overflow" => "context_exhausted",
                message if message.starts_with("context_exhausted") => "context_exhausted",
                _ => "model_error",
            };
            failed(reason, code)
        }
    }
}

fn failed(error: String, code: &str) -> CanonicalEvent {
    CanonicalEvent::RunFailed {
        error,
        code: Some(code.to_owned()),
    }
}

/// The local tools of the session's directory plus the server-backed tools of the dispatch,
/// each behind the output budget guard. A server tool never replaces a local one.
fn tools(
    env: &RunEnv,
    run: &AcceptedRun,
    task_dir: &Path,
    ledger: &Arc<InstructionLedger>,
    timezone: &str,
    files: &meepo_tools::SharedFiles,
) -> HashMap<String, Arc<dyn Tool>> {
    // Commands read the clock in the zone the model sees its times in.
    let mut command_env = vec![("TZ".to_owned(), timezone.to_owned())];
    if let Task::Ticket {
        ticket_id, attempt, ..
    } = &run.task
    {
        command_env.push((
            "MEEPO_IDEMPOTENCY_KEY".to_owned(),
            idempotency_key(ticket_id, *attempt),
        ));
    }
    let workspace = Workspace::new(task_dir.to_path_buf());
    let local = if env.child_pool.is_some() && matches!(run.task, Task::Session { .. }) {
        files.tools(&workspace, command_env, ledger, run.image_input, false)
    } else {
        local_tools(&workspace, command_env, ledger, run.image_input)
    };
    let mut tools: HashMap<String, Arc<dyn Tool>> = local
        .into_iter()
        .map(|tool| (tool.spec().name, tool))
        .collect();
    if !run.snapshot.settings.disable_fetch {
        tools.insert(
            "fetch_url".into(),
            Arc::new(Budgeted::new(Arc::new(meepo_tools::FetchUrl), task_dir)),
        );
    }
    // Tickets pass their key along so a repeated attempt is not a repeated effect.
    let key = match &run.task {
        Task::Ticket {
            ticket_id, attempt, ..
        } => Some(idempotency_key(ticket_id, *attempt)),
        Task::Session { .. } => None,
    };
    for mut export in run.extensions.iter().cloned() {
        export.attempt = key.clone();
        let tool = Arc::new(export);
        let spec = tool.spec();
        tools.insert(spec.name, Arc::new(Budgeted::new(tool, task_dir)));
    }
    for declaration in &run.server_tools {
        let proxy = ServerToolProxy {
            media: env.media.clone(),
            task_dir: task_dir.to_owned(),
            declaration: declaration.clone(),
            run_id: run.handle.run_id.clone(),
            epoch: run.handle.epoch,
            link: env.link.clone(),
        };
        let guarded = Budgeted::new(Arc::new(proxy), task_dir);
        tools.insert(declaration.name.clone(), Arc::new(guarded));
    }
    tools
}

/// The key external calls of one ticket attempt carry, so a repeated attempt call is not a
/// repeated effect.
fn idempotency_key(ticket_id: &str, attempt: u32) -> String {
    format!("{ticket_id}-{attempt}")
}

/// The longest result summary a run reports.
const RESULT_SUMMARY_CHARS: usize = 2_000;

/// Where a run's journal and working directory are.
struct Place {
    journal: PathBuf,
    task_dir: PathBuf,
    /// Whether to start from an empty journal.
    fresh: bool,
}

fn place(data_dir: &Path, task: &Task) -> Place {
    match task {
        Task::Session {
            session_id,
            reset_context,
            ..
        } => Place {
            journal: journal_path(data_dir, session_id),
            task_dir: session_dir(data_dir, session_id),
            fresh: *reset_context,
        },
        // Every attempt gets its own directory and a new conversation.
        Task::Ticket {
            ticket_id, attempt, ..
        } => Place {
            journal: data_dir
                .join("journals")
                .join("tickets")
                .join(format!("{}.jsonl", idempotency_key(ticket_id, *attempt))),
            task_dir: data_dir
                .join("tickets")
                .join(ticket_id)
                .join(format!("attempt-{attempt}")),
            fresh: true,
        },
    }
}

/// Where a session's conversation journal lives, apart from its working directory so that
/// neither a tool nor a cleanup of the directory can touch it.
pub fn journal_path(data_dir: &Path, session_id: &str) -> PathBuf {
    data_dir
        .join("journals")
        .join(format!("{session_id}.jsonl"))
}

/// The directory an interactive session's tools work in; it outlives turns and restarts.
pub fn session_dir(data_dir: &Path, session_id: &str) -> PathBuf {
    data_dir.join("sessions").join(session_id)
}

#[cfg(test)]
mod tests {
    use tokio::sync::mpsc;

    use super::*;

    fn handle() -> RunHandle {
        RunHandle {
            run_id: "r".to_owned(),
            session_id: Some("s".to_owned()),
            ticket_id: None,
            epoch: 1,
            cancel: CancellationToken::new(),
            channel: Arc::new(RunChannel::new("r".to_owned(), 1, Arc::new(Link::new()))),
            silenced: AtomicBool::new(false),
            steer: Mutex::new(Steer::Waiting(Vec::new())),
        }
    }

    #[test]
    fn steering_sent_before_the_agent_exists_reaches_it_in_order() {
        let handle = handle();
        handle.steer("first".to_owned());
        handle.steer("second".to_owned());
        let (agent, mut inbox) = mpsc::unbounded_channel();
        handle.attach_steer(agent);
        handle.steer("third".to_owned());
        let received: Vec<String> = std::iter::from_fn(|| inbox.try_recv().ok()).collect();
        assert_eq!(received, ["first", "second", "third"]);
    }

    #[test]
    fn steering_after_the_turn_ended_is_dropped_quietly() {
        let handle = handle();
        let (agent, inbox) = mpsc::unbounded_channel();
        handle.attach_steer(agent);
        drop(inbox);
        handle.steer("late".to_owned());
    }
}
