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
}

fn validate_targets(targets: &[Target]) -> Result<()> {
    if !(1..=32).contains(&targets.len()) {
        return Err("Expected 1 to 32 targets".into());
    }
    let mut seen = BTreeSet::new();
    for t in targets {
        if t.agent_id.trim().is_empty()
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
                "Delegate one independent objective asynchronously. general can write and run commands in YOUR shared directory. Assign non-overlapping files. explore reviews read-only, plan designs read-only. Provide all necessary context. Wait for results before answering.",
                json!({"task":string,"profile":{"type":"string","enum":["general","explore","plan"]}}),
                vec!["task"],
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
                "Wait for specific instruction sequences. Default all, 60 seconds. Timeout leaves work running. Do not send or close the same agent in this step.",
                json!({
                    "targets": {
                        "type":"array", "minItems":1, "maxItems":32, "uniqueItems":true,
                        "items":{
                            "type":"object",
                            "properties":{"agentId":string,"targetSeq":{"type":"integer","minimum":1}},
                            "required":["agentId","targetSeq"], "additionalProperties":false
                        }
                    },
                    "mode":{"type":"string","enum":["any","all"]},
                    "timeoutSeconds":{"type":"integer","minimum":0,"maximum":600}
                }),
                vec!["targets"],
            ),
            _ => (
                "Permanently close an agent, cancel its work and forget its private context. Shared files remain.",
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
                self.submit(None, profile, required(&args, "task")?)
            }
            "send_message" => self.submit(
                Some(required(&args, "agentId")?),
                Profile::General,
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
                        if s.error.is_some() || s.data.scope != self.scope(s.data.profile) {
                            return json!({"agentId":s.data.id,"state":"unavailable"});
                        }
                        let mut item = view(s, s.data.accepted);
                        item["task"] = json!(clip(&s.data.goal, 256));
                        item
                    })
                    .collect();
                Ok(bounded(json!({"items":items,"hasMore":entries.len()>10})))
            }
            _ => Err("Unknown operation".into()),
        }
    }
    fn submit(
        self: &Arc<Self>,
        existing: Option<&str>,
        profile: Profile,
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
                || slot.data.scope != self.scope(slot.data.profile)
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
                goal: clip(message, 1024),
                scope: self.scope(profile),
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
        Ok(json!({"agentId":id,"targetSeq":seq,"profile":slot.data.profile,"state":slot.state()}))
    }
    async fn wait(&self, targets: Vec<Target>, any: bool, timeout: u64) -> Result<Value> {
        let end = Instant::now() + Duration::from_secs(timeout);
        let mut changes = self.changed.subscribe();
        loop {
            {
                let slots = self.lock();
                let mut done = 0;
                let mut items = Vec::new();
                for t in &targets {
                    let Some(s) = slots.get(&t.agent_id) else {
                        done += 1;
                        items.push(json!({"agentId":clip(&t.agent_id,64),"targetSeq":t.target_seq,"state":"unknown"}));
                        continue;
                    };
                    if s.error.is_some()
                        || s.data.scope != self.scope(s.data.profile)
                        || t.target_seq == 0
                        || t.target_seq > s.data.accepted
                    {
                        done += 1;
                        items.push(json!({"agentId":s.data.id,"targetSeq":t.target_seq,"state":"unavailable"}));
                        continue;
                    }
                    if s.data.through() >= t.target_seq || s.live.is_none() {
                        done += 1;
                    }
                    items.push(view(s, t.target_seq));
                }
                let ready = if any { done > 0 } else { done == targets.len() };
                if ready || Instant::now() >= end {
                    return Ok(bounded(json!({"items":items,"waitTimedOut":!ready})));
                }
            }
            let _ = tokio::time::timeout_at(end, changes.changed()).await;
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
                    slot.data.answers.clear();
                    slot.data.goal.clear();
                    slot.persist(&self.ctx.root)?;
                    if let Err(e) = std::fs::remove_file(self.journal(id))
                        && e.kind() != std::io::ErrorKind::NotFound
                    {
                        return Err(e.to_string());
                    }
                    return Ok(json!({"agentId":id,"state":"closed"}));
                }
            }
            let _ = changes.changed().await;
        }
    }
}

fn view(slot: &Slot, seq: u64) -> Value {
    let d = &slot.data;
    let mut item = json!({"agentId":d.id,"targetSeq":seq,"state":slot.state(),"profile":d.profile,"completedThrough":d.through()});
    if let Some(a) = d.answers.iter().find(|a| a.through >= seq) {
        item["result"] = json!(a);
    }
    item
}

fn bounded(mut value: Value) -> Value {
    // Budget serialized bytes, including JSON escaping. Never remove a target's status.
    for field in ["summary", "task"] {
        while value.to_string().len() > 32768 {
            let Some(items) = value["items"].as_array_mut() else {
                break;
            };
            let Some(item) = items
                .iter_mut()
                .filter_map(|i| {
                    if field == "summary" {
                        i.get_mut("result")
                    } else {
                        Some(i)
                    }
                })
                .filter(|i| i[field].as_str().is_some_and(|s| !s.is_empty()))
                .max_by_key(|v| v[field].as_str().map_or(0, str::len))
            else {
                break;
            };
            if let Some(text) = item[field].as_str() {
                item[field] = json!(clip(text, text.len() / 2));
                item["truncated"] = json!(true);
            }
        }
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wait_targets_are_distinct_by_agent_and_sequence() {
        let target = |seq| Target {
            agent_id: "a".into(),
            target_seq: seq,
        };
        assert!(validate_targets(&[target(1), target(2)]).is_ok());
        assert!(validate_targets(&[target(1), target(1)]).is_err());
        assert!(validate_targets(&[target(0)]).is_err());
    }

    #[test]
    fn multi_wait_preserves_every_sequence_under_the_utf8_budget() {
        let items:Vec<_>=(1..=32).map(|seq|json!({"targetSeq":seq,"state":"idle","result":{"status":"completed","summary":"界".repeat(2048)}})).collect();
        let result = bounded(json!({"items":items}));
        assert!(result.to_string().len() <= 32768);
        for (i, item) in result["items"].as_array().unwrap().iter().enumerate() {
            assert_eq!(item["targetSeq"], i + 1);
            assert_eq!(item["result"]["status"], "completed");
            assert!(item["result"]["truncated"].as_bool().unwrap_or(false));
        }
    }
    #[test]
    fn sequence_barriers_do_not_consume_or_replace_earlier_outcomes() {
        let mut slot = Slot {
            data: Record {
                id: "example".into(),
                goal: "goal".into(),
                profile: Profile::General,
                scope: "test".into(),
                accepted: 3,
                answers: vec![],
                closed: false,
            },
            live: None,
            error: None,
        };
        slot.data.finish(1, "completed", "first");
        assert!(view(&slot, 2)["result"].is_null());
        slot.data.finish(2, "timeout", "verify effects");
        slot.data.finish(3, "completed", "third");
        assert_eq!(view(&slot, 1)["result"]["summary"], "first");
        assert_eq!(view(&slot, 2)["result"]["status"], "timeout");
        assert_eq!(view(&slot, 3)["result"]["summary"], "third");
    }
}
