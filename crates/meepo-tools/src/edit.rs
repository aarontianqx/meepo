//! The `edit` tool: exact-text replacements in one file, all matched against the original.

use async_trait::async_trait;
use meepo_agent::{Tool, ToolOutput, ToolSpec};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio_util::sync::CancellationToken;

use crate::call::{Outcome, into_output, io_code, io_failure, parse_args};
use crate::file_lock::FileLocks;
use crate::text_edit::{Edit, apply_edits, apply_replacements_to_original, normalize_to_lf};
use crate::workspace::Workspace;

const BOM: char = '\u{FEFF}';

/// Edits files in place.
pub struct EditTool {
    workspace: Workspace,
    locks: FileLocks,
}

impl EditTool {
    pub(crate) fn new(workspace: Workspace, locks: FileLocks) -> Self {
        Self { workspace, locks }
    }
}

#[derive(Deserialize)]
struct Args {
    path: String,
    edits: Vec<Edit>,
}

#[async_trait]
impl Tool for EditTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "edit".to_owned(),
            description: "Edit a single file using exact text replacement. Every edits[].oldText must match a unique, non-overlapping region of the original file. If two changes affect the same block or nearby lines, merge them into one edit instead of emitting overlapping edits. Do not include large unchanged regions just to connect distant changes.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "Path to the file to edit (relative or absolute)"},
                    "edits": {
                        "type": "array",
                        "description": "One or more targeted replacements. Each edit is matched against the original file, not incrementally. Do not include overlapping or nested edits. If two changes touch the same block or nearby lines, merge them into one edit instead.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "oldText": {"type": "string", "description": "Exact text for one targeted replacement. It must be unique in the original file and must not overlap with any other edits[].oldText in the same call."},
                                "newText": {"type": "string", "description": "Replacement text for this targeted edit."},
                            },
                            "required": ["oldText", "newText"],
                        },
                    },
                },
                "required": ["path", "edits"],
            }),
        }
    }

    async fn call(&self, _call_id: &str, args: Value, cancel: CancellationToken) -> ToolOutput {
        into_output(self.edit(args, cancel).await)
    }
}

impl EditTool {
    async fn edit(&self, args: Value, cancel: CancellationToken) -> Outcome {
        let Args { path, edits } = parse_args(repair_arguments(args))?;
        if edits.is_empty() {
            return Err(
                "Edit tool input is invalid. edits must contain at least one replacement."
                    .to_owned(),
            );
        }
        let absolute = self.workspace.resolve(&path);
        let _guard = self.locks.lock(&absolute).await;
        let aborted = || Err("Operation aborted".to_owned());
        if cancel.is_cancelled() {
            return aborted();
        }

        // The file must exist and be readable and writable.
        let opened = tokio::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&absolute)
            .await;
        if let Err(error) = opened {
            return Err(format!(
                "Could not edit file: {path}. Error code: {}.",
                io_code(&error)
            ));
        }
        let bytes = tokio::fs::read(&absolute)
            .await
            .map_err(|error| io_failure(&error, "read", &absolute))?;
        if cancel.is_cancelled() {
            return aborted();
        }
        let raw = String::from_utf8_lossy(&bytes);

        // A BOM is invisible to the model, so it never appears in oldText.
        let (bom, content) = match raw.strip_prefix(BOM) {
            Some(rest) => ("\u{FEFF}", rest),
            None => ("", &raw[..]),
        };
        let normalized = normalize_to_lf(content);
        let applied = apply_edits(&normalized, &edits, &path)?;
        // Untouched lines keep their line endings: splice into the original text. Without any CR
        // the normalized result is already final.
        let body = if content == normalized {
            applied.new_content
        } else {
            apply_replacements_to_original(content, &applied.replacements)
        };
        tokio::fs::write(&absolute, format!("{bom}{body}"))
            .await
            .map_err(|error| io_failure(&error, "open", &absolute))?;
        Ok(format!(
            "Successfully replaced {} block(s) in {path}.",
            edits.len()
        ))
    }
}

/// Models send the arguments in shapes the schema does not allow: `edits` as a JSON string, as a
/// single edit object, or the edit at the top level as `oldText`/`newText`.
fn repair_arguments(args: Value) -> Value {
    let Value::Object(mut args) = args else {
        return args;
    };
    if let Some(Value::String(text)) = args.get("edits")
        && let Ok(parsed) = serde_json::from_str::<Value>(text)
    {
        if parsed.is_array() {
            args.insert("edits".to_owned(), parsed);
        } else if is_edit(&parsed) {
            args.insert("edits".to_owned(), Value::Array(vec![parsed]));
        }
    } else if args.get("edits").is_some_and(is_edit)
        && let Some(single) = args.remove("edits")
    {
        args.insert("edits".to_owned(), Value::Array(vec![single]));
    }
    if let (Some(Value::String(old)), Some(Value::String(new))) =
        (args.get("oldText"), args.get("newText"))
    {
        let legacy = edit_object(old, new);
        args.remove("oldText");
        args.remove("newText");
        match args.get_mut("edits") {
            Some(Value::Array(edits)) => edits.push(legacy),
            _ => {
                args.insert("edits".to_owned(), Value::Array(vec![legacy]));
            }
        }
    }
    Value::Object(args)
}

fn is_edit(value: &Value) -> bool {
    value.as_object().is_some_and(|object| {
        object.get("oldText").is_some_and(Value::is_string)
            && object.get("newText").is_some_and(Value::is_string)
    })
}

fn edit_object(old: &str, new: &str) -> Value {
    let mut object = Map::new();
    object.insert("oldText".to_owned(), Value::String(old.to_owned()));
    object.insert("newText".to_owned(), Value::String(new.to_owned()));
    Value::Object(object)
}
