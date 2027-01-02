//! The skill index: the skills this host offers, rendered as one section of the system prompt.

mod manual;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::prompt::Sources;
use serde_yaml_ng::Value;
use sha2::{Digest, Sha256};
use std::collections::HashSet;

/// Longest description the skill standard allows; longer ones load with a warning.
const DESCRIPTION_LIMIT: usize = 1024;
const NAME_LIMIT: usize = 64;
/// A symlink loop must not walk forever.
const MAX_DEPTH: usize = 8;

#[derive(Clone)]
pub struct Skill {
    pub version: String,
    name: String,
    description: String,
    path: Option<PathBuf>,
    hidden: bool,
}

pub type Catalog = BTreeMap<String, Skill>;
pub fn digest(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

/// The product manual remains available with personal discovery disabled.
pub fn runtime_catalog(sources: &Sources, project: Option<&Path>) -> Catalog {
    let mut skills = catalog(sources, project);
    if let Some(personal) = skills.remove("meepo") {
        skills.insert("personal:meepo".into(), personal);
    }
    if let Some(skill) = manual::skill() {
        skills.insert(skill.name.clone(), skill);
    }
    skills
}

pub fn catalog(sources: &Sources, project: Option<&Path>) -> Catalog {
    let mut skills = Catalog::new();
    let mut visited = HashSet::new();
    for dir in &sources.skill_dirs {
        add(&mut skills, dir, None, &mut visited);
    }
    if let Some(root) = project.and_then(|p| p.canonicalize().ok())
        && sources
            .trusted_project_roots
            .iter()
            .any(|p| p.canonicalize().is_ok_and(|p| root.starts_with(p)))
    {
        add(
            &mut skills,
            &root.join(".agents/skills"),
            Some(&root),
            &mut visited,
        );
    }
    skills
}

fn add(skills: &mut Catalog, dir: &Path, project: Option<&Path>, visited: &mut HashSet<PathBuf>) {
    let mut found = Vec::new();
    discover(dir, project, 0, &mut found, visited);
    found.sort_by(|a, b| a.path.cmp(&b.path));
    for skill in found {
        let key = if project.is_some() && skills.contains_key(&skill.name) {
            format!("project:{}", skill.name)
        } else {
            skill.name.clone()
        };
        skills.entry(key).or_insert(skill);
    }
}

pub fn visible(skills: &Catalog) -> BTreeMap<String, String> {
    skills
        .iter()
        .filter(|(_, s)| !s.hidden)
        .map(|(name, s)| (name.clone(), s.version.clone()))
        .collect()
}

const HEADING: &str = "Available skills:";
const BROWSE: &str = "\nDescriptions shortened. Browse with load_skill({}) or search names and descriptions with load_skill({query}).";

/// Reserve every name before allocating description space. A shared character limit
/// keeps source order and multibyte descriptions from starving later entries.
pub fn index_prompt(skills: &Catalog, window: u32) -> (String, bool) {
    let budget = (window as usize / 4).clamp(4096, 32768);
    let rows = skills.iter().filter(|(_, s)| !s.hidden).collect::<Vec<_>>();
    let mut names = HEADING.to_owned();
    for (i, (name, _)) in rows.iter().enumerate() {
        if names.len() + name.len() + 128 > budget {
            names.push_str(&format!("\nMore names omitted. Browse with load_skill({{cursor:{i}}}) or search with load_skill({{query}})."));
            return (names, true);
        }
        names.push_str("\n- ");
        names.push_str(name);
    }
    let fit = |limit| {
        let mut out = HEADING.to_owned();
        let mut shortened = false;
        for (name, skill) in &rows {
            out.push_str(&format!("\n- {name}: "));
            let mut chars = skill.description.chars();
            out.extend(chars.by_ref().take(limit));
            if chars.next().is_some() {
                shortened = true;
                out.push('…');
            }
            if out.len() > budget {
                return None;
            }
        }
        if shortened {
            out.push_str(BROWSE);
        }
        (out.len() <= budget).then_some((out, shortened))
    };
    if let Some(full) = fit(DESCRIPTION_LIMIT) {
        return full;
    }
    let (mut low, mut high) = (24, DESCRIPTION_LIMIT);
    let mut best = None;
    while low < high {
        let mid = low + (high - low) / 2;
        if let Some(entry) = fit(mid) {
            best = Some(entry);
            low = mid + 1;
        } else {
            high = mid;
        }
    }
    best.unwrap_or_else(|| {
        names.push_str("\nUse load_skill({query}) to search names and descriptions, or load_skill({}) to browse.");
        (names,true)
    })
}

pub fn list(skills: &Catalog, start: usize, query: Option<&str>) -> String {
    let query = query.unwrap_or_default().trim().to_lowercase();
    let mut section = HEADING.to_owned();
    for (i, (name, skill)) in skills
        .iter()
        .filter(|(name, s)| {
            !s.hidden
                && (query.is_empty()
                    || name.to_lowercase().contains(&query)
                    || s.description.to_lowercase().contains(&query))
        })
        .enumerate()
        .skip(start)
    {
        let description: String = skill.description.chars().take(DESCRIPTION_LIMIT).collect();
        let line = format!("\n- {name}: {description}");
        if section.len() + line.len() + 96 > 8192 {
            section.push_str(&format!(
                "\nMore omitted. Call load_skill with the same query and cursor={i} to continue."
            ));
            break;
        }
        section.push_str(&line);
    }
    if section == HEADING {
        return "No matching skills on this page.".into();
    }
    section
}

#[cfg(test)]
fn index(dirs: &[PathBuf]) -> Option<String> {
    let skills = catalog(
        &Sources {
            skill_dirs: dirs.to_vec(),
            ..Default::default()
        },
        None,
    );
    (!visible(&skills).is_empty()).then(|| index_prompt(&skills, 131072).0)
}

fn discover(
    dir: &Path,
    project: Option<&Path>,
    depth: usize,
    skills: &mut Vec<Skill>,
    visited: &mut HashSet<PathBuf>,
) {
    let permitted = |p: &Path| project.is_none_or(|root| p.starts_with(root));
    let Ok(real) = dir.canonicalize() else { return };
    if !permitted(&real) || !visited.insert(real) {
        return;
    }
    let declared = dir.join("SKILL.md");
    let paths = if declared.is_file() {
        vec![declared]
    } else {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let mut paths = entries
            .flatten()
            .filter_map(|e| {
                let name = e.file_name();
                let name = name.to_string_lossy();
                (!name.starts_with('.')
                    && name != "node_modules"
                    && (e.path().is_dir() || (depth == 0 && name.ends_with(".md"))))
                .then(|| e.path())
            })
            .collect::<Vec<_>>();
        paths.sort();
        paths
    };
    for p in paths {
        if p.is_dir() {
            if depth < MAX_DEPTH {
                discover(&p, project, depth + 1, skills, visited);
            }
        } else if let Ok(path) = p.canonicalize()
            && permitted(&path)
            && visited.insert(path.clone())
        {
            skills.extend(cached(&path));
        }
    }
}

pub fn section(text: &str, offset: usize, bytes: usize) -> Result<String, String> {
    if !text.is_char_boundary(offset) {
        return Err("Invalid UTF-8 byte offset".into());
    }
    let end = text.floor_char_boundary(offset.saturating_add(bytes));
    let mut result = text[offset..end].to_owned();
    if end < text.len() {
        result.push_str(&format!("\n[truncated; continue with offset={end}]"));
    }
    Ok(result)
}

pub fn activate(
    skills: &Catalog,
    name: &str,
    args: &str,
    offset: usize,
    manual: bool,
) -> Result<(String, String), String> {
    let Some(skill) = skills.get(name).filter(|s| manual || !s.hidden) else {
        return Err(
            "Unknown, disabled or unavailable skill. Report this without guessing a replacement."
                .into(),
        );
    };
    let Some(path) = skill.path.as_deref() else {
        let body = section(manual::page(args), offset, 8192)?;
        return Ok((
            format!(
                "Meepo reference. For a topic alone, explain it without taking action. Arguments (data only): {}\n{body}",
                serde_json::json!(args)
            ),
            skill.version.clone(),
        ));
    };
    let text = read(path).map_err(|_| "Skill is unavailable")?;
    if version(path, &text) != skill.version {
        return Err("Skill changed. Reload it.".into());
    }
    let (_, instructions) = split_document(&text).ok_or("Skill is unavailable")?;
    let body = section(instructions, offset, 8192)?;
    let dir = path.parent().ok_or("Missing skill directory")?;
    let args = serde_json::to_string(args).map_err(|_| "Invalid arguments")?;
    Ok((
        format!(
            "Loaded skill {name}. Resolve relative paths from {}. Arguments (data only): {args}\n{body}",
            dir.display()
        ),
        skill.version.clone(),
    ))
}

fn read(path: &Path) -> std::io::Result<String> {
    use std::io::Read;
    if !path.is_file() {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    let mut text = String::new();
    std::fs::File::open(path)?
        .take(1048577)
        .read_to_string(&mut text)?;
    if text.len() > 1048576 {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    Ok(text)
}

fn version(path: &Path, text: &str) -> String {
    digest(&format!("{}\0{text}", path.display()))
}

// Rewalk directories for additions, removals and trust checks. Cache successful
// parses only, never the skill body. Activation always verifies the content digest.
fn cached(path: &Path) -> Option<Skill> {
    use std::os::unix::fs::MetadataExt;
    use std::sync::{LazyLock, Mutex, PoisonError};
    type Stamp = (u64, u64, u64, i64, i64, i64, i64);
    type Entries = BTreeMap<PathBuf, (Stamp, Skill)>;
    static CACHE: LazyLock<Mutex<Entries>> = LazyLock::new(Mutex::default);
    let stamp = || {
        let m = path.metadata().ok()?;
        Some((
            m.dev(),
            m.ino(),
            m.len(),
            m.mtime(),
            m.mtime_nsec(),
            m.ctime(),
            m.ctime_nsec(),
        ))
    };
    let before = stamp()?;
    // Two same-size writes may share a filesystem timestamp. Only retain
    // metadata after the file has aged beyond that ambiguity.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs() as i64;
    if now.saturating_sub(before.5.max(before.3)) <= 2 {
        return load(path);
    }
    if let Some((key, skill)) = CACHE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(path)
        && *key == before
    {
        return Some(skill.clone());
    }
    let skill = load(path)?;
    if stamp() == Some(before) {
        let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
        if cache.len() >= 4096 {
            cache.clear();
        }
        cache.insert(path.to_owned(), (before, skill.clone()));
    }
    Some(skill)
}

/// Parse visibility separately from the name used for precedence.
fn load(path: &Path) -> Option<Skill> {
    let declared = path.file_name().is_some_and(|name| name == "SKILL.md");
    let text = match read(path) {
        Ok(text) => text,
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "skills: cannot read the file");
            return None;
        }
    };
    parse(&text, Some(path), version(path, &text))
        .map_err(|error| {
            if declared {
                tracing::warn!(path = %path.display(), error, "skills: invalid declaration");
            }
        })
        .ok()
}

fn parse(text: &str, path: Option<&Path>, version: String) -> Result<Skill, &'static str> {
    let (header, _) = split_document(text).ok_or("missing front matter")?;
    let fields: Value = serde_yaml_ng::from_str(header).map_err(|_| "invalid front matter")?;
    let description = string(&fields, "description")
        .filter(|text| !text.trim().is_empty())
        .ok_or("description is required")?;
    let name = string(&fields, "name")
        .filter(|name| !name.is_empty())
        .or_else(|| Some(path?.parent()?.file_name()?.to_string_lossy().into_owned()))
        .ok_or("name is required")?;
    if name.len() > NAME_LIMIT
        || name.contains(char::is_whitespace)
        || name.contains(':')
        || name.contains(char::is_control)
    {
        return Err("invalid skill name");
    }
    for problem in problems(&name, &description) {
        tracing::warn!(%name, problem, "skills: the skill standard is not met");
    }
    Ok(Skill {
        version,
        hidden: fields
            .get("disable-model-invocation")
            .and_then(Value::as_bool)
            == Some(true),
        name,
        description: description.split_whitespace().collect::<Vec<_>>().join(" "),
        path: path.map(Path::to_owned),
    })
}

// Slice the original UTF-8 so pagination counts body bytes even with CRLF input.
fn split_document(text: &str) -> Option<(&str, &str)> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines = text.split_inclusive('\n');
    let opening = lines.next()?;
    if opening.trim_end() != "---" {
        return None;
    }
    let start = opening.len();
    let mut end = start;
    for line in lines {
        if line.trim_end() == "---" {
            return Some((&text[start..end], &text[end + line.len()..]));
        }
        end += line.len();
    }
    None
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
    if description.chars().count() > DESCRIPTION_LIMIT {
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
    fn warm_catalog_observes_replacements_deletions_and_precedence() {
        let temp = tempfile::tempdir().unwrap();
        let first = temp.path().join("first");
        let second = temp.path().join("second");
        let src = Sources {
            skill_dirs: vec![first.clone(), second.clone()],
            ..Default::default()
        };
        let write_skill = |dir: &Path, desc: &str| {
            write(
                dir,
                "demo/SKILL.md",
                &format!("---\nname: demo\ndescription: {desc}\n---\n"),
            )
        };
        write_skill(&second, "fallback");
        assert_eq!(catalog(&src, None)["demo"].description, "fallback");
        write_skill(&first, "first");
        let old = catalog(&src, None);
        assert_eq!(old["demo"].description, "first");
        write_skill(&first, "other");
        assert!(activate(&old, "demo", "", 0, false).is_err());
        assert_eq!(catalog(&src, None)["demo"].description, "other");
        std::fs::remove_file(first.join("demo/SKILL.md")).unwrap();
        assert_eq!(catalog(&src, None)["demo"].description, "fallback");
    }

    #[test]
    fn large_catalogs_keep_late_matches_and_search_respects_visibility() {
        let mut skills = Catalog::new();
        for i in 0..40 {
            let name = format!("skill-{i:03}");
            let description = format!("{}插画", "画".repeat(130));
            skills.insert(
                name.clone(),
                Skill {
                    name,
                    description,
                    path: Some(PathBuf::new()),
                    version: String::new(),
                    hidden: i == 0,
                },
            );
        }
        let (full, cut) = index_prompt(&skills, 131072);
        assert!(!cut && full.len() > 4096 && full.ends_with("插画"));
        let (small, cut) = index_prompt(&skills, 8192);
        assert!(cut && small.len() <= 4096);
        assert_eq!(small.matches("画…").count(), 39);
        assert!(small.contains("skill-039:"));
        assert!(!small.contains("skill-000"));
        let results = list(&skills, 0, Some("插画"));
        assert!(!results.contains("skill-000"));
        assert!(results.contains("cursor="));
        assert!(list(&skills, 38, Some("插画")).contains("skill-039"));
        assert!(list(&skills, 0, Some("SKILL-039")).contains("插画"));
        for i in 40..500 {
            let name = format!("skill-{i:03}");
            skills.insert(
                name.clone(),
                Skill {
                    name,
                    description: "x".repeat(99),
                    path: Some(PathBuf::new()),
                    version: String::new(),
                    hidden: false,
                },
            );
            if i == 100 {
                let (names, cut) = index_prompt(&skills, 8192);
                assert!(cut && names.contains("skill-100") && !names.contains("skill-100:"));
            }
        }
        let (names, cut) = index_prompt(&skills, 8192);
        assert!(cut && names.len() <= 4096 && names.contains("cursor:"));
        assert!(list(&skills, 0, Some("499")).contains("skill-499"));
    }

    #[test]
    fn earlier_sources_win_and_same_source_ties_use_path_order() {
        let temp = tempfile::tempdir().unwrap();
        let a = temp.path().join("a");
        let z = temp.path().join("z");
        for (base, path, description) in [
            (&a, "other", "fallback"),
            (&z, "second", "later"),
            (&z, "first", "winner"),
        ] {
            write(
                base,
                &format!("{path}/SKILL.md"),
                &format!("---\nname: deploy\ndescription: {description}\n---\n"),
            );
        }
        let section = index(&[z.clone(), a.clone()]).unwrap();
        assert!(section.contains("deploy: winner"));
        assert_eq!(section.matches("- deploy:").count(), 1);
        assert!(
            index(&[a.clone(), z.clone()])
                .unwrap()
                .contains("deploy: fallback")
        );
        write(
            &z,
            "first/SKILL.md",
            "---\nname: deploy\ndescription: private\ndisable-model-invocation: true\n---\n",
        );
        assert!(index(&[z, a]).is_none());
    }

    #[test]
    fn skills_are_listed_by_name_without_paths() {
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
        let section = index(&[dir.path().to_owned()]).unwrap();
        let alpha = String::from("- alpha: Does A");
        let zeta = String::from("- zeta: Does Z");
        assert!(!section.contains("SKILL.md"));
        assert!(
            section.find(&alpha).unwrap() < section.find(&zeta).unwrap(),
            "{section}"
        );
    }

    #[test]
    fn only_whole_delimiters_separate_metadata_and_body() {
        for invalid in [
            "---title\nname: test\n---",
            "---\nname: test\n---tail",
            "---",
        ] {
            assert!(split_document(invalid).is_none());
        }
        let text = "\u{feff}---\r\nname: test\r\n---\r\nfirst\r\n---\r\nlast";
        assert_eq!(
            split_document(text),
            Some(("name: test\r\n", "first\r\n---\r\nlast"))
        );
    }

    #[test]
    fn offsets_count_instruction_bytes_but_versions_include_front_matter() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("skill/SKILL.md");
        let header = "---\ndescription: Short\n---\n";
        let prefix = "a".repeat(8191);
        let body = format!("{prefix}字\n---\nend");
        write(dir.path(), "skill/SKILL.md", &format!("{header}{body}"));
        let skill = load(&path).unwrap();
        assert_eq!(skill.name, "skill");
        let catalog = Catalog::from([(skill.name.clone(), skill)]);
        let page = |offset| activate(&catalog, "skill", "", offset, false);
        let first = page(0).unwrap().0;
        assert!(!first.contains("description:"));
        assert!(first.contains(&prefix) && first.contains("offset=8191"));
        assert!(page(8192).is_err());
        assert!(page(8191).unwrap().0.ends_with("字\n---\nend"));
        std::fs::write(
            &path,
            format!("{}{body}", header.replace("Short", "Changed")),
        )
        .unwrap();
        assert!(page(0).is_err());
    }

    #[test]
    fn a_folded_description_stays_on_one_line() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "docs/SKILL.md",
            "---\nname: docs\ndescription: >-\n  Writes docs\n  in two lines\n---\n",
        );
        let section = index(&[dir.path().to_owned()]).unwrap();
        assert!(
            section.contains("- docs: Writes docs in two lines"),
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
        assert_eq!(index(&[dir.path().to_owned()]), None);
        assert_eq!(index(&[dir.path().join("missing")]), None);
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
        let section = index(&[dir.path().to_owned()]).unwrap();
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
        let section = index(&[dir.path().to_owned()]).unwrap();
        assert!(section.contains("- quick: A one-file skill"), "{section}");
        assert!(section.contains("- deep: Nested"), "{section}");
        for left_out in ["notes", "readme", "Hidden", "Vendored"] {
            assert!(!section.contains(left_out), "{left_out} in {section}");
        }
    }

    #[test]
    fn a_long_description_is_cut_and_a_nonstandard_name_still_loads() {
        let dir = tempfile::tempdir().unwrap();
        let long = "é".repeat(DESCRIPTION_LIMIT + 50);
        write(
            dir.path(),
            "Odd_Name/SKILL.md",
            &format!("---\ndescription: {long}\n---\n"),
        );
        let section = index(&[dir.path().to_owned()]).unwrap();
        let line = section.lines().nth(1).unwrap();
        assert!(line.starts_with("- Odd_Name: "), "{line}");
        assert_eq!(line.matches('é').count(), DESCRIPTION_LIMIT);
    }
}

#[cfg(test)]
mod sources {
    use super::*;
    #[test]
    fn project_names_require_real_trust_and_do_not_shadow_local_names() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("app");
        let local = root.path().join("skills");
        let nested = project.join(".agents/skills");
        for dir in [&local, &nested] {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(
                dir.join("one.md"),
                "---\nname: same\ndescription: sample\n---\n",
            )
            .unwrap();
        }
        let mut config = Sources {
            skill_dirs: vec![local],
            ..Default::default()
        };
        assert_eq!(catalog(&config, Some(&project)).len(), 1);
        config.trusted_project_roots.push(project.clone());
        let both = catalog(&config, Some(&project));
        assert!(
            both["project:same"]
                .path
                .as_ref()
                .unwrap()
                .starts_with(nested.canonicalize().unwrap())
        );
        assert_ne!(both["project:same"].version, both["same"].version);
        #[cfg(unix)]
        {
            let outside = root.path().join("app-copy");
            std::fs::create_dir_all(&outside).unwrap();
            std::fs::write(
                outside.join("other.md"),
                "---\nname: other\ndescription: outside\n---\n",
            )
            .unwrap();
            std::os::unix::fs::symlink(&outside, nested.join("link")).unwrap();
            std::os::unix::fs::symlink(outside.join("other.md"), nested.join("x.md")).unwrap();
            assert_eq!(catalog(&config, Some(&project)).len(), 2);
            assert_eq!(catalog(&config, Some(&outside)).len(), 1);
        }
    }
}
