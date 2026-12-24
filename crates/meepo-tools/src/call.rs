//! What every tool shares: reading arguments and turning an outcome into a [`ToolOutput`].

use std::io::ErrorKind;
use std::path::Path;

use meepo_agent::ToolOutput;
use serde::de::DeserializeOwned;
use serde_json::Value;

/// A tool's outcome: the text for the model, or the message of a failed call.
pub(crate) type Outcome = Result<String, String>;

/// Reads the model's arguments; the error is what the model is told.
pub(crate) fn parse_args<T: DeserializeOwned>(args: Value) -> Result<T, String> {
    serde_json::from_value(args).map_err(|error| format!("Invalid arguments: {error}"))
}

/// Maps an outcome onto what the loop hands the model.
pub(crate) fn into_output(outcome: Outcome) -> ToolOutput {
    match outcome {
        Ok(text) => ToolOutput {
            public_bytes: None,
            text,
            is_error: false,
            images: vec![],
        },
        Err(text) => ToolOutput {
            public_bytes: None,
            text,
            is_error: true,
            images: vec![],
        },
    }
}

/// The text Node prints for a failed file system call, which models are used to reading.
pub(crate) fn io_failure(error: &std::io::Error, syscall: &str, path: &Path) -> String {
    let (code, what) = match error.kind() {
        ErrorKind::NotFound => ("ENOENT", "no such file or directory"),
        ErrorKind::PermissionDenied => ("EACCES", "permission denied"),
        ErrorKind::AlreadyExists => ("EEXIST", "file already exists"),
        ErrorKind::IsADirectory => ("EISDIR", "illegal operation on a directory"),
        _ => return format!("{error}, {syscall} '{}'", path.display()),
    };
    format!("{code}: {what}, {syscall} '{}'", path.display())
}

/// The code Node puts in `error.code`, or the error's own text when it has none.
pub(crate) fn io_code(error: &std::io::Error) -> String {
    match error.kind() {
        ErrorKind::NotFound => "ENOENT".to_owned(),
        ErrorKind::PermissionDenied => "EACCES".to_owned(),
        _ => error.to_string(),
    }
}

/// A result limit the model may give as any number: whole and at least 1, else the default.
pub(crate) fn limit_of(requested: Option<f64>, default: usize) -> usize {
    match requested {
        Some(value) if value.is_finite() => value.floor().max(1.0) as usize,
        _ => default,
    }
}
