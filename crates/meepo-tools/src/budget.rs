//! The output budget guard: a tool result that is too large for the model's context goes to a
//! file, and the model gets a preview and the path.

use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use meepo_agent::{Tool, ToolOutput, ToolSpec};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::output_tail::ARTIFACT_DIR;
use crate::truncate::{head_within, tail_within};

/// Results up to this size reach the model intact.
pub(crate) const PASS_THROUGH_BYTES: usize = 64 * 1024;

/// Head plus tail of a result that did not fit.
const PREVIEW_BYTES: usize = 8_000;

/// Wraps a tool so that no result it returns exceeds the budget.
pub struct Budgeted {
    inner: Arc<dyn Tool>,
    task_dir: std::path::PathBuf,
}

impl Budgeted {
    pub fn new(inner: Arc<dyn Tool>, task_dir: &Path) -> Self {
        Self {
            inner,
            task_dir: task_dir.to_path_buf(),
        }
    }
}

#[async_trait]
impl Tool for Budgeted {
    fn spec(&self) -> ToolSpec {
        self.inner.spec()
    }

    async fn call(&self, call_id: &str, args: Value, cancel: CancellationToken) -> ToolOutput {
        let output = self.inner.call(call_id, args, cancel).await;
        if output.text.len() <= PASS_THROUGH_BYTES {
            return output;
        }
        let saved = save(&self.task_dir, &output);
        ToolOutput {
            public_bytes: None,
            text: preview(&output.text, saved),
            is_error: output.is_error,
            images: output.images,
        }
    }
}

/// Writes the whole result as JSON, readable only by the worker's user.
fn save(task_dir: &Path, output: &ToolOutput) -> Result<String, String> {
    let dir = task_dir.join(ARTIFACT_DIR);
    std::fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    let path = dir.join(format!("{}.json", Uuid::new_v4()));
    let body = json!({ "text": output.text, "isError": output.is_error });
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&path)
        .map_err(|error| error.to_string())?;
    file.write_all(body.to_string().as_bytes())
        .map_err(|error| error.to_string())?;
    Ok(path.display().to_string())
}

fn preview(text: &str, saved: Result<String, String>) -> String {
    let head = head_within(text, PREVIEW_BYTES / 2);
    let tail = tail_within(&text[head.len()..], PREVIEW_BYTES / 2);
    let omitted = text.len() - head.len() - tail.len();
    let location = match saved {
        Ok(path) => format!("Full result: {path}"),
        Err(error) => format!("The full result could not be saved: {error}"),
    };
    format!(
        "[Tool result is {} bytes, over the {PASS_THROUGH_BYTES} byte limit. {location}]\n{head}\n[... {omitted} bytes omitted ...]\n{tail}",
        text.len()
    )
}
