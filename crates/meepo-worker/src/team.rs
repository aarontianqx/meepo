//! A session's local collaborators. Only executions live in a run. Idle history stays on disk.
mod execution;
mod operations;

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use meepo_agent::{
    Agent, AgentEvent, EventSink, ModelClient, ModelEvent, ModelRequest, Outcome, Pool, Tool,
    ToolOutput, ToolSpec, Usage,
};
use meepo_protocol::events::{CanonicalEvent, ChildActivity};
use meepo_tools::{InstructionLedger, InstructionLimits, SharedFiles, Workspace};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use uuid::Uuid;

use crate::run::RunHandle;
use crate::settings::Tuning;

type Tools = HashMap<String, Arc<dyn Tool>>;
type Result<T> = std::result::Result<T, String>;

pub(crate) struct Limited {
    pub channel: Arc<crate::run_channel::RunChannel>,
    pub inner: Arc<dyn ModelClient>,
    pub pool: Pool,
    pub owner: String,
    pub endpoint: String,
}
impl ModelClient for Limited {
    fn gate(&self) -> Option<&dyn meepo_agent::ExecutionGate> {
        Some(self.channel.as_ref())
    }
    fn identity(&self) -> String {
        format!(
            "{:x}",
            Sha256::digest(format!("{}\n{}", self.endpoint, self.inner.identity()))
        )
    }
    fn permits(&self) -> Option<(Pool, String)> {
        Some((self.pool.clone(), self.owner.clone()))
    }
    fn stream(&self, request: ModelRequest) -> mpsc::Receiver<ModelEvent> {
        self.inner.stream(request)
    }
}

pub(crate) struct Context {
    pub parent: Arc<RunHandle>,
    pub root: PathBuf,
    pub dir: PathBuf,
    pub files: SharedFiles,
    pub model: Arc<dyn ModelClient>,
    pub pool: Pool,
    pub window: u32,
    pub tuning: Tuning,
    pub image_input: bool,
    pub timezone: String,
    pub limits: InstructionLimits,
    pub prepared: meepo_protocol::prompt::PrepareResult,
    pub sources: crate::prompt::Sources,
    pub inherited: Tools,
}
#[derive(Clone, Copy, PartialEq, Serialize, Deserialize, Debug)]
#[serde(rename_all = "snake_case")]
enum Profile {
    General,
    Explore,
    Plan,
}
impl Profile {
    fn permits(self, name: &str) -> bool {
        self == Self::General
            || (self == Self::Explore && matches!(name, "web_search" | "fetch_url"))
    }
    fn name(self) -> &'static str {
        match self {
            Self::General => "general",
            Self::Explore => "explore",
            Self::Plan => "plan",
        }
    }
}

#[derive(Serialize, Deserialize, Clone)]
struct Answer {
    through: u64,
    status: String,
    summary: String,
    truncated: bool,
}
#[derive(Serialize, Deserialize)]
struct Record {
    id: String,
    profile: Profile,
    goal: String,
    scope: String,
    accepted: u64,
    answers: Vec<Answer>,
    closed: bool,
}
impl Record {
    fn through(&self) -> u64 {
        self.answers.last().map_or(0, |a| a.through)
    }
    fn finish(&mut self, through: u64, status: &str, text: &str) {
        if through <= self.through() {
            return;
        }
        let summary = clip(text, 6144);
        self.answers.push(Answer {
            through,
            status: status.into(),
            truncated: summary.len() < text.len(),
            summary,
        });
    }
    fn save(&self, root: &Path) -> Result<()> {
        let bytes = serde_json::to_vec(self).map_err(|e| e.to_string())?;
        let tmp = root.join(format!("{}.tmp", self.id));
        std::fs::write(&tmp, bytes)
            .and_then(|()| std::fs::rename(tmp, root.join(format!("{}.json", self.id))))
            .map_err(|e| e.to_string())
    }
}
struct Live {
    cancel: CancellationToken,
    started: Option<Instant>,
    enqueued: Instant,
    execution: String,
    pending: BTreeMap<u64, String>,
    sender: Option<mpsc::UnboundedSender<String>>,
}
struct Slot {
    data: Record,
    live: Option<Live>,
    error: Option<String>,
}
impl Slot {
    fn state(&self) -> &'static str {
        if self.data.closed {
            "closed"
        } else if self.error.is_some() {
            "unavailable"
        } else {
            match &self.live {
                Some(l) if l.started.is_some() => "running",
                Some(_) => "queued",
                None => "idle",
            }
        }
    }
    fn persist(&mut self, root: &Path) -> Result<()> {
        if let Err(e) = self.data.save(root) {
            self.error = Some(e.clone());
            if let Some(l) = &self.live {
                l.cancel.cancel()
            }
            return Err(e);
        }
        Ok(())
    }
}
fn clip(s: &str, max: usize) -> String {
    s[..s.floor_char_boundary(max.min(s.len()))].to_owned()
}

pub(crate) struct Team {
    ctx: Context,
    slots: Mutex<BTreeMap<String, Slot>>,
    changed: watch::Sender<u64>,
    tasks: TaskTracker,
    stop: CancellationToken,
    spent: Mutex<Usage>,
}

impl Team {
    pub fn open(ctx: Context) -> Result<Arc<Self>> {
        std::fs::create_dir_all(&ctx.root).map_err(|e| e.to_string())?;
        let mut slots = BTreeMap::new();
        for entry in std::fs::read_dir(&ctx.root).map_err(|e| e.to_string())? {
            let path = entry.map_err(|e| e.to_string())?.path();
            if path.extension().is_none_or(|e| e != "json") {
                continue;
            }
            let Some(id) = path
                .file_stem()
                .and_then(|s| s.to_str())
                .filter(|s| Uuid::parse_str(s).is_ok())
            else {
                continue;
            };
            let record = std::fs::read(&path)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Record>(&bytes).ok());
            let Some(mut data) = record.filter(|d| d.id == id && d.through() <= d.accepted) else {
                // One bad record must not make the parent or unrelated agents unavailable.
                let data = Record {
                    id: id.into(),
                    profile: Profile::General,
                    goal: String::new(),
                    scope: String::new(),
                    accepted: 0,
                    answers: vec![],
                    closed: false,
                };
                slots.insert(
                    id.into(),
                    Slot {
                        data,
                        live: None,
                        error: Some("Corrupt metadata".into()),
                    },
                );
                continue;
            };
            if !data.closed && data.through() < data.accepted {
                data.finish(
                    data.accepted,
                    "interrupted",
                    "Previous execution interrupted. Verify any effects before continuing.",
                );
                data.save(&ctx.root)?;
            }
            slots.insert(
                data.id.clone(),
                Slot {
                    data,
                    live: None,
                    error: None,
                },
            );
        }
        Ok(Arc::new(Self {
            stop: ctx.parent.cancel.child_token(),
            ctx,
            slots: Mutex::new(slots),
            changed: watch::channel(0).0,
            tasks: TaskTracker::new(),
            spent: Mutex::default(),
        }))
    }
    fn scope(&self, profile: Profile) -> String {
        let mut web: Vec<_> = self
            .ctx
            .inherited
            .values()
            .filter(|t| profile.permits(&t.spec().name))
            .map(|t| format!("{:?}", t.spec()))
            .collect();
        web.sort();
        format!(
            "{:x}",
            Sha256::digest(format!(
                "{}:{profile:?}:{web:?}:{}",
                self.ctx.model.identity(),
                self.ctx.image_input
            ))
        )
    }
    fn lock(&self) -> MutexGuard<'_, BTreeMap<String, Slot>> {
        self.slots.lock().unwrap_or_else(PoisonError::into_inner)
    }
    fn notify(&self) {
        self.changed.send_modify(|n| *n += 1)
    }
    fn journal(&self, id: &str) -> PathBuf {
        self.ctx.root.join(format!("{id}.jsonl"))
    }
    pub async fn drain(&self) -> Usage {
        self.stop.cancel();
        self.tasks.close();
        self.tasks.wait().await;
        *self.spent.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
