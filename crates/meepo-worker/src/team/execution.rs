//! The parent's lease and event queue are the only authority for child actions.
use super::*;
use meepo_agent::Permit;
use tokio::sync::oneshot;

struct Reporter {
    team: Arc<Team>,
    progress: ChildActivity,
    cancel: CancellationToken,
    start: Instant,
}
impl Reporter {
    async fn publish(&self, mut progress: ChildActivity) {
        progress.elapsed_ms = self.start.elapsed().as_millis() as u64;
        let events = vec![CanonicalEvent::Subagent { progress }];
        if self.team.ctx.parent.channel.append(events).await.is_err() {
            self.team.ctx.parent.cancel.cancel();
        }
    }
    async fn status(&self, state: &str) {
        let mut p = self.progress.clone();
        p.state = state.into();
        self.publish(p).await
    }
}

#[async_trait::async_trait]
impl EventSink for &mut Reporter {
    fn steer_recorded(&mut self) {
        self.progress.instruction_seq += 1
    }
    async fn emit(&mut self, event: AgentEvent) {
        if matches!(
            event,
            AgentEvent::TextDelta(_) | AgentEvent::ReasoningDelta(_)
        ) {
            return;
        }
        if let AgentEvent::Assistant { message, .. } = &event
            && message.tool_calls().is_empty()
            && !message.assistant_text().is_empty()
        {
            // A steer may have arrived during the final response. Keep the exact sequence this
            // answer covered, even if the same model loop immediately starts a follow-up.
            let mut slots = self.team.lock();
            if let Some(slot) = slots.get_mut(&self.progress.agent_id)
                && slot.data.accepted > self.progress.instruction_seq
            {
                slot.data.finish(
                    &self.team.ctx.root,
                    self.progress.instruction_seq,
                    "completed",
                    &message.assistant_text(),
                );
                let _ = slot.persist(&self.team.ctx.root);
                self.team.notify();
            }
        }
        for event in crate::sink::canonical(event) {
            let mut p = self.progress.clone();
            match event {
                CanonicalEvent::RunMetric {
                    activity,
                    measurement: m,
                } => {
                    p.state = "usage".into();
                    p.activity = Some(activity);
                    p.measurement = Some(m)
                }
                CanonicalEvent::ToolCall {
                    tool_call_id,
                    tool_name,
                    args,
                } => {
                    p.state = "tool_call".into();
                    p.tool_call_id = Some(tool_call_id);
                    p.tool_name = Some(tool_name);
                    p.args_digest = Some(format!("{:x}", Sha256::digest(args.to_string())));
                }
                CanonicalEvent::ToolResult {
                    tool_call_id,
                    is_error,
                    ..
                } => {
                    p.state = if is_error {
                        "tool_error"
                    } else {
                        "tool_result"
                    }
                    .into();
                    p.tool_call_id = Some(tool_call_id);
                }
                _ => continue,
            }
            tokio::select! {
                biased;
                ()=self.cancel.cancelled()=>return,
                ()=self.publish(p)=>{}
            }
        }
    }
}

impl Team {
    pub(super) async fn execute(self: Arc<Self>, id: String, waiting: oneshot::Receiver<Permit>) {
        let (cancel, mut p) = {
            let slots = self.lock();
            let Some(s) = slots.get(&id) else { return };
            let Some(l) = &s.live else { return };
            (
                l.cancel.clone(),
                ChildActivity {
                    agent_id: id.clone(),
                    execution_id: l.execution.clone(),
                    instruction_seq: s.data.through() + 1,
                    profile: s.data.profile.name().into(),
                    state: "queued".into(),
                    ..Default::default()
                },
            )
        };
        let queued = Reporter {
            team: self.clone(),
            progress: p.clone(),
            cancel: cancel.clone(),
            start: Instant::now(),
        };
        queued.status("queued").await;
        let permit = tokio::select! {
            biased;
            ()=cancel.cancelled()=>None,
            permit=waiting=>permit.ok()
        };
        let now = permit
            .as_ref()
            .map_or_else(Instant::now, Permit::granted_at);
        if permit.is_some() {
            if let Some(l) = self.lock().get_mut(&id).and_then(|s| s.live.as_mut()) {
                l.started = Some(now);
                p.queue_ms = now.duration_since(l.enqueued).as_millis() as u64;
            }
            self.notify();
        }
        let deadline = now + CHILD_LIMIT;
        loop {
            let (profile, web, input, tx, first) = {
                let mut slots = self.lock();
                let Some(slot) = slots.get_mut(&id) else {
                    return;
                };
                let Some(l) = slot.live.as_mut() else { return };
                let first = slot.data.through() + 1;
                let Some(input) = l.pending.get(&first).cloned() else {
                    break;
                };
                let (tx, rx) = mpsc::unbounded_channel();
                for (_, text) in l.pending.range((first + 1)..) {
                    let _ = tx.send(text.clone());
                }
                l.sender = Some(tx);
                (slot.data.profile, slot.data.web, input, rx, first)
            };
            p.instruction_seq = first;
            p.outcome = None;
            let report = Reporter {
                team: self.clone(),
                progress: p.clone(),
                cancel: cancel.clone(),
                start: now,
            };
            let (outcome, seq) = if permit.is_none() || cancel.is_cancelled() {
                (Err("cancelled".into()), first)
            } else {
                bounded(
                    self.turn(&id, profile, web, &input, tx, report),
                    deadline,
                    &cancel,
                )
                .await
            };
            let status = match &outcome {
                Ok(_) => "completed",
                Err(e) if e == "timeout" => "timeout",
                Err(e) if e == "cancelled" => "cancelled",
                _ => "failed",
            };
            let (finished, terminal) = {
                let mut slots = self.lock();
                let Some(slot) = slots.get_mut(&id) else {
                    return;
                };
                let through = if outcome.is_ok() {
                    seq
                } else {
                    slot.data.accepted
                };
                slot.data.finish(
                    &self.ctx.root,
                    through,
                    status,
                    &outcome.unwrap_or_else(|e| e),
                );
                p.outcome = slot.data.answers.last().map(|a| a.outcome);
                p.instruction_seq = through;
                if let Some(l) = &mut slot.live {
                    l.sender = None;
                    l.pending.retain(|k, _| *k > through);
                }
                let saved = slot.persist(&self.ctx.root).is_ok();
                let finished = !saved || through >= slot.data.accepted;
                if finished {
                    slot.live = None
                }
                let failed = !saved
                    || slot
                        .data
                        .answers
                        .last()
                        .is_some_and(|a| a.status == "failed");
                (finished, if failed { "failed" } else { status })
            };
            self.notify();
            if finished {
                let reporter = Reporter {
                    team: self.clone(),
                    progress: p,
                    cancel,
                    start: now,
                };
                reporter.status(terminal).await;
                break;
            }
        }
    }

    async fn turn(
        self: &Arc<Self>,
        id: &str,
        profile: Profile,
        web: Web,
        input: &str,
        mut backlog: mpsc::UnboundedReceiver<String>,
        mut report: Reporter,
    ) -> (Result<String>, u64) {
        let seq = report.progress.instruction_seq;
        tokio::select! {
            biased;
            () = report.cancel.cancelled() => return (Err("cancelled".into()),seq),
            () = report.status("running") => {}
        }
        let ctx = &self.ctx;
        let readonly = profile != Profile::General;
        let registration = ctx.cli.register(
            crate::cli::Context {
                channel: ctx.parent.channel.clone(),
                journal: self.journal(id),
                conversation_root: None,
                child: true,
                read_only: readonly,
                manager: ctx.processes.manager.clone(),
            },
            &report.cancel,
        );
        let mut command_env = registration.env.clone();
        command_env.push(("TZ".into(), ctx.timezone.clone()));
        let ledger = InstructionLedger::new(ctx.limits);
        let mut tools: Tools = ctx
            .files
            .tools(
                &Workspace::new(ctx.dir.clone()),
                command_env.clone(),
                &ledger,
                ctx.image_input,
            )
            .into_iter()
            .filter(|t| {
                !readonly
                    || matches!(
                        t.spec().name.as_str(),
                        "bash" | "read" | "grep" | "find" | "ls"
                    )
            })
            .map(|t| (t.spec().name, t))
            .collect();
        if !readonly {
            let mut scope = ctx.processes.clone();
            scope.pending = None;
            scope.install(
                &mut tools,
                Workspace::new(ctx.dir.clone()),
                command_env.clone(),
                ledger.clone(),
            );
        }
        for (name, tool) in &ctx.inherited {
            if profile.permits(name, web) {
                tools.insert(name.clone(), tool.clone());
            }
        }
        let role = match profile {
            Profile::General => {
                "Work only on your assignment. Coordinate writes in the shared directory. Read before changing files. Test your changes."
            }
            Profile::Explore => {
                "Review available evidence read-only. Cite relevant files and limitations."
            }
            Profile::Plan => {
                "Inspect the project read-only. Explain constraints, options and an actionable plan."
            }
        };
        let access = if readonly {
            "Use absolute paths for assigned files outside this directory. Bash is for read-only inspection such as git status, log, show and diff. Never edit files, switch revisions, build, test, install or perform other side effects."
        } else {
            ""
        };
        let network = if web == Web::Off {
            "No web research. Do not use shell commands or other tools to work around this."
        } else {
            "For public research use only the provided web_search and fetch_url tools, never shell or other routes. Report the URLs actually read. If a requested source fails, explain the gap and mark a substitute or snippet as partial."
        };
        let system = format!(
            "You are a delegated {} agent. Shared working directory: {}. {} {access} {network} {}",
            profile.name(),
            ctx.dir.display(),
            role,
            include_str!("../../prompts/delegation.md").trim()
        );
        let mut prepared = ctx.prepared.clone();
        prepared.skill = None;
        prepared.window = None;
        prepared.conditional = false;
        tools.insert(
            "read_instructions".into(),
            Arc::new(crate::prompt::Instructions(prepared.clone())),
        );
        let runtime = crate::prompt::Runtime::new(
            prepared,
            ctx.sources.clone(),
            ledger.clone(),
            system,
            ctx.window,
        );
        tools.insert("update_plan".into(), Arc::new(meepo_agent::UpdatePlan));
        tools.insert("load_skill".into(), runtime.clone());
        let (mut agent, steer) = match Agent::resume(
            ctx.model.clone(),
            tools,
            &self.journal(id),
            u64::from(ctx.window),
            ctx.tuning.settings(String::new()),
        ) {
            Ok(pair) => pair,
            Err(_) => {
                return (
                    Err("Agent journal unavailable. Check effects before retrying.".into()),
                    seq,
                );
            }
        };
        agent.set_context(runtime);
        while let Ok(msg) = backlog.try_recv() {
            let _ = steer.send(msg);
        }
        let cancel = report.cancel.clone();
        let result = {
            let work = agent.run_turn(input, cancel, &mut report);
            tokio::pin!(work);
            loop {
                tokio::select! {
                    biased;
                    Some(msg)=backlog.recv()=>{let _=steer.send(msg);}
                    result=&mut work=>break result
                }
            }
        };
        *self.spent.lock().unwrap_or_else(PoisonError::into_inner) += agent.usage();
        let outcome = match result {
            Outcome::Completed => agent
                .final_answer()
                .map(str::to_owned)
                .ok_or_else(|| "Agent produced no final answer".into()),
            Outcome::Cancelled => Err("cancelled".into()),
            Outcome::Failed(error) => Err(error),
        };
        (outcome, report.progress.instruction_seq)
    }
}

const CHILD_LIMIT: Duration = Duration::from_secs(7200);

async fn bounded(
    work: impl Future<Output = (Result<String>, u64)>,
    deadline: Instant,
    cancel: &CancellationToken,
) -> (Result<String>, u64) {
    tokio::pin!(work);
    tokio::select! {
        biased;
        () = tokio::time::sleep_until(deadline) => {
            cancel.cancel();
            // Drain outstanding tool calls before releasing the execution permit.
            let (_, seq) = work.await;
            (Err("timeout".into()), seq)
        },
        result = &mut work => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test(start_paused = true)]
    async fn execution_limit_starts_at_admission_and_only_drains_the_child() {
        let parent = CancellationToken::new();
        let child = parent.child_token();
        let pool = Pool::new(1, 1);
        let active = pool.enqueue("a").unwrap().await.unwrap();
        let waiting = pool.enqueue("b").unwrap();
        tokio::time::advance(Duration::from_secs(30)).await;
        let start = Instant::now();
        drop(active);
        tokio::time::advance(Duration::from_secs(10)).await;
        let permit = waiting.await.unwrap();
        let work = async {
            child.cancelled().await;
            tokio::time::sleep(Duration::from_secs(1)).await;
            (Err("cancelled".into()), 2)
        };
        let result = bounded(work, permit.granted_at() + CHILD_LIMIT, &child).await;
        assert_eq!(result, (Err("timeout".into()), 2));
        assert_eq!(start.elapsed(), Duration::from_secs(7201));
        assert!(!parent.is_cancelled());
    }
}
