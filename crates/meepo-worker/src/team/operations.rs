//! Model-facing lifecycle and sequence-based barriers.
use super::*;
use async_trait::async_trait;
use std::collections::BTreeSet;

struct Operation {
    team: Arc<Team>,
    name: &'static str,
}

#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Target {
    agent_id: String,
    target_seq: u64,
    #[serde(default)]
    offset: usize,
}

fn validate_targets(targets: &[Target]) -> Result<()> {
    if !(1..=32).contains(&targets.len()) {
        return Err("Expected 1 to 32 targets".into());
    }
    let mut seen = BTreeSet::new();
    for t in targets {
        if t.agent_id.trim().is_empty()
            || t.agent_id.len() > 64
            || t.target_seq == 0
            || !seen.insert((&t.agent_id, t.target_seq))
        {
            return Err("Expected distinct agentId and positive targetSeq pairs".into());
        }
    }
    Ok(())
}

fn required<'a>(args: &'a Value, key: &str) -> Result<&'a str> {
    args[key]
        .as_str()
        .filter(|s| !s.trim().is_empty() && s.len() <= 32768)
        .ok_or_else(|| format!("Expected nonempty {key} up to 32 KiB"))
}

#[async_trait]
impl Tool for Operation {
    fn spec(&self) -> ToolSpec {
        let string = json!({"type":"string","minLength":1});
        let (description, props, required) = match self.name {
            "spawn_agent" => (
                "Delegate part of this turn asynchronously. Use create_background_task for work that must outlive this turn. Prefer direct tools for small lookups unless delegation was requested. Children share your starting directory and can read assigned absolute paths elsewhere. general can write and run commands. Assign non-overlapping files. explore investigates, plan designs. Both use Bash for read-only inspection including git diff, without edits or tests. Provide paths, base/head and context. For research, ask for a compact evidence index (usually 3-7 findings with locators). Synthesize the full report yourself. Web defaults off. Enable inherit only for necessary public research. Wait and verify outcomes before answering. Preserve source URLs, substitutions and verification gaps in your reply.",
                json!({"task":string,"activity":meepo_protocol::tool::Activity::parameter(),"web":{"type":"string","enum":["off","inherit"],"default":"off"},"profile":{"type":"string","enum":["general","explore","plan"]}}),
                vec!["task", "activity"],
            ),
            "send_message" => (
                "Give an active or idle agent another instruction. Wait for the new targetSeq, never rely on an older answer.",
                json!({"agentId":string,"message":string}),
                vec!["agentId", "message"],
            ),
            "list_agents" => (
                "List this session's available collaborators, latest instructions and outcomes. Pages start at one.",
                json!({"page":{"type":"integer","minimum":1}}),
                vec![],
            ),
            "wait_agent" => (
                "Wait for specific instruction sequences. Default all, 60 seconds. Timeout or inputPending leaves work running. Handle new user input before resuming the wait. Check outcome and summary. For long reports jump to relevant sections using their offset, or continue with offset=nextOffset, even after close. Do not assume unseen content. Ask focused follow-ups for gaps. Use the meepo history guide for targeted verification if the handoff is insufficient. Do not send or close the same agent in this step.",
                json!({
                    "targets": {
                        "type":"array", "minItems":1, "maxItems":32, "uniqueItems":true,
                        "items":{
                            "type":"object",
                            "properties":{"agentId":string,"targetSeq":{"type":"integer","minimum":1},"offset":{"type":"integer","minimum":0}},
                            "required":["agentId","targetSeq"], "additionalProperties":false
                        }
                    },
                    "mode":{"type":"string","enum":["any","all"]},
                    "timeoutSeconds":{"type":"integer","minimum":0,"maximum":600}
                }),
                vec!["targets"],
            ),
            _ => (
                "Close an agent permanently and cancel its work. Local journals and shared files remain on this worker.",
                json!({"agentId":string}),
                vec!["agentId"],
            ),
        };
        ToolSpec {
            name: self.name.into(),
            description: description.into(),
            parameters: json!({"type":"object","properties":props,"required":required,"additionalProperties":false}),
        }
    }
    fn exclusive(&self, args: &Value) -> Vec<String> {
        match self.name {
            "wait_agent" => args["targets"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|t| t["agentId"].as_str())
                // Several sequences of one child belong to a single wait.
                // Exclusivity applies between calls, not between targets.
                .collect::<BTreeSet<_>>()
                .into_iter()
                .map(String::from)
                .collect(),
            "send_message" | "close_agent" => args["agentId"]
                .as_str()
                .map(String::from)
                .into_iter()
                .collect(),
            _ => vec![],
        }
    }
    async fn call(&self, _id: &str, args: Value, cancel: CancellationToken) -> ToolOutput {
        let result = tokio::select! {
            biased;
            ()=cancel.cancelled()=>Err("cancelled".into()),
            r=self.team.operation(self.name,args)=>r,
        };
        match result {
            Ok(value) => ToolOutput {
                public_bytes: matches!(self.name, "wait_agent" | "list_agents").then_some(0),
                text: value.to_string(),
                ..Default::default()
            },
            Err(text) => ToolOutput {
                text,
                is_error: true,
                ..Default::default()
            },
        }
    }
}

impl Team {
    pub fn register(self: &Arc<Self>, tools: &mut Tools) {
        for name in meepo_protocol::tool::COOPERATION {
            tools.insert(
                name.into(),
                Arc::new(Operation {
                    team: self.clone(),
                    name,
                }),
            );
        }
    }
    async fn operation(self: &Arc<Self>, name: &str, args: Value) -> Result<Value> {
        if self.stop.is_cancelled() {
            return Err("Run stopped".into());
        }
        match name {
            "spawn_agent" => {
                let profile = serde_json::from_value(
                    args.get("profile").cloned().unwrap_or(json!("general")),
                )
                .map_err(|_| "Unknown profile")?;
                let web = serde_json::from_value(args.get("web").cloned().unwrap_or(json!("off")))
                    .map_err(|_| "Unknown web policy")?;
                self.submit(None, profile, web, required(&args, "task")?)
            }
            "send_message" => self.submit(
                Some(required(&args, "agentId")?),
                Profile::General,
                Web::Off,
                required(&args, "message")?,
            ),
            "close_agent" => self.close(required(&args, "agentId")?).await,
            "wait_agent" => {
                let targets: Vec<Target> = serde_json::from_value(args["targets"].clone())
                    .map_err(|_| "Expected targets with agentId and targetSeq")?;
                validate_targets(&targets)?;
                let mode = args.get("mode").map_or(Some("all"), Value::as_str);
                let timeout = args
                    .get("timeoutSeconds")
                    .map_or(Some(60), Value::as_u64)
                    .filter(|n| *n <= 600)
                    .ok_or("Invalid timeout")?;
                if !matches!(mode, Some("any" | "all")) {
                    return Err("Expected any or all".into());
                }
                self.wait(targets, mode == Some("any"), timeout).await
            }
            "list_agents" => {
                let page = args
                    .get("page")
                    .map_or(Some(1), Value::as_u64)
                    .filter(|p| *p > 0)
                    .ok_or("Invalid page")?;
                let slots = self.lock();
                let entries: Vec<_> = slots
                    .values()
                    .filter(|s| !s.data.closed)
                    .skip((page as usize - 1).saturating_mul(10))
                    .take(11)
                    .collect();
                let items: Vec<_> = entries
                    .iter()
                    .take(10)
                    .map(|s| {
                        if s.error.is_some()
                            || s.data.scope != self.scope(s.data.profile, s.data.web)
                        {
                            return json!({"agentId":s.data.id,"state":"unavailable"});
                        }
                        let mut item = preview(s, s.data.accepted);
                        item["task"] = json!(clip(&s.data.goal, 256));
                        item
                    })
                    .collect();
                Ok(answers::bounded(
                    json!({"items":items,"hasMore":entries.len()>10}),
                ))
            }
            _ => Err("Unknown operation".into()),
        }
    }
    fn submit(
        self: &Arc<Self>,
        existing: Option<&str>,
        profile: Profile,
        web: Web,
        message: &str,
    ) -> Result<Value> {
        let mut slots = self.lock();
        let id = existing
            .map(str::to_owned)
            .unwrap_or_else(|| Uuid::new_v4().to_string());
        if existing.is_some() {
            let slot = slots.get(&id).ok_or("Unknown agent in this session")?;
            if slot.data.closed
                || slot.error.is_some()
                || slot.data.scope != self.scope(slot.data.profile, slot.data.web)
            {
                return Err(
                    "Agent closed, unavailable or incompatible with current model or permissions"
                        .into(),
                );
            }
            if slot.live.is_none()
                && !meepo_agent::Journal::current(&self.journal(&id)).unwrap_or(false)
            {
                return Err(
                    "Agent context missing or invalid. Verify effects and start a fresh agent."
                        .into(),
                );
            }
        }
        let queued = if slots.get(&id).is_some_and(|s| s.live.is_some()) {
            None
        } else {
            Some(
                self.ctx
                    .pool
                    .enqueue(&self.ctx.parent.run_id)
                    .ok_or("Worker agent queue full. Wait for current work.")?,
            )
        };
        let slot = slots.entry(id.clone()).or_insert_with(|| Slot {
            data: Record {
                id: id.clone(),
                profile,
                web,
                goal: clip(message, 1024),
                scope: self.scope(profile, web),
                accepted: 0,
                answers: vec![],
                closed: false,
            },
            live: None,
            error: None,
        });
        if slot
            .live
            .as_ref()
            .is_some_and(|l| l.pending.len() >= 64 || l.cancel.is_cancelled())
        {
            return Err("Agent busy or stopping".into());
        }
        slot.data.accepted += 1;
        let seq = slot.data.accepted;
        slot.persist(&self.ctx.root)?;
        let live = slot.live.get_or_insert_with(|| Live {
            execution: Uuid::new_v4().to_string(),
            cancel: self.stop.child_token(),
            enqueued: Instant::now(),
            started: None,
            pending: BTreeMap::new(),
            sender: None,
        });
        live.pending.insert(seq, message.into());
        if let Some(tx) = &live.sender {
            let _ = tx.send(message.into());
        }
        if let Some(waiting) = queued {
            let (team, agent) = (self.clone(), id.clone());
            self.tasks.spawn(async move {
                team.execute(agent, waiting).await;
            });
        }
        Ok(
            json!({"agentId":id,"targetSeq":seq,"profile":slot.data.profile,"web":slot.data.web,"state":slot.state()}),
        )
    }
    async fn wait(&self, targets: Vec<Target>, any: bool, timeout: u64) -> Result<Value> {
        let end = Instant::now() + Duration::from_secs(timeout);
        // A probe never consumes input. The parent collects it after the whole tool
        // batch has been journaled, even if completion wins the race.
        let pending = async {
            loop {
                tokio::time::sleep(Duration::from_secs(2)).await;
                if self.ctx.parent.channel.input_pending().await {
                    break;
                }
            }
        };
        tokio::pin!(pending);
        let mut input_pending = false;
        let mut changes = self.changed.subscribe();
        loop {
            let snapshot = {
                let slots = self.lock();
                let mut done = 0;
                let mut items = Vec::new();
                for t in &targets {
                    let Some(s) = slots.get(&t.agent_id) else {
                        done += 1;
                        items.push((json!({"agentId":t.agent_id,"targetSeq":t.target_seq,"state":"unknown"}), None));
                        continue;
                    };
                    if s.error.is_some()
                        || s.data.scope != self.scope(s.data.profile, s.data.web)
                        || t.target_seq > s.data.accepted
                    {
                        done += 1;
                        items.push((json!({"agentId":s.data.id,"targetSeq":t.target_seq,"state":"unavailable"}), None));
                        continue;
                    }
                    if s.data.through() >= t.target_seq || s.live.is_none() {
                        done += 1;
                    }
                    let answer = s
                        .data
                        .answers
                        .iter()
                        .find(|a| a.through >= t.target_seq)
                        .cloned();
                    items.push((identity(s, t.target_seq), answer));
                }
                let ready = if any { done > 0 } else { done == targets.len() };
                (ready || input_pending || Instant::now() >= end).then_some((ready, items))
            };
            if let Some((ready, items)) = snapshot {
                // Reports cannot change once published. Do disk IO and serialization only
                // once, outside the lock that accepts steers and publishes completions.
                let root = self.ctx.root.clone();
                return tokio::task::spawn_blocking(move || {
                    let rows: Vec<_> = items
                        .into_iter()
                        .zip(targets)
                        .map(|((mut item, answer), target)| {
                            if let Some(answer) = answer {
                                match answer.page(&root, &target.agent_id, target.offset) {
                                    Ok(result) => item["result"] = result,
                                    Err(message) => item["error"] = json!(message),
                                }
                            }
                            item
                        })
                        .collect();
                    answers::bounded(json!({"items":rows,"waitTimedOut":!ready && !input_pending, "inputPending":input_pending}))
                })
                .await
                .map_err(|_| "Could not read agent reports".to_owned());
            }
            tokio::select! {
                _ = changes.changed() => {}
                _ = tokio::time::sleep_until(end) => {}
                _ = &mut pending, if self.ctx.interactive => input_pending = true,
            }
        }
    }
    async fn close(&self, id: &str) -> Result<Value> {
        let mut changes = self.changed.subscribe();
        loop {
            {
                let mut slots = self.lock();
                let slot = slots.get_mut(id).ok_or("Unknown agent")?;
                if let Some(l) = &slot.live {
                    l.cancel.cancel()
                } else {
                    slot.data.closed = true;
                    slot.data.goal.clear();
                    slot.persist(&self.ctx.root)?;
                    return Ok(json!({"agentId":id,"state":"closed"}));
                }
            }
            let _ = changes.changed().await;
        }
    }
}

fn identity(slot: &Slot, seq: u64) -> Value {
    let d = &slot.data;
    json!({"agentId":d.id,"targetSeq":seq,"state":slot.state(),"profile":d.profile,"web":d.web,"completedThrough":d.through()})
}

fn preview(slot: &Slot, seq: u64) -> Value {
    let mut item = identity(slot, seq);
    if let Some(a) = slot.data.answers.iter().find(|a| a.through >= seq) {
        item["result"] = a.preview();
    }
    item
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wait_targets_are_distinct_by_agent_and_sequence() {
        let target = |seq| Target {
            agent_id: "a".into(),
            target_seq: seq,
            offset: 0,
        };
        assert!(validate_targets(&[target(1), target(2)]).is_ok());
        assert!(validate_targets(&[target(1), target(1)]).is_err());
        assert!(validate_targets(&[target(0)]).is_err());
    }

    #[test]
    fn sequence_barriers_do_not_consume_or_replace_earlier_outcomes() {
        let mut slot = Slot {
            data: Record {
                id: "example".into(),
                goal: "goal".into(),
                profile: Profile::General,
                web: Web::Off,
                scope: "test".into(),
                accepted: 3,
                answers: vec![],
                closed: false,
            },
            live: None,
            error: None,
        };
        slot.data
            .finish(std::path::Path::new("."), 1, "completed", "first");
        assert!(preview(&slot, 2)["result"].is_null());
        slot.data
            .finish(std::path::Path::new("."), 2, "timeout", "verify effects");
        slot.data
            .finish(std::path::Path::new("."), 3, "completed", "third");
        assert_eq!(preview(&slot, 1)["result"]["summary"], "first");
        assert_eq!(preview(&slot, 2)["result"]["status"], "timeout");
        assert_eq!(preview(&slot, 3)["result"]["summary"], "third");
    }
}
