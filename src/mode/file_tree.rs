use std::collections::{BTreeMap, HashSet};

use crate::backend::{FileStatus, RevisionEntry};

/// One visible row of the file tree.
#[derive(Clone, Debug)]
pub struct TreeRow {
    pub depth: usize,
    /// Text shown for the row: a folder chain like "src/mode/" or a file name.
    pub label: String,
    pub kind: TreeRowKind,
}

#[derive(Clone, Debug)]
pub enum TreeRowKind {
    /// `path` is the full path of the folder, it identifies the folder when it is collapsed.
    Dir { path: String, collapsed: bool },
    // `path` is the full path of the file, the diff pane uses it to ask git for the file diff
    #[allow(dead_code)]
    File { status: FileStatus, path: String },
}

// Folders and files below one folder, both sorted by name.
#[derive(Default)]
struct DirNode {
    dirs: BTreeMap<String, DirNode>,
    files: BTreeMap<String, FileStatus>,
}

/// Build the visible rows of the tree of `entries`. Folders in `collapsed` are shown closed.
/// A chain of folders that only hold one folder each is shown as one row ("a/b/c/"), like most
/// IDEs do, so deep paths do not waste rows and indentation.
pub fn build_rows(entries: &[RevisionEntry], collapsed: &HashSet<String>) -> Vec<TreeRow> {
    let mut root = DirNode::default();
    for entry in entries {
        let mut node = &mut root;
        let mut parts = entry.name.split('/').peekable();
        while let Some(part) = parts.next() {
            if parts.peek().is_some() {
                if !node.dirs.contains_key(part) {
                    node.dirs.insert(part.to_owned(), DirNode::default());
                }
                node = node.dirs.get_mut(part).unwrap();
            } else {
                node.files.insert(part.to_owned(), entry.status.clone());
            }
        }
    }

    let mut rows = Vec::new();
    flatten(&root, "", 0, collapsed, &mut rows);
    rows
}

fn flatten(node: &DirNode, parent_path: &str, depth: usize, collapsed: &HashSet<String>, rows: &mut Vec<TreeRow>) {
    for (name, child) in &node.dirs {
        let mut label = name.clone();
        let mut path = format!("{}{}", parent_path, name);
        let mut child = child;
        // fold the chain: a folder with no file and exactly one folder is joined with it
        while child.files.is_empty() && child.dirs.len() == 1 {
            let (name, next) = child.dirs.iter().next().unwrap();
            label.push('/');
            label.push_str(name);
            path.push('/');
            path.push_str(name);
            child = next;
        }

        let is_collapsed = collapsed.contains(&path);
        rows.push(TreeRow {
            depth,
            label: format!("{}/", label),
            kind: TreeRowKind::Dir { path: path.clone(), collapsed: is_collapsed },
        });
        if !is_collapsed {
            flatten(child, &format!("{}/", path), depth + 1, collapsed, rows);
        }
    }

    for (name, status) in &node.files {
        let path = format!("{}{}", parent_path, name);
        rows.push(TreeRow { depth, label: name.clone(), kind: TreeRowKind::File { status: status.clone(), path } });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str) -> RevisionEntry {
        RevisionEntry::new(name.into(), FileStatus::Modified)
    }

    fn labels(rows: &[TreeRow]) -> Vec<String> {
        rows.iter().map(|r| format!("{}{}", "  ".repeat(r.depth), r.label)).collect()
    }

    #[test]
    fn folds_single_folder_chains_and_sorts() {
        let entries = [entry("a/b/c/x.c"), entry("a/b/c/y.c"), entry("top.c"), entry("d/e.c"), entry("d/sub/f.c")];
        let rows = build_rows(&entries, &HashSet::new());
        assert_eq!(labels(&rows), ["a/b/c/", "  x.c", "  y.c", "d/", "  sub/", "    f.c", "  e.c", "top.c"]);
    }

    #[test]
    fn collapsed_folder_hides_its_content() {
        let entries = [entry("a/b/x.c"), entry("a/y.c")];
        let mut collapsed = HashSet::new();
        collapsed.insert("a".to_owned());
        let rows = build_rows(&entries, &collapsed);
        assert_eq!(labels(&rows), ["a/"]);
    }
}
