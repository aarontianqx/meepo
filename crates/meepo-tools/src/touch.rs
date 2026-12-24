//! Which paths a tool call touched: where project instructions are looked for.

use std::path::PathBuf;

use serde_json::Value;

use crate::workspace::Workspace;

/// Shell commands contribute at most this many distinct paths.
const MAX_SHELL_PATHS: usize = 20;

/// The paths `tool` was called on, resolved against the task directory. The caller decides which
/// of them exist.
pub(crate) fn touched_paths(tool: &str, args: &Value, workspace: &Workspace) -> Vec<PathBuf> {
    let paths: Vec<String> = match tool {
        "read" | "write" | "edit" => string_arg(args, "path").into_iter().collect(),
        // These search the task directory when no path is given.
        "grep" | "find" | "ls" => vec![string_arg(args, "path").unwrap_or_else(|| ".".to_owned())],
        "bash" => {
            let mut paths = vec![".".to_owned()];
            if let Some(command) = string_arg(args, "command") {
                paths.extend(shell_paths(&command));
            }
            paths
        }
        _ => Vec::new(),
    };
    paths.iter().map(|path| workspace.resolve(path)).collect()
}

fn string_arg(args: &Value, name: &str) -> Option<String> {
    args.get(name)?.as_str().map(str::to_owned)
}

/// Absolute, `./`, `../` and `~/` paths in a shell command, and the targets of `cd`. This is a
/// heuristic over words, not a shell parser: it only has to find the directories a command works
/// in.
fn shell_paths(command: &str) -> Vec<String> {
    let words = words(command);
    let mut paths: Vec<String> = Vec::new();
    let mut add = |word: &str| {
        let plain = !word.contains(['$', '`', '*', '?', '[']);
        if plain && !paths.iter().any(|known| known == word) && paths.len() < MAX_SHELL_PATHS {
            paths.push(word.to_owned());
        }
    };
    let mut after_cd = false;
    for word in &words {
        if after_cd && !word.starts_with('-') {
            after_cd = false;
            if word != "-" {
                add(word);
            }
            continue;
        }
        if word == "cd" {
            after_cd = true;
            continue;
        }
        if word.starts_with(['/']) || ["./", "../", "~/"].iter().any(|p| word.starts_with(p)) {
            add(word);
        }
    }
    paths
}

/// Splits on whitespace and shell operators; quotes group, and are dropped.
fn words(command: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut chars = command.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => current.push(c),
            (None, '\'' | '"') => quote = Some(c),
            (None, '\\') => {
                if let Some(next) = chars.next() {
                    current.push(next);
                }
            }
            (None, c) if c.is_whitespace() || ";|&()<>".contains(c) => {
                if !current.is_empty() {
                    words.push(std::mem::take(&mut current));
                }
            }
            (None, c) => current.push(c),
        }
    }
    if !current.is_empty() {
        words.push(current);
    }
    words
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn workspace() -> Workspace {
        Workspace::new(PathBuf::from("/task"))
    }

    #[test]
    fn file_tools_touch_their_path() {
        let touched = touched_paths(
            "edit",
            &json!({"path": "src/a.rs", "edits": []}),
            &workspace(),
        );
        assert_eq!(touched, [PathBuf::from("/task/src/a.rs")]);
    }

    #[test]
    fn search_tools_default_to_the_task_directory() {
        assert_eq!(
            touched_paths("grep", &json!({"pattern": "x"}), &workspace()),
            [PathBuf::from("/task/.")]
        );
        assert_eq!(
            touched_paths("ls", &json!({"path": "/etc"}), &workspace()),
            [PathBuf::from("/etc")]
        );
    }

    #[test]
    fn a_shell_command_contributes_paths_and_cd_targets() {
        let command = "cd repo && cat ./a.txt ../b.txt /etc/hosts ~/notes.md; echo plain 'my dir/x' \"./q r\"";
        assert_eq!(
            shell_paths(command),
            [
                "repo",
                "./a.txt",
                "../b.txt",
                "/etc/hosts",
                "~/notes.md",
                "./q r"
            ]
        );
    }

    #[test]
    fn variables_and_globs_are_not_paths() {
        assert!(shell_paths("ls $HOME/x ./*.rs `pwd`/y").is_empty());
    }

    #[test]
    fn at_most_twenty_distinct_paths_count() {
        let command: String = (0..30).map(|n| format!("/p{n} ")).collect();
        assert_eq!(shell_paths(&command).len(), 20);
        assert_eq!(shell_paths("/a /a /a"), ["/a"]);
    }

    #[test]
    fn other_tools_touch_nothing() {
        assert!(touched_paths("echo", &json!({"path": "/x"}), &workspace()).is_empty());
    }
}
