//! The skill index: the skills this host offers, rendered as one section of the system prompt.

use std::path::{Path, PathBuf};

use serde_yaml_ng::Value;

/// Longest description the index carries per skill, in characters.
const DESCRIPTION_CHARS: usize = 1500;
/// Longest description the skill standard allows; longer ones load with a warning.
const DESCRIPTION_LIMIT: usize = 1024;
const NAME_LIMIT: usize = 64;
/// A symlink loop must not walk forever.
const MAX_DEPTH: usize = 8;

struct Skill {
    name: String,
    description: String,
    path: PathBuf,
}

/// The prompt section listing the skills under `dir`, or `None` when it offers none. Sorted by
/// name so the same directory renders the same bytes on every host (a stable prompt prefix).
///
/// Discovery follows the skill standard: a directory holding `SKILL.md` is one skill and is not
/// searched further; otherwise `*.md` files with a description directly in `dir` and `SKILL.md`
/// directories below it are skills. A broken skill is skipped with a warning, never a failure.
pub fn index(dir: &Path) -> Option<String> {
    let mut skills = vec![];
    discover(dir, 0, &mut skills);
    skills.sort_by(|a, b| (&a.name, &a.path).cmp(&(&b.name, &b.path)));
    if skills.is_empty() {
        return None;
    }
    let mut section =
        "Available skills — read the applicable SKILL.md before using a skill:".to_owned();
    for skill in &skills {
        // A folded YAML description ends in a newline; one skill stays one line.
        let description: String = skill
            .description
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(DESCRIPTION_CHARS)
            .collect();
        section.push_str(&format!(
            "\n- {}: {} ({})",
            skill.name,
            description,
            skill.path.display()
        ));
    }
    Some(section)
}

fn discover(dir: &Path, depth: usize, skills: &mut Vec<Skill>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let declared = dir.join("SKILL.md");
    if declared.is_file() {
        skills.extend(load(&declared));
        return;
    }
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        if name.starts_with('.') || name == "node_modules" {
            continue;
        }
        if path.is_dir() {
            if depth < MAX_DEPTH {
                discover(&path, depth + 1, skills);
            }
        } else if depth == 0 && name.ends_with(".md") && path.is_file() {
            skills.extend(load(&path));
        }
    }
}

/// The skill a file declares, when it declares one the model may invoke.
fn load(path: &Path) -> Option<Skill> {
    let declared = path.file_name().is_some_and(|name| name == "SKILL.md");
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "skills: cannot read the file");
            return None;
        }
    };
    let frontmatter = match frontmatter(&text) {
        Ok(frontmatter) => frontmatter,
        Err(error) => {
            if declared {
                tracing::warn!(path = %path.display(), %error, "skills: invalid frontmatter");
            }
            return None;
        }
    };
    let description = string(&frontmatter, "description").filter(|text| !text.trim().is_empty());
    let Some(description) = description else {
        if declared {
            tracing::warn!(path = %path.display(), "skills: description is required");
        }
        return None;
    };
    let name = string(&frontmatter, "name")
        .filter(|name| !name.is_empty())
        .or_else(|| {
            let folder = path.parent()?.file_name()?;
            Some(folder.to_string_lossy().into_owned())
        })?;
    for problem in problems(&name, &description) {
        tracing::warn!(path = %path.display(), problem, "skills: the skill standard is not met");
    }
    let hidden = frontmatter
        .get("disable-model-invocation")
        .and_then(Value::as_bool)
        == Some(true);
    (!hidden).then(|| Skill {
        name,
        description,
        path: path.to_owned(),
    })
}

/// The YAML block between the leading `---` and the next `---` line; empty when there is none.
fn frontmatter(text: &str) -> Result<Value, String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    if !text.starts_with("---") {
        return Ok(Value::Null);
    }
    let Some(end) = text[3..].find("\n---").map(|at| at + 3) else {
        return Ok(Value::Null);
    };
    let block = text.get(4..end).unwrap_or("");
    serde_yaml_ng::from_str(block).map_err(|error| error.to_string())
}

fn string(frontmatter: &Value, key: &str) -> Option<String> {
    frontmatter.get(key)?.as_str().map(str::to_owned)
}

fn problems(name: &str, description: &str) -> Vec<String> {
    let mut problems = vec![];
    if name.len() > NAME_LIMIT {
        problems.push(format!("name exceeds {NAME_LIMIT} characters"));
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    {
        problems.push("name must be lowercase a-z, 0-9 and hyphens".to_owned());
    }
    if name.starts_with('-') || name.ends_with('-') || name.contains("--") {
        problems.push("name must not start or end with a hyphen or repeat one".to_owned());
    }
    if description.len() > DESCRIPTION_LIMIT {
        problems.push(format!(
            "description exceeds {DESCRIPTION_LIMIT} characters"
        ));
    }
    problems
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, path: &str, text: &str) {
        let path = dir.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    #[test]
    fn skills_are_listed_by_name_with_their_path() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "zeta/SKILL.md",
            "---\nname: zeta\ndescription: Does Z\n---\nbody",
        );
        write(
            dir.path(),
            "alpha/SKILL.md",
            "---\ndescription: Does A\n---\nbody",
        );
        let section = index(dir.path()).unwrap();
        let alpha = format!(
            "- alpha: Does A ({})",
            dir.path().join("alpha/SKILL.md").display()
        );
        let zeta = format!(
            "- zeta: Does Z ({})",
            dir.path().join("zeta/SKILL.md").display()
        );
        assert!(section.starts_with("Available skills — read the applicable SKILL.md"));
        assert!(
            section.find(&alpha).unwrap() < section.find(&zeta).unwrap(),
            "{section}"
        );
    }

    #[test]
    fn a_folded_description_stays_on_one_line() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "docs/SKILL.md",
            "---\nname: docs\ndescription: >-\n  Writes docs\n  in two lines\n---\n",
        );
        let section = index(dir.path()).unwrap();
        assert!(
            section.contains("- docs: Writes docs in two lines ("),
            "{section}"
        );
    }

    #[test]
    fn a_skill_hidden_from_the_model_or_without_a_description_is_left_out() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "manual/SKILL.md",
            "---\ndescription: Only by hand\ndisable-model-invocation: true\n---\n",
        );
        write(dir.path(), "empty/SKILL.md", "---\nname: empty\n---\n");
        write(dir.path(), "plain/SKILL.md", "no frontmatter at all");
        write(dir.path(), "broken/SKILL.md", "---\n: : [\n---\n");
        assert_eq!(index(dir.path()), None);
        assert_eq!(index(&dir.path().join("missing")), None);
    }

    #[test]
    fn a_skill_directory_is_not_searched_further() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "outer/SKILL.md",
            "---\ndescription: Outer\n---\n",
        );
        write(
            dir.path(),
            "outer/inner/SKILL.md",
            "---\ndescription: Inner\n---\n",
        );
        let section = index(dir.path()).unwrap();
        assert!(section.contains("- outer: Outer"));
        assert!(!section.contains("Inner"), "{section}");
    }

    #[test]
    fn markdown_files_count_only_at_the_root_and_only_with_a_description() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "quick.md",
            "---\nname: quick\ndescription: A one-file skill\n---\n",
        );
        write(dir.path(), "notes.md", "# just notes");
        write(
            dir.path(),
            "group/readme.md",
            "---\ndescription: Not at the root\n---\n",
        );
        write(
            dir.path(),
            "group/deep/SKILL.md",
            "---\ndescription: Nested\n---\n",
        );
        write(
            dir.path(),
            ".hidden/SKILL.md",
            "---\ndescription: Hidden\n---\n",
        );
        write(
            dir.path(),
            "node_modules/x/SKILL.md",
            "---\ndescription: Vendored\n---\n",
        );
        let section = index(dir.path()).unwrap();
        assert!(section.contains("- quick: A one-file skill"), "{section}");
        assert!(section.contains("- deep: Nested"), "{section}");
        for left_out in ["notes", "readme", "Hidden", "Vendored"] {
            assert!(!section.contains(left_out), "{left_out} in {section}");
        }
    }

    #[test]
    fn a_long_description_is_cut_and_a_nonstandard_name_still_loads() {
        let dir = tempfile::tempdir().unwrap();
        let long = "é".repeat(DESCRIPTION_CHARS + 50);
        write(
            dir.path(),
            "Odd_Name/SKILL.md",
            &format!("---\ndescription: {long}\n---\n"),
        );
        let section = index(dir.path()).unwrap();
        let line = section.lines().nth(1).unwrap();
        assert!(line.starts_with("- Odd_Name: "), "{line}");
        assert_eq!(line.matches('é').count(), DESCRIPTION_CHARS);
    }
}
