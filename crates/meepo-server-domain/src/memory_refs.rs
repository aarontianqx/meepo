//! Only instruction owners declare dependencies. Never interpret a resolved body.
use meepo_protocol::prompt::{MemoryReference, MemoryValue};

pub const REFERENCE_BYTES: usize = 16 * 1024;
const PATHS: usize = 16;

pub fn memory_paths(instructions: &str) -> Vec<String> {
    let mut paths = Vec::new();
    for item in instructions.split("@memory(").skip(1) {
        if let Some((path, _)) = item.split_once(')')
            && crate::memory::is_path(path)
            && !paths.iter().any(|p| p == path)
        {
            paths.push(path.to_owned());
            // The first overflow path lets the model see that the set was incomplete.
            if paths.len() > PATHS {
                break;
            }
        }
    }
    paths
}

pub fn resolve_memories(space: &str, task_paths: Vec<String>) -> Vec<MemoryReference> {
    let mut refs: Vec<MemoryReference> = Vec::new();
    for (task, paths) in [(false, memory_paths(space)), (true, task_paths)] {
        for (index, path) in paths.into_iter().enumerate() {
            if !refs
                .iter()
                .any(|r| r.path == path && r.value != MemoryValue::Omitted)
            {
                let value = if index >= PATHS {
                    MemoryValue::Omitted
                } else {
                    MemoryValue::Unavailable
                };
                refs.push(MemoryReference { path, task, value });
            }
        }
    }
    refs
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn explicit_paths_only() {
        assert_eq!(
            memory_paths("x @memory(team/a)，@memory(team/a) @memory(../b) @memory(no"),
            ["team/a"]
        );
        let refs = resolve_memories(
            "@memory(team/a)",
            memory_paths("@memory(team/a) @memory(task/b)"),
        );
        assert_eq!(refs.len(), 2);
        assert!(!refs[0].task && refs[1].task);
    }
}
