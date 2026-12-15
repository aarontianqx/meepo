//! Where the tools of one task work, and how a model-written path becomes a file system path.

use std::path::{Path, PathBuf};

/// The directory the tools of one task are rooted at.
#[derive(Clone, Debug)]
pub struct Workspace {
    root: PathBuf,
}

impl Workspace {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Resolves a path against the root: a leading `@` is dropped, unicode spaces become plain
    /// spaces and `~` is the home directory. Nothing confines the result to the root.
    pub fn resolve(&self, path: &str) -> PathBuf {
        let cleaned = normalize_spaces(path.strip_prefix('@').unwrap_or(path));
        let expanded = match cleaned.as_str() {
            "~" => home().unwrap_or_else(|| PathBuf::from("~")),
            _ => match cleaned.strip_prefix("~/") {
                Some(rest) => home()
                    .map(|home| home.join(rest))
                    .unwrap_or_else(|| PathBuf::from(&cleaned)),
                None => PathBuf::from(&cleaned),
            },
        };
        self.root.join(expanded)
    }

    /// Like [`resolve`](Self::resolve), then tries the spellings macOS gives screenshot names
    /// when the plain path does not exist.
    pub fn resolve_for_read(&self, path: &str) -> PathBuf {
        let resolved = self.resolve(path);
        if resolved.exists() {
            return resolved;
        }
        let text = resolved.to_string_lossy().into_owned();
        let nfd = decompose(&text);
        let candidates = [
            narrow_before_meridiem(&text),
            nfd.clone(),
            text.replace('\'', "\u{2019}"),
            nfd.replace('\'', "\u{2019}"),
        ];
        candidates
            .into_iter()
            .map(PathBuf::from)
            .find(|candidate| candidate.exists())
            .unwrap_or(resolved)
    }
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

fn normalize_spaces(path: &str) -> String {
    path.chars()
        .map(|c| match c {
            '\u{00A0}' | '\u{2000}'..='\u{200A}' | '\u{202F}' | '\u{205F}' | '\u{3000}' => ' ',
            other => other,
        })
        .collect()
}

/// macOS writes a narrow no-break space before `AM`/`PM` in screenshot names.
fn narrow_before_meridiem(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    let chars: Vec<char> = path.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let meridiem = chars.get(i + 1..i + 4).is_some_and(|tail| {
            matches!(tail[0].to_ascii_uppercase(), 'A' | 'P')
                && tail[1].eq_ignore_ascii_case(&'M')
                && tail[2] == '.'
        });
        if chars[i] == ' ' && meridiem {
            out.push('\u{202F}');
        } else {
            out.push(chars[i]);
        }
        i += 1;
    }
    out
}

/// macOS stores file names decomposed (NFD).
fn decompose(text: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    text.nfd().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_paths_resolve_against_the_root() {
        let workspace = Workspace::new(PathBuf::from("/work/task"));
        assert_eq!(
            workspace.resolve("a/b.txt"),
            Path::new("/work/task/a/b.txt")
        );
        assert_eq!(workspace.resolve("@a.txt"), Path::new("/work/task/a.txt"));
    }

    #[test]
    fn absolute_paths_stay_absolute() {
        let workspace = Workspace::new(PathBuf::from("/work/task"));
        assert_eq!(workspace.resolve("/etc/hosts"), Path::new("/etc/hosts"));
    }

    #[test]
    fn unicode_spaces_become_plain_spaces() {
        let workspace = Workspace::new(PathBuf::from("/w"));
        assert_eq!(workspace.resolve("a\u{00A0}b"), Path::new("/w/a b"));
    }

    #[test]
    fn a_screenshot_name_with_a_narrow_space_is_found() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let real = dir.path().join("Screenshot 10.31.04\u{202F}AM.png");
        std::fs::write(&real, b"x").unwrap_or_else(|e| panic!("{e}"));
        let workspace = Workspace::new(dir.path().to_path_buf());
        assert_eq!(
            workspace.resolve_for_read("Screenshot 10.31.04 AM.png"),
            real
        );
    }
}
