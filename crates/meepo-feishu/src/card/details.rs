//! Public projection of one Run. Only the latest main model measurement
//! describes the current context. Child and summary requests have their own.
use super::{CardState, Phase, progress};
use meepo_core::StepStatus;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Details {
    #[serde(default)]
    pub mail: bool,
    pub manual: bool,
    pub waiting: bool,
    pub model: Option<String>,
    pub elapsed: u64,
    pub queued: u64,
    pub plan: Option<String>,
    pub pages: Vec<String>,
    pub minimal: bool,
    #[serde(skip)]
    pub final_only: bool,
    pub stopped: bool,
    context: Option<String>,
    compactions: Vec<String>,
}

pub fn display_model(model: &str) -> Option<String> {
    let name = model.rsplit('/').next()?;
    (!model.contains("://")
        && !name.is_empty()
        && name.len() <= 48
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || "-_.".contains(c)))
    .then(|| name.into())
}

fn tokens(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.2}M", n as f64 / 1e6)
    } else if n >= 1000 {
        format!("{:.1}k", n as f64 / 1e3)
    } else {
        n.to_string()
    }
}
fn usage(n: u64, w: u64, estimated: bool) -> String {
    format!(
        "{}{}/{} ({:.1}%)",
        if estimated { "≈" } else { "" },
        tokens(n),
        tokens(w),
        n as f64 * 100. / w as f64
    )
}

impl Details {
    pub fn measure(&mut self, event: &Value) {
        let m = &event["measurement"];
        let Some(w) = m["window"].as_u64().filter(|w| *w > 0) else {
            return;
        };
        let estimate = m["estimated"].as_u64();
        match event["activity"].as_str() {
            Some("model") => {
                let input = ["input", "cacheRead", "cacheWrite"]
                    .iter()
                    .fold(0u64, |n, k| {
                        n.saturating_add(m[k].as_u64().unwrap_or_default())
                    });
                let output = m["output"].as_u64().unwrap_or_default();
                self.context = if input > 0 {
                    Some(usage(input.saturating_add(output), w, output == 0))
                } else {
                    estimate.map(|n| usage(n.saturating_add(output), w, true))
                };
            }
            Some("summary" | "context") => {
                if let (Some(before), Some(after)) = (estimate, m["after"].as_u64()) {
                    let end = usage(after, w, true);
                    let label = if event["activity"] == "context" {
                        "上下文"
                    } else if m["degraded"] == true {
                        "上下文整理（记录可能不完整）"
                    } else {
                        "上下文整理"
                    };
                    self.compactions
                        .push(format!("{label} · {} → {end}", usage(before, w, true)));
                    self.context = Some(end);
                }
            }
            _ => {}
        }
    }

    pub fn set_plan(&mut self, result: &Value) {
        let Some(plan) = result
            .as_str()
            .and_then(|s| serde_json::from_str::<meepo_core::TaskPlan>(s).ok())
            .filter(|p| p.valid())
        else {
            return;
        };
        let label = |s: &str| s.replace(['[', ']', '*', '~', '_'], " ");
        let mut lines = Vec::new();
        let mut done = 0;
        for step in plan.steps {
            let title = label(&step.title);
            let line = match step.status {
                StepStatus::Completed => {
                    done += 1;
                    format!("✓ {title}")
                }
                StepStatus::InProgress => format!("▶ {title}"),
                StepStatus::Pending => format!("○ {title}"),
                StepStatus::Waiting => format!(
                    "等待 · {title}（{}）",
                    label(step.reason.as_deref().unwrap_or_default())
                ),
            };
            lines.push(line);
        }
        self.plan = Some(format!("计划 {done}/{}\n{}", lines.len(), lines.join("\n")));
    }
}

pub(super) fn panel(card: &CardState, phase: Phase) -> Value {
    let d = &card.details;
    let status = if d.stopped {
        "已停止"
    } else if phase == Phase::Failed {
        "执行失败"
    } else {
        "执行结束"
    };
    let mut header = vec![status.to_string()];
    if d.mail {
        header.insert(0, "来自其他会话".to_owned());
    }
    if let Some(model) = &d.model {
        header.push(model.clone())
    }
    if let Some(context) = &d.context {
        header.push(context.clone())
    }
    let mut lines = vec![if d.elapsed == 0 {
        "耗时不足 1 秒".to_owned()
    } else {
        format!("耗时 {} 秒", d.elapsed)
    }];
    if d.queued > 0 {
        lines.push(format!("排队 {} 秒", d.queued));
    }
    if let Some(plan) = &d.plan {
        lines.push(plan.clone())
    }
    if let Some(children) = card.tasks.panel() {
        lines.push(children)
    }
    lines.extend(progress::summary(&card.tools));
    if d.compactions.len() > 6 {
        lines.push(format!("共整理 {} 次，最近 6 次", d.compactions.len()))
    }
    lines.extend(d.compactions.iter().rev().take(6).cloned());
    json!({"tag":"collapsible_panel","expanded":false,"header":{"title":{"tag":"plain_text","content":header.join(" · ")}},"elements":[{"tag":"markdown","content":lines.join("\n")}]})
}
