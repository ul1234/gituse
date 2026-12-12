use std::{
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{Arc, OnceLock},
};

use crate::mode::{fuzzy_matches, FilterEntry};

pub mod git;
pub mod pull_request;

pub type BackendResult<T> = std::result::Result<T, String>;

/// Branch that holds the shared history (tot). The "mine" view of the workspace hides every
/// commit that is already reachable from it, and the merge commits that brought it in.
/// This is the cue branch when the repository has it, else the default branch of the remote
/// ("origin/HEAD", git log takes it as a branch name), else None: any other repository has no
/// such branch, and then the "mine" view is the whole history. Found once, the branches do not
/// change while the program runs.
pub fn base_branch() -> Option<&'static str> {
    const CANDIDATES: &[&str] = &["origin/lte_cue_system_int", "origin/HEAD"];

    static BASE: OnceLock<Option<&'static str>> = OnceLock::new();
    *BASE.get_or_init(|| {
        CANDIDATES.iter().copied().find(|name| {
            let commit = format!("{}^{{commit}}", name);
            Process::spawn("git", &["rev-parse", "--verify", "--quiet", &commit]).and_then(Process::wait).is_ok()
        })
    })
}

/// How the patch of a file is made.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct DiffOptions {
    /// Leave out the lines that differ in white space only.
    pub ignore_space: bool,
    /// The whole file, not only the lines around the changes.
    pub full_file: bool,
}

impl DiffOptions {
    /// The arguments of "git diff" and "git show" that make these options.
    pub fn args(&self) -> Vec<&'static str> {
        let mut args = Vec::new();
        if self.ignore_space {
            args.push("-w");
        }
        // a context longer than any file is the whole file
        if self.full_file {
            args.push("--unified=1000000");
        }
        args
    }
}

/// What the list of commits is about.
#[derive(Clone, PartialEq, Eq, Default, Debug)]
pub enum LogScope {
    /// Every commit.
    #[default]
    Whole,
    /// The commits that changed a file, renames of it followed.
    File(String),
    /// The commits that changed one line of a file. The line is counted in the file as it is in the
    /// revision `from`, and the commits are those that lead to it.
    Line { path: String, line: u32, from: String },
}

/// Hash of the virtual first entry of the commit list, the uncommitted changes. It is no hex, so
/// it can not be the hash of a commit.
const WORKTREE_HASH: &str = "worktree";

/// Two states of the repository to compare. The file list and the file diffs are made for one.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub enum DiffSource {
    /// A commit against its first parent.
    Commit(String),
    /// What changed from the commit `from` (its own changes included) up to the revision `to`.
    /// With `hide` set (a branch), only the files of the commits from `from` to `to`, not in
    /// `hide` and no merges are listed: the commits of the "mine" list. The changes that came in
    /// from `hide` with a merge are left out.
    Range { from: String, to: String, hide: Option<&'static str> },
    /// The working tree (staged, unstaged and new files) against the state before the commit
    /// `from`, HEAD when `from` is None. `hide` as for `Range`.
    Worktree { from: Option<String>, hide: Option<&'static str> },
}
impl DiffSource {
    pub fn is_worktree(&self) -> bool {
        matches!(self, Self::Worktree { .. })
    }

    /// The revision of the newer side, None for the working tree.
    pub fn new_revision(&self) -> Option<&str> {
        match self {
            Self::Commit(hash) => Some(hash),
            Self::Range { to, .. } => Some(to),
            Self::Worktree { .. } => None,
        }
    }

    /// The revision of the older side: the state before the first commit of the source.
    pub fn old_revision(&self) -> String {
        match self {
            Self::Commit(hash) => format!("{}^", hash),
            Self::Range { from, .. } | Self::Worktree { from: Some(from), .. } => format!("{}^", from),
            Self::Worktree { from: None, .. } => "HEAD".to_owned(),
        }
    }
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum FileStatus {
    Modified,
    Added,
    Deleted,
    Renamed,
    Untracked,
    Copied,
    Unmerged,
    _Missing,
    _Ignored,
    Clean,
    Unknown(String),
}
impl FileStatus {
    pub const fn max_len() -> usize {
        9
    }

    /// One character for the status, as in "git status --short".
    pub fn letter(&self) -> char {
        match self {
            Self::Modified => 'M',
            Self::Added => 'A',
            Self::Deleted => 'D',
            Self::Renamed => 'R',
            Self::Untracked => '?',
            Self::Copied => 'C',
            Self::Unmerged => 'U',
            Self::_Missing => '!',
            Self::_Ignored => 'I',
            Self::Clean => ' ',
            Self::Unknown(_) => '?',
        }
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::Modified => "modified",
            Self::Added => "added",
            Self::Deleted => "deleted",
            Self::Renamed => "renamed",
            Self::Untracked => "untracked",
            Self::Copied => "copied",
            Self::Unmerged => "unmerged",
            Self::_Missing => "missing",
            Self::_Ignored => "ignored",
            Self::Clean => "clean",
            Self::Unknown(status) => {
                if status.len() > Self::max_len() {
                    &status[..Self::max_len()]
                } else {
                    status
                }
            }
        }
    }
}

pub struct StatusInfo {
    pub header: String,
    pub entries: Vec<RevisionEntry>,
}

pub struct RevisionInfo {
    pub message: String,
    pub entries: Vec<RevisionEntry>,
}

#[derive(Clone, Debug)]
pub struct RevisionEntry {
    pub selected: bool,
    pub name: String,
    pub status: FileStatus,
}
impl RevisionEntry {
    pub fn new(name: String, status: FileStatus) -> Self {
        Self { selected: false, name, status }
    }
}
impl FilterEntry for RevisionEntry {
    fn fuzzy_matches(&self, pattern: &str) -> bool {
        fuzzy_matches(&self.name, pattern)
    }
}

#[derive(Debug, Clone)]
pub struct LogEntry {
    pub graph: String,
    pub hash: String,
    pub date: String,
    pub author: String,
    pub refs: String,
    pub message: String,
}
impl LogEntry {
    /// The entry that stands for the uncommitted changes, on top of the commit list.
    pub fn worktree() -> Self {
        Self {
            graph: String::new(),
            hash: WORKTREE_HASH.to_owned(),
            date: String::new(),
            author: String::new(),
            refs: String::new(),
            message: "uncommitted changes".to_owned(),
        }
    }

    pub fn is_worktree(&self) -> bool {
        self.hash == WORKTREE_HASH
    }
}
impl FilterEntry for LogEntry {
    fn fuzzy_matches(&self, pattern: &str) -> bool {
        fuzzy_matches(&self.message, pattern)
            || fuzzy_matches(&self.refs, pattern)
            || fuzzy_matches(&self.author, pattern)
            || fuzzy_matches(&self.date, pattern)
            || fuzzy_matches(&self.hash, pattern)
    }
}

#[derive(Clone, Debug)]
pub struct BranchEntry {
    pub name: String,
    pub checked_out: bool,
}
impl FilterEntry for BranchEntry {
    fn fuzzy_matches(&self, pattern: &str) -> bool {
        fuzzy_matches(&self.name, pattern)
    }
}

#[derive(Clone, Debug)]
pub struct TagEntry {
    pub name: String,
}
impl FilterEntry for TagEntry {
    fn fuzzy_matches(&self, pattern: &str) -> bool {
        fuzzy_matches(&self.name, pattern)
    }
}

#[derive(Clone, Debug)]
pub struct StashEntry {
    pub id: usize,
    pub branch: String,
    pub message: String,
}
impl FilterEntry for StashEntry {
    fn fuzzy_matches(&self, pattern: &str) -> bool {
        fuzzy_matches(&self.branch, pattern) || fuzzy_matches(&self.message, pattern)
    }
}

pub trait Backend: 'static + Send + Sync {
    fn status(&self) -> BackendResult<StatusInfo>;
    fn commit(&self, message: &str, entries: &[RevisionEntry], amend: bool) -> BackendResult<()>;
    fn discard(&self, entries: &[RevisionEntry]) -> BackendResult<()>;
    fn diff(&self, revision: Option<&str>, entries: &[RevisionEntry]) -> BackendResult<String>;
    fn resolve_taking_ours(&self, entries: &[RevisionEntry]) -> BackendResult<()>;
    fn resolve_taking_theirs(&self, entries: &[RevisionEntry]) -> BackendResult<()>;

    fn log(&self, start: usize, len: usize) -> BackendResult<(usize, Vec<LogEntry>)>;
    /// Same as `log`, but with `base` set only the commits that are in HEAD and not in `base`
    /// are listed, without merge commits and without the graph. With a `scope` that is not the
    /// whole history it is the same: only the commits of the scope are listed.
    fn log_since(
        &self,
        start: usize,
        len: usize,
        base: Option<&str>,
        scope: &LogScope,
    ) -> BackendResult<(usize, Vec<LogEntry>)>;
    fn checkout(&self, revision: &str) -> BackendResult<()>;
    fn merge(&self, revision: &str) -> BackendResult<()>;
    fn fetch(&self) -> BackendResult<()>;
    fn pull(&self) -> BackendResult<()>;
    fn push(&self) -> BackendResult<()>;
    fn push_gerrit(&self) -> BackendResult<()>;
    fn reset(&self, revision: &str) -> BackendResult<()>;

    fn stash(&self, message: &str, entries: &[RevisionEntry]) -> BackendResult<()>;
    fn stash_list(&self) -> BackendResult<Vec<StashEntry>>;
    fn stash_pop(&self, id: usize) -> BackendResult<()>;
    fn stash_show(&self, id: usize) -> BackendResult<String>;
    fn stash_diff(&self, id: usize) -> BackendResult<String>;
    fn stash_drop(&self, id: usize) -> BackendResult<()>;

    fn revision_details(&self, revision: &str) -> BackendResult<RevisionInfo>;
    /// Files that differ in `source` (for a commit, against its first parent).
    fn changed_files(&self, source: &DiffSource) -> BackendResult<Vec<RevisionEntry>>;
    /// Patch of one of those files.
    /// `untracked` is for a new file of the working tree that git does not know yet.
    fn file_diff(&self, source: &DiffSource, path: &str, untracked: bool, options: DiffOptions) -> BackendResult<String>;
    /// The text of a file as it is in a revision.
    fn file_at(&self, revision: &str, path: &str) -> BackendResult<String>;
    /// The full hash of a revision.
    fn full_hash(&self, revision: &str) -> BackendResult<String>;
    /// The URL of the remote the repository comes from.
    fn remote_url(&self) -> BackendResult<String>;

    fn branches(&self) -> BackendResult<Vec<BranchEntry>>;
    fn new_branch(&self, name: &str) -> BackendResult<()>;
    fn delete_branch(&self, name: &str, force: bool) -> BackendResult<()>;

    fn tags(&self) -> BackendResult<Vec<TagEntry>>;
    fn new_tag(&self, name: &str) -> BackendResult<()>;
    fn delete_tag(&self, name: &str) -> BackendResult<()>;
}

pub struct Process(Child);
impl Process {
    pub fn spawn(command_name: &str, args: &[&str]) -> BackendResult<Self> {
        let mut command = Command::new(command_name);
        command.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());

        match command.spawn() {
            Ok(child) => Ok(Self(child)),
            Err(error) => Err(format!("could not spawn process '{}': {}", command_name, error)),
        }
    }

    pub fn wait(self) -> BackendResult<String> {
        self.wait_for(&[0])
    }

    /// Same as `wait` for "git diff --no-index", which exits with 1 when the files differ.
    pub fn wait_diff(self) -> BackendResult<String> {
        self.wait_for(&[0, 1])
    }

    fn wait_for(self, success_codes: &[i32]) -> BackendResult<String> {
        let output = match self.0.wait_with_output() {
            Ok(output) => output,
            Err(error) => return Err(format!("could not wait for process: {}", error)),
        };

        if output.status.code().map_or(false, |code| success_codes.contains(&code)) {
            // the output is moved, not copied, when it is valid UTF-8 (a diff can be big)
            Ok(match String::from_utf8(output.stdout) {
                Ok(text) => text,
                Err(error) => String::from_utf8_lossy(error.as_bytes()).into_owned(),
            })
        } else {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            let mut error = String::new();
            error.push_str(&stdout);
            error.push('\n');
            error.push_str(&stderr);
            Err(error)
        }
    }
}

pub fn backend_from_current_repository() -> Option<(PathBuf, Arc<dyn Backend>)> {
    if let Some((root, git)) = git::Git::try_new() {
        Some((root, Arc::new(git)))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diff_options_make_git_arguments() {
        assert_eq!(DiffOptions { ignore_space: false, full_file: false }.args(), Vec::<&str>::new());
        assert_eq!(DiffOptions { ignore_space: true, full_file: false }.args(), ["-w"]);
        assert_eq!(DiffOptions { ignore_space: true, full_file: true }.args(), ["-w", "--unified=1000000"]);
    }
}
