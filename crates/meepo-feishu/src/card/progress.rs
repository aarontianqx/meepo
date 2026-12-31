//! Project activity into a small public vocabulary. Model text, tool arguments and extension
//! names are untrusted and never become card markup.
use super::{Pill, ToolState};
use meepo_protocol::tool::Activity;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub(super) fn purpose(tool: &str, activity: Option<&str>) -> &'static str {
    match tool {
        "read" => return "阅读文件",
        "grep" | "find" | "ls" => return "查找文件和内容",
        "load_skill" | "read_instructions" => return "查阅操作指引",
        "write" | "edit" => return "修改文件",
        "web_search" | "fetch_url" => return "查阅公开资料",
        "session_search" | "session_list" | "session_read" => return "检索会话",
        "download_attachment" => return "下载附件",
        "im_send" => return "发送消息",
        "ask_user_question" => return "请求确认",
        "schedule_followup" => return "安排后续提醒",
        "schedule_update" | "schedule_pause" | "schedule_resume" | "schedule_delete" => {
            return "管理定时任务";
        }
        "schedule_list" => return "查看定时任务",
        "create_background_task" => return "安排后台任务",
        "memory_list" | "memory_read" | "memory_search" => return "查阅共享记忆",
        "memory_write" | "memory_edit" | "memory_delete" => return "更新共享记忆",
        "process_list" => return "查看后台进程",
        "process_output" => return "读取后台输出",
        "process_stop" => return "停止后台进程",
        "bash" | "spawn_agent" => {}
        _ => return "调用工具",
    }
    let activity = activity.and_then(|s| serde_json::from_value::<Activity>(Value::from(s)).ok());
    match activity {
        Some(Activity::InspectChanges) => "核对变更",
        Some(Activity::CheckHistory) => "查阅历史记录",
        Some(Activity::CheckCi) => "检查流水线",
        Some(Activity::InspectDatabase) => "核对数据库逻辑",
        Some(Activity::InspectConcurrency) => "检查并发逻辑",
        Some(Activity::InspectApi) => "核对接口",
        Some(Activity::InspectTests) => "检查测试覆盖",
        Some(Activity::RunTests) => "运行测试",
        Some(Activity::Reproduce) => "复现问题",
        Some(Activity::CheckDependencies) => "检查依赖",
        Some(Activity::Lint) => "检查代码规范",
        Some(Activity::Build) => "构建项目",
        Some(Activity::ReadDocs) => "查阅文档",
        Some(Activity::CheckConfig) => "检查配置",
        Some(Activity::SearchFiles) => "查找文件和内容",
        Some(Activity::CheckEnvironment) => "检查环境",
        Some(Activity::PrepareWorkspace) => "准备工作目录",
        Some(Activity::Cleanup) => "清理临时文件",
        Some(Activity::Research) => "查阅公开资料",
        Some(Activity::AnalyzeData) => "分析数据",
        Some(Activity::VerifyEvidence) => "核对材料",
        Some(Activity::EditFiles) => "修改文件",
        Some(Activity::PrepareReport) => "整理报告",
        Some(Activity::Plan) => "制定方案",
        Some(Activity::Other) | None if tool == "bash" => "执行命令",
        Some(Activity::Other) | None => "子任务",
    }
}

fn coordination(name: &str) -> bool {
    name == "update_plan" || meepo_protocol::tool::COOPERATION.contains(&name)
}

pub(super) fn tool_lines(tools: &[Pill]) -> Vec<String> {
    let mut rows: Vec<(&str, ToolState, usize)> = Vec::new();
    for tool in tools.iter().filter(|t| !coordination(&t.name)) {
        if let Some((last, state, count)) = rows.last_mut()
            && *last == tool.purpose
            && *state == tool.state
        {
            *count += 1;
        } else {
            rows.push((&tool.purpose, tool.state, 1));
        }
    }
    // A long-running command should remain visible while parallel lookups finish.
    rows.sort_by_key(|(_, state, _)| *state == ToolState::Running);
    rows.into_iter()
        .rev()
        .take(3)
        .map(|(label, state, count)| {
            let mark = match state {
                ToolState::Running => "⏳",
                ToolState::Completed => "已返回 ·",
                ToolState::Failed => "⚠️",
            };
            let n = if count > 1 {
                format!(" × {count}")
            } else {
                String::new()
            };
            format!("{mark} {label}{n}")
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Child {
    id: String,
    purpose: String,
    state: String,
    finished: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Tasks(Vec<Child>);

impl Tasks {
    fn get(&mut self, id: &str) -> &mut Child {
        let index = self.0.iter().position(|c| c.id == id).unwrap_or_else(|| {
            self.0.push(Child {
                id: id.into(),
                purpose: "子任务".into(),
                state: "排队中".into(),
                finished: false,
            });
            self.0.len() - 1
        });
        &mut self.0[index]
    }

    pub fn label(&mut self, result: &Value, purpose: &str) {
        // A child's first event can precede the parent's spawn receipt.
        if let Some(json) = result
            .as_str()
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
            && let Some(id) = json["agentId"].as_str()
        {
            self.get(id).purpose = purpose.to_owned();
        }
    }

    pub fn apply(&mut self, progress: &Value) -> bool {
        let Some(id) = progress["agentId"].as_str() else {
            return false;
        };
        let (label, finished) = match progress["state"].as_str() {
            Some("queued") => ("排队中", false),
            Some("running") => ("进行中", false),
            Some("completed") => (
                match progress["outcome"].as_str() {
                    Some("blocked") => "受阻",
                    Some("partial") => "部分完成",
                    Some("done") => "已完成",
                    _ => "已返回",
                },
                true,
            ),
            Some("timeout") => ("已超时", true),
            Some("cancelled") => ("已停止", true),
            Some("failed") => ("执行失败", true),
            _ => return false,
        };
        let child = self.get(id);
        child.state = label.into();
        child.finished = finished;
        true
    }

    pub fn active(&self) -> bool {
        self.0.iter().any(|c| !c.finished)
    }

    pub fn panel(&self) -> Option<String> {
        if self.0.is_empty() {
            return None;
        }
        let total = self.0.len();
        let finished = self.0.iter().filter(|c| c.finished).count();
        let mut lines = vec![format!("子任务已结束 {finished}/{total}")];
        for (n, c) in self
            .0
            .iter()
            .enumerate()
            .filter(|(_, c)| !c.finished)
            .chain(self.0.iter().enumerate().rev().filter(|(_, c)| c.finished))
            .take(3)
        {
            lines.push(format!("{} · {} · {}", n + 1, c.purpose, c.state));
        }
        Some(lines.join("\n"))
    }
}

pub(super) fn summary(tools: &[Pill]) -> Vec<String> {
    let mut counts = std::collections::BTreeMap::new();
    for t in tools.iter().filter(|t| !coordination(&t.name)) {
        let (done, failed) = counts.entry(&t.purpose).or_insert((0, 0));
        if t.state == ToolState::Completed {
            *done += 1
        } else {
            *failed += 1
        }
    }
    counts
        .into_iter()
        .map(|(label, (done, failed))| {
            if failed > 0 {
                format!("{label} · 已返回 {done} · 失败或中断 {failed}")
            } else {
                format!("{label} · 已返回 {done}")
            }
        })
        .collect()
}
