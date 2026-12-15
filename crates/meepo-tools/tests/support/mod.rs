//! A task directory with the local tools, called by name.
#![allow(dead_code)] // each test file uses a different subset
#![allow(clippy::unwrap_used, clippy::expect_used)] // test support, not a #[test] item

use std::sync::Arc;

use meepo_agent::{Tool, ToolOutput};
use meepo_tools::{InstructionLedger, InstructionLimits, Workspace, local_tools};
use serde_json::Value;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

pub struct Fixture {
    pub dir: TempDir,
    tools: Vec<Arc<dyn Tool>>,
    pub ledger: Arc<InstructionLedger>,
}

impl Fixture {
    pub fn new() -> Fixture {
        Fixture::with_env(Vec::new())
    }

    pub fn with_env(env: Vec<(String, String)>) -> Fixture {
        Fixture::build(env, InstructionLimits::default(), true)
    }

    pub fn with_limits(limits: InstructionLimits) -> Fixture {
        Fixture::build(Vec::new(), limits, true)
    }

    /// Tools for a model that cannot look at images.
    pub fn without_image_input() -> Fixture {
        Fixture::build(Vec::new(), InstructionLimits::default(), false)
    }

    fn build(env: Vec<(String, String)>, limits: InstructionLimits, image_input: bool) -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        // The temp dir may sit behind a symlink (/var -> /private/var on macOS).
        let root = dir.path().canonicalize().unwrap();
        let ledger = InstructionLedger::new(limits);
        let tools = local_tools(&Workspace::new(root), env, &ledger, image_input);
        Fixture { dir, tools, ledger }
    }

    pub fn root(&self) -> std::path::PathBuf {
        self.dir.path().canonicalize().unwrap()
    }

    pub fn tool(&self, name: &str) -> Arc<dyn Tool> {
        self.tools
            .iter()
            .find(|tool| tool.spec().name == name)
            .unwrap()
            .clone()
    }

    pub async fn call(&self, name: &str, args: Value) -> ToolOutput {
        self.tool(name)
            .call("call-1", args, CancellationToken::new())
            .await
    }

    pub fn write_file(&self, name: &str, content: &str) {
        let path = self.root().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    pub fn read_file(&self, name: &str) -> String {
        std::fs::read_to_string(self.root().join(name)).unwrap()
    }
}
