use super::*;
use crate::call::{into_output, parse_args};
use meepo_agent::{Tool, ToolOutput, ToolSpec};
use serde_json::{Value, json};

pub(super) fn summary(p: &Process) -> Value {
    json!({
        "processId":p.process_id, "description":p.description, "status":p.status,
        "exitCode":p.exit_code, "startedAt":p.started_at, "deadline":p.deadline,
    })
}
impl Scope {
    pub fn install(
        &self,
        tools: &mut std::collections::HashMap<String, Arc<dyn Tool>>,
        workspace: crate::Workspace,
        env: Vec<(String, String)>,
        ledger: Arc<crate::InstructionLedger>,
    ) {
        let mut bash = bash::BashTool::new(workspace.clone(), env);
        bash.scope = Some(self.clone());
        let guarded = crate::Budgeted::new(Arc::new(bash), workspace.root());
        tools.insert(
            "bash".into(),
            Arc::new(crate::project_instructions::WithInstructions::new(
                Arc::new(guarded),
                workspace,
                ledger,
            )),
        );
        for name in ["process_list", "process_output", "process_stop"] {
            tools.insert(name.into(), Arc::new(Operation(self.clone(), name)));
        }
    }
    pub(crate) fn describe(&self, spec: &mut ToolSpec) {
        let l = &self.manager.limits;
        spec.description.push_str(&format!(" Set background for long work or services, without shell &. Otherwise after {}s yield a processId if capacity allows. Running does not mean successful. Use process_output to wait or verify. Default deadline {}s from launch.",l.foreground_seconds,l.timeout_seconds));
        let props = &mut spec.parameters["properties"];
        props["timeout"]["description"] =
            json!("Execution deadline in seconds, including time in the foreground.");
        props["background"] = json!({"type":"boolean"});
        props["description"] = json!({"type":"string","description":"Short safe purpose for operators. Omit paths, secrets and command text."});
        if self.allow_notify {
            props["notify"] = json!({"type":"boolean","description":"Notify this session when done unless already observed. Default true. Set false for quiet services."});
        }
    }
}
struct Operation(Scope, &'static str);
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Args {
    process_id: String,
    offset: Option<u64>,
    timeout: Option<u64>,
    #[serde(default)]
    wait: bool,
}
#[async_trait::async_trait]
impl Tool for Operation {
    fn spec(&self) -> ToolSpec {
        let id = json!({"type":"string"});
        let (description, parameters) = match self.1 {
            "process_list" => (
                "List managed processes for this session or ticket attempt. Running first, then recent outcomes. Follow nextOffset.",
                json!({"type":"object","properties":{"offset":{"type":"integer","minimum":0}}}),
            ),
            "process_stop" => (
                "Stop a managed command and its process group.",
                json!({"type":"object","properties":{"processId":id},"required":["processId"]}),
            ),
            _ => (
                "Read combined output from an absolute byte offset. Follow nextOffset. wait waits for exit up to timeout seconds (default 60), without killing the process.",
                json!({"type":"object","properties":{"processId":id,"offset":{"type":"integer","minimum":0},"wait":{"type":"boolean"},"timeout":{"type":"integer","minimum":1,"maximum":600}},"required":["processId"]}),
            ),
        };
        ToolSpec {
            name: self.1.into(),
            description: description.into(),
            parameters,
        }
    }
    async fn call(&self, _: &str, args: Value, cancel: CancellationToken) -> ToolOutput {
        let mut output = into_output(self.execute(args, cancel).await);
        if self.1 == "process_output" && !output.is_error {
            let header = output
                .text
                .split_once('\n')
                .map(|(h, _)| h)
                .unwrap_or(&output.text);
            output.public_bytes = Some(header.len());
            output.is_error = serde_json::from_str::<Value>(header)
                .ok()
                .is_some_and(|v| matches!(v["status"].as_str(), Some("failed" | "timed_out")));
        }
        output
    }
}
impl Operation {
    async fn execute(&self, args: Value, cancel: CancellationToken) -> Outcome {
        let scope = &self.0;
        if self.1 == "process_list" {
            let mut records: Vec<_> = scope
                .manager
                .entries()
                .values()
                .filter_map(|j| {
                    let d = j.lock();
                    scope.owns(&d.meta).then(|| summary(&d.meta))
                })
                .collect();
            records.sort_by_key(|v| {
                (
                    !matches!(v["status"].as_str(), Some("running" | "stopping")),
                    std::cmp::Reverse(v["startedAt"].as_i64()),
                )
            });
            let start = args.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
            let end = start.saturating_add(32).min(records.len());
            let items = records
                .get(start..end)
                .ok_or("Invalid process list offset")?;
            return Ok(
                json!({"items":items,"nextOffset":(end<records.len()).then_some(end)}).to_string(),
            );
        }
        let args: Args = parse_args(args)?;
        let job = scope
            .manager
            .entries()
            .get(&args.process_id)
            .filter(|j| scope.owns(&j.lock().meta))
            .cloned()
            .ok_or("Unknown process in this scope")?;
        if self.1 == "process_stop" {
            job.stop();
        }
        if args.wait || self.1 == "process_stop" {
            let deadline = tokio::time::sleep(Duration::from_secs(
                args.timeout.unwrap_or(60).clamp(1, 600),
            ));
            tokio::pin!(deadline);
            loop {
                tokio::select! {
                    ()=job.done.cancelled()=>break,
                    ()=cancel.cancelled()=>return Err("Wait cancelled".into()),
                    ()=&mut deadline=>break,
                    ()=tokio::time::sleep(Duration::from_secs(1)),if scope.pending.is_some()=>{
                        if let Some(hint)=&scope.pending && tokio::time::timeout(Duration::from_millis(500),hint.pending()).await.unwrap_or(false){break;}
                    }
                }
            }
        }
        let mut d = job.lock();
        if self.1 == "process_stop" {
            return Ok(summary(&d.meta).to_string());
        }
        let offset = args.offset.unwrap_or(0);
        if offset > d.total {
            return Err("Offset beyond end of output".into());
        }
        if !d.meta.status.live() {
            d.notify = false;
        }
        let first = d.total - d.log.len() as u64;
        let start = offset.max(first);
        let mut bytes: Vec<_> = d
            .log
            .iter()
            .skip((start - first) as usize)
            .take(scope.manager.limits.page_bytes)
            .copied()
            .collect();
        if (start + (bytes.len() as u64) < d.total || d.meta.status.live())
            && let Err(e) = std::str::from_utf8(&bytes)
            && e.error_len().is_none()
        {
            bytes.truncate(e.valid_up_to());
        }
        let next = start + bytes.len() as u64;
        let mut h = summary(&d.meta);
        h["offset"] = json!(start);
        h["discardedBytes"] = json!(start - offset);
        h["nextOffset"] = json!(next);
        h["hasMore"] = json!(next < d.total);
        Ok(format!("{h}\n{}", String::from_utf8_lossy(&bytes)))
    }
}
