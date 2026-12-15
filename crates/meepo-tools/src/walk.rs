//! How the search tools walk a directory tree.

use std::path::Path;

use ignore::WalkBuilder;

/// A walk over `root` that includes hidden files, honors ignore files whether or not the tree is
/// a git repository, skips `.git` itself and visits paths in sorted order, so the same tree
/// always lists the same way.
pub(crate) fn walker(root: &Path) -> WalkBuilder {
    let mut builder = WalkBuilder::new(root);
    builder
        .hidden(false)
        .require_git(false)
        .sort_by_file_path(|a, b| a.cmp(b))
        .filter_entry(|entry| entry.depth() == 0 || entry.file_name() != ".git");
    builder
}
