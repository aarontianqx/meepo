//! Built into the Worker so the guide and the tools ship together.

use super::Skill;
use sha2::{Digest, Sha256};
use std::sync::LazyLock;

const GUIDE: &str = include_str!("../../skills/meepo/SKILL.md");
const CHAPTERS: &[(&str, &str)] = &[
    (
        "runtime",
        include_str!("../../skills/meepo/references/runtime.md"),
    ),
    (
        "history",
        include_str!("../../skills/meepo/references/history.md"),
    ),
    (
        "memory",
        include_str!("../../skills/meepo/references/memory.md"),
    ),
    (
        "scheduling",
        include_str!("../../skills/meepo/references/scheduling.md"),
    ),
    (
        "collaboration",
        include_str!("../../skills/meepo/references/collaboration.md"),
    ),
    (
        "messaging",
        include_str!("../../skills/meepo/references/messaging.md"),
    ),
    (
        "identity",
        include_str!("../../skills/meepo/references/identity.md"),
    ),
    (
        "extensions",
        include_str!("../../skills/meepo/references/extensions.md"),
    ),
];

// The runtime checkpoints a skill by name, regardless of the chapter loaded.
fn version(chapters: &[(&str, &str)]) -> String {
    let mut hash = Sha256::new();
    for field in [GUIDE]
        .into_iter()
        .chain(chapters.iter().flat_map(|&(name, body)| [name, body]))
    {
        hash.update((field.len() as u64).to_be_bytes());
        hash.update(field);
    }
    format!("{:x}", hash.finalize())
}

pub(super) fn skill() -> Option<Skill> {
    static MANUAL: LazyLock<Option<Skill>> = LazyLock::new(|| {
        super::parse(GUIDE, None, version(CHAPTERS))
            .map_err(|error| tracing::error!(error, "invalid built-in manual"))
            .ok()
    });
    MANUAL.clone()
}

pub(super) fn page(args: &str) -> &'static str {
    let topic = args.trim();
    CHAPTERS
        .iter()
        .find_map(|&(name, body)| (name == topic).then_some(body))
        .or_else(|| super::split_document(GUIDE).map(|(_, body)| body))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::skills::{activate, index_prompt, problems, runtime_catalog};

    #[test]
    fn every_advertised_chapter_loads_alone_without_personal_discovery() {
        let catalog = runtime_catalog(&Default::default(), None);
        let (index, _) = index_prompt(&catalog, 131072);
        assert_eq!(catalog.len(), 1);
        let guide = page("");
        assert!(guide.trim_start().starts_with("# Meepo"));
        assert!(!index.contains(guide));
        assert!(index.contains(&catalog["meepo"].description));
        assert!(problems("meepo", &catalog["meepo"].description).is_empty());
        for &(topic, chapter) in CHAPTERS {
            assert!(GUIDE.contains(&format!("`{topic}`")));
            assert!(index.contains(topic) && !index.contains(chapter));
            let (result, revision) =
                activate(&catalog, "meepo", &format!(" {topic} "), 0, false).unwrap();
            assert_eq!(result.split_once('\n').unwrap().1, chapter);
            assert_eq!(revision, catalog["meepo"].version);
        }
        for arg in ["", "help", "history extra", "../history.md"] {
            assert_eq!(page(arg), guide);
        }
    }

    #[test]
    fn manual_is_also_discoverable_as_an_ordinary_skill() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("SKILL.md");
        std::fs::write(&path, GUIDE).unwrap();
        let copy = crate::skills::load(&path).unwrap();
        let builtin = skill().unwrap();
        assert_eq!(copy.name, "meepo");
        assert_eq!(copy.description, builtin.description);
        assert!(!copy.hidden);
    }

    #[test]
    fn renaming_or_revising_any_chapter_invalidates_the_manual() {
        let current = skill().unwrap().version;
        for i in 0..CHAPTERS.len() {
            let mut changed = CHAPTERS.to_vec();
            changed[i].1 = "updated";
            assert_ne!(version(&changed), current);
            changed[i] = ("renamed", CHAPTERS[i].1);
            assert_ne!(version(&changed), current);
        }
    }
}
