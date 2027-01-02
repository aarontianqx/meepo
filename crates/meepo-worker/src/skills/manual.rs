//! Built into the Worker so the guide and the tools ship together.

use super::Skill;
use sha2::{Digest, Sha256};
use std::sync::LazyLock;

const DESCRIPTION: &str = "How Meepo works. Set args to history for past chats or execution evidence, or choose runtime, memory, scheduling, collaboration, messaging, identity or extensions.";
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
    for field in [DESCRIPTION, GUIDE]
        .into_iter()
        .chain(chapters.iter().flat_map(|&(name, body)| [name, body]))
    {
        hash.update((field.len() as u64).to_be_bytes());
        hash.update(field);
    }
    format!("{:x}", hash.finalize())
}

pub(super) fn skill() -> Skill {
    static VERSION: LazyLock<String> = LazyLock::new(|| version(CHAPTERS));
    Skill {
        name: "meepo".into(),
        description: DESCRIPTION.into(),
        version: VERSION.clone(),
        path: None,
        hidden: false,
    }
}

pub(super) fn page(args: &str) -> &'static str {
    let topic = args.trim();
    CHAPTERS
        .iter()
        .find_map(|&(name, body)| (name == topic).then_some(body))
        .unwrap_or(GUIDE)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::skills::{activate, index_prompt, runtime_catalog};

    #[test]
    fn every_advertised_chapter_loads_alone_without_personal_discovery() {
        let catalog = runtime_catalog(&Default::default(), None);
        let (index, _) = index_prompt(&catalog, 131072);
        assert_eq!(catalog.len(), 1);
        assert!(!index.contains(GUIDE));
        for &(topic, chapter) in CHAPTERS {
            assert!(GUIDE.contains(&format!("`{topic}`")));
            assert!(index.contains(topic) && !index.contains(chapter));
            let (result, revision) =
                activate(&catalog, "meepo", &format!(" {topic} "), 0, false).unwrap();
            assert_eq!(result.split_once('\n').unwrap().1, chapter);
            assert_eq!(revision, catalog["meepo"].version);
        }
        for arg in ["", "help", "history extra", "../history.md"] {
            assert_eq!(page(arg), GUIDE);
        }
    }

    #[test]
    fn renaming_or_revising_any_chapter_invalidates_the_manual() {
        let current = skill().version;
        for i in 0..CHAPTERS.len() {
            let mut changed = CHAPTERS.to_vec();
            changed[i].1 = "updated";
            assert_ne!(version(&changed), current);
            changed[i] = ("renamed", CHAPTERS[i].1);
            assert_ne!(version(&changed), current);
        }
    }
}
