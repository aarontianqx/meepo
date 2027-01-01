//! The streaming card of one run: what it has shown so far, how run events change it, and how it
//! renders as CardKit JSON.

use crate::components::{Button, caption, status_row};

mod details;
mod progress;
pub use details::display_model;
use meepo_core::RunStatus;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// A card's JSON stays under this many bytes (the platform refuses cards past 30 KB); longer
/// answers continue on a new card.
const CARD_BYTES: usize = 26_000;
/// A page always holds at least this much text, even with tool pills.
const MIN_PAGE_BYTES: usize = 4_000;

const NO_OUTPUT_TEXT: &str = "本次运行没有可显示的内容。";
const PROCESSING_TEXT: &str = "正在处理，请稍候…";
const MODEL_FAILED: &str = "模型调用失败，请稍后再试。";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Streaming,
    Completed,
    Failed,
    /// A merged or dropped input with no visible card.
    Silent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolState {
    Running,
    Completed,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Pill {
    pub call_id: String,
    pub name: String,
    pub purpose: String,
    pub state: ToolState,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShareRetry {
    pub attempts: usize,
    pub next_at: Option<i64>,
}

/// Everything the streamer remembers about one run's card; stored so a restart resumes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CardState {
    #[serde(default)]
    pub details: details::Details,
    #[serde(default)]
    pub attempts: u32,
    #[serde(default)]
    pub retry_at: Option<i64>,
    #[serde(default)]
    pub delivery_error: Option<String>,
    #[serde(default)]
    pub offer_share: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub share_retry: Option<ShareRetry>,
    pub run_id: String,
    /// Highest run event folded in.
    pub last_seq: u64,
    /// The durable text, assistant messages joined by a blank line.
    pub text: String,
    /// Rebuild progress from the live run, never from a stale persisted timer.
    #[serde(skip)]
    pub progress: Option<String>,
    #[serde(skip)]
    pub generating: bool,
    pub tools: Vec<Pill>,
    tasks: progress::Tasks,
    pub phase: Phase,
    /// The card entity of the current page.
    pub card_id: Option<String>,
    /// The card entity has been sent into the chat.
    pub replied: bool,
    pub send_started_at: Option<i64>,
    /// Counts up with every update of the card entity.
    pub sequence: u32,
    /// The page being shown, from 0.
    pub part: u32,
    /// Byte offset in the displayed Markdown where the current page starts.
    pub offset: usize,
    /// The platform refused a page for its highlighted code; fences render without a language.
    #[serde(default)]
    pub plain_code: bool,
    /// Something changed since the last flush.
    pub dirty: bool,
    /// Streamed text not yet covered by a durable event; lost on restart by design.
    #[serde(skip)]
    pub tail: String,
}

impl CardState {
    pub fn new(run_id: &str) -> CardState {
        CardState {
            details: Default::default(),
            attempts: 0,
            retry_at: None,
            delivery_error: None,
            offer_share: false,
            share_retry: None,
            run_id: run_id.to_owned(),
            last_seq: 0,
            text: String::new(),
            progress: None,
            generating: false,
            tools: Vec::new(),
            tasks: progress::Tasks::default(),
            phase: Phase::Streaming,
            card_id: None,
            replied: false,
            send_started_at: None,
            sequence: 0,
            part: 0,
            offset: 0,
            plain_code: false,
            dirty: false,
            tail: String::new(),
        }
    }

    /// The text the card shows: the durable text plus what streams after it.
    pub fn shown_text(&self) -> String {
        let raw = match (self.text.is_empty(), self.tail.is_empty()) {
            (_, true) => self.text.clone(),
            (true, false) => self.tail.clone(),
            (false, false) => format!("{}\n\n{}", self.text, self.tail),
        };
        chat_markdown(&raw)
    }

    /// Whether the run has nothing to show (yet).
    pub fn is_blank(&self) -> bool {
        self.text.is_empty()
            && self.tail.is_empty()
            && self.progress.is_none()
            && self.tools.is_empty()
    }

    /// Streamed text arrives before its durable event.
    pub fn push_live_text(&mut self, text: &str) {
        if self.phase == Phase::Streaming {
            self.generating = false;
            self.tail.push_str(text);
            self.dirty = true;
        }
    }

    pub fn update_progress(&mut self, status: RunStatus, elapsed_ms: i64) {
        if self.phase != Phase::Streaming {
            return;
        }
        let label = match status {
            RunStatus::Queued if self.details.manual => "已安排压缩，等待执行",
            RunStatus::Running if self.details.manual => "正在整理上下文",
            RunStatus::Queued => "排队中",
            RunStatus::Dispatched => "已派发，等待 Worker 接收",
            RunStatus::Running if !self.tail.is_empty() => "正在回复",
            RunStatus::Running
                if self
                    .tools
                    .iter()
                    .any(|t| t.state == ToolState::Running && t.name != "wait_agent") =>
            {
                "正在使用工具"
            }
            RunStatus::Running
                if self
                    .tools
                    .iter()
                    .any(|t| t.state == ToolState::Running && t.name == "wait_agent")
                    && self.tasks.active() =>
            {
                "等待子任务"
            }
            RunStatus::Running if self.generating => "思考中",
            RunStatus::Running if self.tasks.active() => "并行处理中",
            RunStatus::Running if self.tools.last().is_some_and(|t| t.name == "wait_agent") => {
                "整理结果"
            }
            RunStatus::Running => "正在处理",
            _ => return,
        };
        let label = if self.details.mail {
            format!("来自其他会话 · {label}")
        } else {
            label.to_owned()
        };
        // A slow run should look live without spending the platform budget on a stopwatch.
        let seconds = elapsed_ms.max(0) / 1000;
        let bucket = if seconds < 60 {
            seconds / 10 * 10
        } else {
            seconds / 30 * 30
        };
        let progress = if bucket > 0 {
            format!("{label} · {bucket} 秒")
        } else {
            format!("{label}…")
        };
        if self.progress.as_ref() != Some(&progress) {
            self.progress = Some(progress);
            self.dirty = true;
        }
    }

    /// Folds one stored run event in. Events at or below `last_seq` are already folded.
    pub fn apply(&mut self, seq: u64, event: &Value) {
        if seq <= self.last_seq {
            return;
        }
        self.last_seq = seq;
        if self.phase != Phase::Streaming {
            return;
        }
        let field = |name: &str| event.get(name).and_then(Value::as_str);
        match field("type").unwrap_or_default() {
            "assistant_text" => {
                self.tail.clear();
                if !self.text.is_empty() {
                    self.text.push_str("\n\n");
                }
                self.text.push_str(field("content").unwrap_or_default());
            }
            "run_metric" => self.details.measure(event),
            "tool_call" => {
                self.generating = false;
                let name = field("toolName").unwrap_or_default();
                self.tools.push(Pill {
                    purpose: progress::purpose(name, event["args"]["activity"].as_str()).into(),
                    call_id: field("toolCallId").unwrap_or_default().to_owned(),
                    name: name.into(),
                    state: ToolState::Running,
                });
            }
            "subagent" => {
                if !self.tasks.apply(&event["progress"]) {
                    return;
                }
            }
            "tool_result" => {
                let failed = event.get("isError").and_then(Value::as_bool) == Some(true);
                let call_id = field("toolCallId").unwrap_or_default();
                if let Some(pill) = self
                    .tools
                    .iter_mut()
                    .rev()
                    .find(|pill| pill.call_id == call_id && pill.state == ToolState::Running)
                {
                    if pill.name == "update_plan" && !failed {
                        self.details.set_plan(&event["result"]);
                    }
                    if pill.name == "spawn_agent" && !failed {
                        self.tasks.label(&event["result"], &pill.purpose);
                    }
                    if matches!(
                        pill.name.as_str(),
                        "bash" | "process_output" | "process_stop"
                    ) && let Some(body) = event["result"].as_str()
                        && let Ok(value) = serde_json::from_str::<Value>(body)
                        && value["processId"]
                            .as_str()
                            .is_some_and(|id| id.starts_with("proc_"))
                    {
                        pill.purpose = match value["status"].as_str() {
                            Some("running") if pill.name == "bash" => "已转入后台",
                            Some("running") => "后台运行中",
                            Some("stopping") => "正在停止后台进程",
                            Some("stopped") => "后台进程已停止",
                            Some("failed") => "后台执行失败",
                            Some("timed_out") => "后台执行超时",
                            Some("completed") => "后台执行完成",
                            _ => "查看后台进程",
                        }
                        .into();
                    }
                    pill.state = if failed {
                        ToolState::Failed
                    } else {
                        ToolState::Completed
                    };
                }
            }
            "run_completed" => {
                self.settle_tail();
                if self.text.is_empty()
                    && let Some(summary) = field("resultSummary")
                {
                    self.text = summary.to_owned();
                }
                self.phase = Phase::Completed;
            }
            "run_failed" => {
                self.settle_tail();
                self.details.stopped = matches!(field("code"), Some("aborted" | "cancelled"));
                let notice = failure_notice(field("code"), field("error").unwrap_or_default());
                // A cut-off answer may end inside a code fence, which would swallow the notice.
                if inside_fence(&self.text, self.text.len()) {
                    self.text.push_str("\n```");
                }
                if !self.text.is_empty() {
                    self.text.push_str("\n\n");
                }
                self.text.push_str(&notice);
                // Nothing runs after a failure; a leftover spinner would claim otherwise.
                for pill in &mut self.tools {
                    if pill.state == ToolState::Running {
                        pill.state = ToolState::Failed;
                    }
                }
                self.phase = Phase::Failed;
            }
            "run_merged" | "run_dropped" => {
                self.tail.clear();
                if self.card_id.is_some() {
                    self.phase = Phase::Completed;
                    self.details.stopped = field("type") == Some("run_dropped");
                    self.text = if field("type") == Some("run_merged") {
                        "已合并到当前执行。"
                    } else {
                        "本次执行已取消。"
                    }
                    .into();
                } else {
                    self.phase = Phase::Silent;
                }
            }
            _ => return,
        }
        self.dirty = true;
    }

    /// Streamed text that never got its durable event still belongs to the card at the end.
    fn settle_tail(&mut self) {
        if self.tail.is_empty() {
            return;
        }
        if !self.text.is_empty() {
            self.text.push_str("\n\n");
        }
        self.text.push_str(&self.tail);
        self.tail.clear();
    }
}

/// The blockquote line a failed run ends with.
fn failure_notice(code: Option<&str>, error: &str) -> String {
    match code {
        Some("summary_failed")=>"> 摘要生成失败，原上下文已保留。请稍后重试。".into(),
        Some("compaction_failed")=>"> 未能完成摘要或保存压缩结果，请稍后再试。".into(),
        Some("input_too_large") => "> 消息超出可用上下文，请拆分发送或改发文件。".to_owned(),
        Some("configuration_too_large" | "dispatch_too_large") => {
            "> 派发内容超限，请管理员检查模型和工具配置。".to_owned()
        }
        Some("aborted") => "> ⏹ 已停止".to_owned(),
        Some("session_changed") => "> ⚠️ 任务失败：会话已被重置或换绑，本次执行已中断。".to_owned(),
        Some("worker_lost") => "> ⚠️ 任务失败：Worker 进程已丢失本次任务。已保留可用的工作记录，请先核实未确认的操作，再发消息继续。".to_owned(),
        Some("lease_lost") => {
            "> ⚠️ 任务失败：Worker 连接中断，本次执行已终止。已发生的外部操作可能仍需核实。"
                .to_owned()
        }
        Some("interrupted") => "> ⚠️ 任务失败：本次执行已中断。".to_owned(),
        Some("cancelled") => "> ⚠️ 任务失败：任务已取消。".to_owned(),
        Some("timeout") => {
            "> ⚠️ 已到本次任务时限，执行已停止。请先核实已发生的操作，再继续未完成的部分。"
                .to_owned()
        }
        Some("model_first_packet_timeout") => "> ⚠️ 等待模型首次响应超时，请稍后重试。".to_owned(),
        Some("model_stream_idle") => {
            "> ⚠️ 模型响应停滞，内容可能不完整。请核实进度后继续。".to_owned()
        }
        Some("context_exhausted") => {
            "> ⚠️ 当前上下文已满。请缩小附件、拆分任务或新开会话。".to_owned()
        }
        Some("output_limit") => "> ⚠️ 达到模型输出上限，请分段继续。".to_owned(),
        Some("agent_context" | "journal" | "workspace" | "transcript" | "prompt") => {
            "> ⚠️ 无法准备本次任务，请联系管理员检查运行记录。".to_owned()
        }
        Some("model_error" | "error") => format!("> ⚠️ 任务失败：{}", model_failure_text(error)),
        Some("permission") => "> ⚠️ 授权已变更，请重新提问。".to_owned(),
        _ => "> ⚠️ 任务失败，请联系管理员检查运行记录。".to_owned(),
    }
}

/// What the card shows for a model error: summarized, never echoed raw.
fn model_failure_text(error: &str) -> &'static str {
    let lower = error.to_lowercase();
    if has_status(error, |status| status == 401 || status == 403)
        || lower.contains("unauthorized")
        || lower.contains("unauthorised")
        || lower.contains("invalid api key")
        || lower.contains("invalid_api_key")
    {
        "模型调用被拒绝（认证失败），请联系管理员检查模型配置。"
    } else if has_status(error, |status| status == 429)
        || lower.contains("rate limit")
        || lower.contains("rate-limit")
        || lower.contains("ratelimit")
        || lower.contains("quota")
    {
        "模型请求过于频繁或额度不足，请稍后再试。"
    } else if has_status(error, |status| (500..600).contains(&status)) {
        "模型服务暂时不可用，请稍后再试。"
    } else {
        MODEL_FAILED
    }
}

/// Whether the text holds a standalone three-digit number the predicate accepts.
fn has_status(text: &str, accepts: impl Fn(u32) -> bool) -> bool {
    text.split(|c: char| !c.is_ascii_digit())
        .any(|run| run.len() == 3 && run.parse().is_ok_and(&accepts))
}

// Format headings before pagination so escaping and extra emphasis marks count toward the
// card budget. Keep the canonical message, links, lists and fenced source as delivered.
fn chat_markdown(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut fenced = false;
    for line in raw.split_inclusive('\n') {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
        }
        if !fenced {
            let stripped = line.trim_start_matches('#');
            if (1..=6).contains(&(line.len() - stripped.len()))
                && let Some(title) = stripped.strip_prefix(' ')
                && !title.trim().is_empty()
                && !title.contains("**")
            {
                out.push_str("**");
                out.push_str(title.trim_end_matches('\n'));
                out.push_str("**");
                if title.ends_with('\n') {
                    out.push('\n');
                }
                continue;
            }
        }
        out.push_str(line);
    }
    out
}

/// The card that spawns a thread: shown until the first run streams into it.
pub fn processing_card() -> String {
    json!({
        "schema": "2.0",
        "config": { "streaming_mode": true, "update_multi": true },
        "body": { "elements": [
            caption(PROCESSING_TEXT)
        ]},
    })
    .to_string()
}

/// The page of `text` that starts at `offset`, where it ends, and whether more pages follow.
pub struct Page {
    pub content: String,
    pub end: usize,
    pub continues: bool,
}

/// Cuts the page at `offset`: as much text as fits next to the `fixed` bytes of the rest of the
/// card, ending at a line break when one is near. A code fence cut by the boundary is closed
/// here and reopened on the next page.
pub fn page_of(text: &str, offset: usize, fixed: usize) -> Page {
    let end = page_end(
        text,
        offset,
        CARD_BYTES.saturating_sub(fixed).max(MIN_PAGE_BYTES),
    );
    let reopen = if inside_fence(text, offset) {
        "```\n"
    } else {
        ""
    };
    let continues = end < text.len();
    let close = if continues && inside_fence(text, end) {
        "\n```"
    } else {
        ""
    };
    Page {
        content: format!("{reopen}{}{close}", &text[offset..end]),
        end,
        continues,
    }
}

/// The bytes of the card around its page text, measured with the largest page furniture.
pub fn fixed_bytes(state: &CardState) -> usize {
    let empty = Page {
        content: String::new(),
        end: 0,
        continues: true,
    };
    let mut last = empty;
    last.continues = false;
    render(state, &last, Phase::Streaming)
        .len()
        .max(render(state, &last, Phase::Completed).len())
        + 128
}

/// Where a page starting at `offset` ends: its text takes at most `budget` bytes once escaped
/// into the card's JSON.
fn page_end(text: &str, offset: usize, budget: usize) -> usize {
    let mut used = 0;
    let mut limit = text.len();
    for (index, c) in text[offset..].char_indices() {
        used += escaped_len(c);
        if used > budget {
            limit = offset + index;
            break;
        }
    }
    if limit == text.len() {
        return limit;
    }
    match text[..limit].rfind('\n') {
        Some(line_break) if line_break > offset + (limit - offset) / 2 => line_break + 1,
        _ => limit,
    }
}

fn escaped_len(c: char) -> usize {
    match c {
        '"' | '\\' | '\n' | '\r' | '\t' => 2,
        c if c.is_control() => 6,
        c => c.len_utf8(),
    }
}

/// The text with every opening code fence stripped of its language. The platform caps the
/// syntax tokens of highlighted code (about 550 lines of ordinary code) whatever the byte size;
/// an unhighlighted block is only bound by the size of the card.
fn strip_fence_languages(text: &str) -> String {
    let mut inside = false;
    let mut out = String::with_capacity(text.len());
    for (index, line) in text.split('\n').enumerate() {
        if index > 0 {
            out.push('\n');
        }
        if line.trim_start().starts_with("```") {
            if !inside {
                let indent = &line[..line.len() - line.trim_start().len()];
                out.push_str(indent);
                out.push_str("```");
            } else {
                out.push_str(line);
            }
            inside = !inside;
        } else {
            out.push_str(line);
        }
    }
    out
}

fn inside_fence(text: &str, position: usize) -> bool {
    text[..position]
        .lines()
        .filter(|line| line.trim_start().starts_with("```"))
        .count()
        % 2
        == 1
}

/// Only the current streaming page carries progress and Stop.
pub fn render(state: &CardState, page: &Page, phase: Phase) -> String {
    let streaming = phase == Phase::Streaming;
    let mut elements: Vec<Value> = Vec::new();
    if streaming {
        if !state.details.waiting {
            elements.push(status_row(
                state.progress.as_deref().unwrap_or(PROCESSING_TEXT),
                &state.run_id,
            ));
        } else if let Some(progress) = &state.progress {
            elements.push(caption(progress));
        }
        let mut activity = Vec::new();
        if let Some(plan) = &state.details.plan {
            activity.push(plan.clone());
        }
        if let Some(panel) = state.tasks.panel() {
            activity.push(panel);
        }
        activity.extend(progress::tool_lines(&state.tools));
        if !activity.is_empty() {
            elements.push(caption(&activity.join("\n")));
        }
    }
    if !page.content.is_empty() {
        let content = if state.plain_code {
            strip_fence_languages(&page.content)
        } else {
            page.content.clone()
        };
        elements.push(json!({ "tag": "markdown", "element_id": "md", "content": content }));
    }
    if page.continues {
        elements.push(caption("↓ 内容较长，后续见下一张卡片"));
    }
    if state.offer_share && !page.continues && phase == Phase::Completed {
        let mut share = Button::Primary.callback(
            "包含我的私聊并在此回答",
            json!({"action":"share_private", "runId":state.run_id}),
        );
        share["name"] = json!("share_private");
        elements.push(share);
    }
    if !streaming && !page.continues && !state.offer_share && !state.details.minimal {
        elements.push(details::panel(state, phase));
    }
    json!({
        "schema": "2.0",
        "config": {
            "streaming_mode": streaming,
            "streaming_config": { "print_strategy": "fast" },
            "update_multi": true,
        },
        "body": { "vertical_spacing": "8px", "elements": elements },
    })
    .to_string()
}

/// The text a run with nothing to show settles its card with.
pub fn no_output_text() -> &'static str {
    NO_OUTPUT_TEXT
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assistant_messages_join_with_a_blank_line_and_replace_streamed_text() {
        let mut state = CardState::new("r1");
        state.push_live_text("par");
        assert_eq!(state.shown_text(), "par");
        state.apply(1, &json!({ "type": "assistant_text", "content": "first" }));
        assert_eq!(state.shown_text(), "first");
        state.push_live_text("sec");
        assert_eq!(state.shown_text(), "first\n\nsec");
        state.apply(2, &json!({ "type": "assistant_text", "content": "second" }));
        assert_eq!(state.shown_text(), "first\n\nsecond");
    }

    #[test]
    fn folded_events_are_not_applied_twice() {
        let mut state = CardState::new("r1");
        let event = json!({ "type": "assistant_text", "content": "x" });
        state.apply(1, &event);
        state.apply(1, &event);
        assert_eq!(state.text, "x");
    }

    #[test]
    fn tools_follow_their_calls_and_a_failure_ends_running_ones() {
        let mut state = CardState::new("r1");
        state.apply(
            1,
            &json!({ "type": "tool_call", "toolCallId": "a", "toolName": "bash" }),
        );
        state.apply(
            2,
            &json!({ "type": "tool_call", "toolCallId": "b", "toolName": "read" }),
        );
        state.apply(
            3,
            &json!({ "type": "tool_result", "toolCallId": "a", "isError": false }),
        );
        assert_eq!(state.tools[0].state, ToolState::Completed);
        state.apply(
            4,
            &json!({ "type": "run_failed", "error": "boom", "code": "worker_lost" }),
        );
        assert_eq!(state.tools[1].state, ToolState::Failed);
        assert_eq!(state.phase, Phase::Failed);
        assert!(state.text.contains("请先核实未确认的操作"));
    }

    #[test]
    fn a_failure_notice_closes_a_fence_the_answer_was_cut_in() {
        let mut state = CardState::new("r1");
        state.apply(
            1,
            &json!({ "type": "assistant_text", "content": "```py\nx = 1" }),
        );
        state.apply(2, &json!({ "type": "run_failed", "code": "aborted" }));
        assert_eq!(state.text, "```py\nx = 1\n```\n\n> ⏹ 已停止");
    }

    #[test]
    fn an_aborted_run_keeps_its_text_and_says_so() {
        let mut state = CardState::new("r1");
        state.push_live_text("half an ans");
        state.apply(
            1,
            &json!({ "type": "run_failed", "error": "x", "code": "aborted" }),
        );
        assert_eq!(state.text, "half an ans\n\n> ⏹ 已停止");
        assert!(state.tail.is_empty());
    }

    #[test]
    fn model_errors_are_summarized_not_echoed() {
        let mut state = CardState::new("r1");
        state.apply(
            1,
            &json!({ "type": "run_failed", "code": "error", "error": "HTTP 429 secret-detail" }),
        );
        assert!(state.text.contains("频繁或额度不足"));
        assert!(!state.text.contains("secret-detail"));
    }

    #[test]
    fn unfamiliar_failure_codes_do_not_echo_internal_details() {
        for code in [Some("new_error"), None] {
            let mut state = CardState::new("r1");
            state.apply(
                1,
                &json!({"type":"run_failed","code":code,"error":"internal detail"}),
            );
            assert!(state.text.contains("任务失败"));
            assert!(!state.text.contains("internal detail"));
        }
    }

    #[test]
    fn a_completed_run_without_text_shows_its_summary() {
        let mut state = CardState::new("r1");
        state.apply(
            1,
            &json!({ "type": "run_completed", "resultSummary": "done" }),
        );
        assert_eq!(state.text, "done");
        assert_eq!(state.phase, Phase::Completed);
    }

    #[test]
    fn a_merged_run_is_silent() {
        let mut state = CardState::new("r1");
        state.apply(1, &json!({ "type": "run_merged", "mergedIntoRunId": "r2" }));
        assert_eq!(state.phase, Phase::Silent);
    }

    #[test]
    fn long_text_pages_at_line_breaks_and_keeps_fences_balanced() {
        let line = "x".repeat(99);
        let body: String = (0..400).map(|_| format!("{line}\n")).collect();
        let text = format!("```rust\n{body}```\n");
        let first = page_of(&text, 0, 0);
        assert!(first.continues);
        assert!(first.content.ends_with("\n```"));
        assert!(first.end <= CARD_BYTES);
        let second = page_of(&text, first.end, 0);
        assert!(second.content.starts_with("```\n"));
        assert!(!second.continues);
        assert_eq!(second.end, text.len());
    }

    #[test]
    fn plain_code_drops_fence_languages_and_keeps_the_rest() {
        assert_eq!(
            strip_fence_languages("a\n```python\nx = 1\n```\nb\n  ```rust\ny\n  ```"),
            "a\n```\nx = 1\n```\nb\n  ```\ny\n  ```"
        );
    }

    #[test]
    fn paging_never_cuts_inside_a_character() {
        let text = "汉".repeat(20_000);
        let first = page_of(&text, 0, 0);
        assert!(text.is_char_boundary(first.end));
        assert!(first.continues);
    }

    #[test]
    fn a_rendered_page_stays_under_the_platform_limit() {
        // Escapes (newlines, quotes) and progress both eat into the card's bytes.
        let mut state = CardState::new("r1");
        state.update_progress(RunStatus::Running, 30_000);
        let text: String = (0..3000)
            .map(|n| format!("line {n}: \"quoted\"\n"))
            .collect();
        let mut offset = 0;
        let mut pages = 0;
        loop {
            let page = page_of(&text, offset, fixed_bytes(&state));
            assert!(render(&state, &page, Phase::Completed).len() < 30_000);
            pages += 1;
            if !page.continues {
                break;
            }
            offset = page.end;
            state.part += 1;
        }
        assert!(pages > 2);
    }

    #[test]
    fn a_run_with_only_a_tool_in_flight_is_not_blank() {
        let mut state = CardState::new("r1");
        assert!(state.is_blank());
        state.apply(
            1,
            &json!({ "type": "tool_call", "toolCallId": "a", "toolName": "bash" }),
        );
        assert!(!state.is_blank());
    }

    #[test]
    fn a_streaming_card_has_the_stop_button_and_a_settled_one_does_not() {
        let mut state = CardState::new("r1");
        state.text = "hi".into();
        let page = page_of(&state.text, 0, 0);
        let streaming: Value =
            serde_json::from_str(&render(&state, &page, Phase::Streaming)).expect("json");
        let elements = &streaming["body"]["elements"];
        let columns = &elements[0]["columns"];
        assert_eq!(columns[0]["elements"][0]["text"]["text_size"], "notation");
        assert_eq!(columns[1]["width"], "auto");
        let stop = &columns[1]["elements"][0];
        assert_eq!(stop["size"], "tiny");
        assert_eq!(stop["type"], "danger");
        assert_eq!(
            stop["behaviors"][0]["value"],
            json!({"action":"abort_run","runId":"r1"})
        );
        assert_eq!(elements[1]["element_id"], "md");
        assert_eq!(elements[1]["content"], "hi");
        assert_eq!(streaming["config"]["streaming_mode"], true);
        let done: Value =
            serde_json::from_str(&render(&state, &page, Phase::Completed)).expect("json");
        assert!(
            done["body"]["elements"]
                .as_array()
                .expect("els")
                .iter()
                .all(|e| e["tag"] != "button")
        );
        assert_eq!(done["config"]["streaming_mode"], false);
        assert!(!done.to_string().contains("abort_run"));
        state.details.waiting = true;
        state.update_progress(RunStatus::Queued, 10000);
        let waiting = render(&state, &page, Phase::Streaming);
        assert!(waiting.contains("排队中") && !waiting.contains("abort_run"));
        assert!(!processing_card().contains("abort_run"));
    }

    #[test]
    fn progress_precedes_output_is_throttled_and_clears_on_stop() {
        let mut card = CardState::new("r1");
        card.update_progress(RunStatus::Queued, 2000);
        let page = page_of("", 0, 0);
        let first = render(&card, &page, Phase::Streaming);
        assert!(first.contains("排队中") && first.contains("abort_run"));
        card.update_progress(RunStatus::Dispatched, 3000);
        assert!(render(&card, &page, Phase::Streaming).contains("已派发"));
        card.generating = true;
        card.update_progress(RunStatus::Running, 10_100);
        card.dirty = false;
        card.update_progress(RunStatus::Running, 19_900);
        assert!(!card.dirty);
        assert!(render(&card, &page, Phase::Streaming).contains("思考中 · 10 秒"));
        card.apply(
            1,
            &json!({"type":"tool_call","toolCallId":"one","toolName":"read"}),
        );
        card.update_progress(RunStatus::Running, 20_000);
        assert!(render(&card, &page, Phase::Streaming).contains("正在使用工具"));
        card.apply(2, &json!({"type":"run_failed","code":"aborted"}));
        let end = render(&card, &page_of(&card.text, 0, 0), card.phase);
        assert!(
            end.contains("已停止") && !end.contains("abort_run") && !end.contains("正在使用工具")
        );
    }

    #[test]
    fn a_visible_queue_card_must_settle_even_when_dropped() {
        let mut card = CardState::new("r1");
        card.card_id = Some("card".into());
        card.apply(1, &json!({"type":"run_dropped"}));
        assert_eq!(card.phase, Phase::Completed);
        assert!(!card.text.is_empty());
    }

    #[test]
    fn progress_groups_safe_labels_and_replays_child_outcomes() {
        assert_eq!(progress::purpose("bash", Some("private-link")), "执行命令");
        assert_eq!(progress::purpose("spawn_agent", None), "子任务");
        let schema = meepo_protocol::tool::Activity::parameter();
        let choices = schema
            .get("enum")
            .and_then(Value::as_array)
            .expect("activity choices");
        assert!(choices.iter().any(|v| v == "inspect_changes"));
        for choice in choices {
            assert_eq!(
                progress::purpose("bash", choice.as_str()) == "执行命令",
                choice == "other"
            );
        }
        let mut c = CardState::new("run");
        for seq in 1..=4 {
            let id = seq.to_string();
            c.apply(seq*2,&json!({"type":"tool_call","toolCallId":id,"toolName":"bash","args":{"command":"private-command","activity":"inspect_changes","description":"[private-link](secret)"}}));
            c.apply(seq*2+1,&json!({"type":"tool_result","toolCallId":id,"isError":false,"result":"private-result"}));
        }
        c.apply(10,&json!({"type":"tool_call","toolCallId":"s","toolName":"spawn_agent","args":{"activity":"inspect_database","task":"private-task"}}));
        c.apply(
            11,
            &json!({"type":"subagent","progress":{"agentId":"a","state":"running"}}),
        );
        c.apply(12,&json!({"type":"tool_result","toolCallId":"s","isError":false,"result":json!({"agentId":"a"}).to_string()}));
        c.apply(
            13,
            &json!({"type":"tool_call","toolCallId":"w","toolName":"wait_agent"}),
        );
        c.update_progress(RunStatus::Running, 30100);
        let page = page_of("", 0, 0);
        let running = render(&c, &page, Phase::Streaming);
        assert!(running.contains("等待子任务") && running.contains("已返回 · 核对变更 × 4"));
        assert!(running.contains("核对数据库逻辑") && running.contains("0/1"));
        for s in ["private", "secret", "wait_agent", "spawn_agent", "bash"] {
            assert!(!running.contains(s));
        }
        let mut c: CardState =
            serde_json::from_value(serde_json::to_value(c).expect("save")).expect("load");
        c.dirty = false;
        c.apply(
            14,
            &json!({"type":"subagent","progress":{"agentId":"a","state":"usage"}}),
        );
        assert!(!c.dirty);
        c.apply(15,&json!({"type":"subagent","progress":{"agentId":"a","state":"completed","outcome":"blocked"}}));
        c.update_progress(RunStatus::Running, 31000);
        let blocked = render(&c, &page, Phase::Streaming);
        assert!(
            blocked.contains("受阻") && blocked.contains("1/1") && blocked.contains("整理结果")
        );
        c.apply(
            16,
            &json!({"type":"run_completed","resultSummary":"answer"}),
        );
        let done = render(&c, &page_of(&c.text, 0, 0), c.phase);
        assert!(done.contains("answer"));
        assert!(
            done.contains("受阻") && done.contains("核对") && done.contains("collapsible_panel")
        );
        for s in ["abort_run", "private", "secret"] {
            assert!(!done.contains(s));
        }
    }

    #[test]
    fn final_details_replay_only_public_progress_and_the_latest_main_measurement() {
        let mut c = CardState::new("test");
        c.details.model = display_model("internal/example");
        for (n,e) in [
            json!({"type":"run_metric","activity":"model","measurement":{"input":900,"window":1000}}),
            json!({"type":"run_metric","activity":"model","measurement":{"input":100,"cacheRead":100,"cacheWrite":50,"output":50,"window":1000}}),
            json!({"type":"subagent","progress":{"agentId":"a","state":"usage","measurement":{"input":9000}}}),
            json!({"type":"tool_call","toolName":"update_plan","toolCallId":"p","args":{"private":"secret"}}),
            json!({"type":"tool_result","toolCallId":"p","result":json!({"steps":[{"title":"Review","status":"waiting","reason":"Approval"}]}).to_string()}),
            json!({"type":"tool_call","toolName":"update_plan","toolCallId":"q"}),
            json!({"type":"tool_result","toolCallId":"q","isError":true,"result":"secret"}),
            json!({"type":"run_failed","code":"aborted"}),
        ].into_iter().enumerate(){c.apply(n as u64+1,&e); c.apply(n as u64+1,&e);}
        let doc = render(&c, &page_of(&c.text, 0, 0), c.phase);
        for key in [
            "计划 0/1",
            "Approval",
            "example",
            "300/1.0k (30.0%)",
            "已停止",
            r#""expanded":false"#,
        ] {
            assert!(doc.contains(key), "{key}");
        }
        for key in ["internal", "secret", "update_plan", "abort_run"] {
            assert!(!doc.contains(key));
        }
    }

    #[test]
    fn format_headings_without_changing_fences_links_or_the_transcript() {
        let mut card = CardState::new("run");
        let raw = "## Summary\n\n[link](https://example.org)\n```sh\n# keep\n```\n### Detail";
        card.text = raw.into();
        assert_eq!(
            card.shown_text(),
            "**Summary**\n\n[link](https://example.org)\n```sh\n# keep\n```\n**Detail**"
        );
        assert_eq!(card.text, raw);
    }
}
