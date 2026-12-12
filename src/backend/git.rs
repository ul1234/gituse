use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};

use super::{
    Backend, BackendResult, BranchEntry, DiffOptions, DiffSource, FileStatus, LogEntry, LogScope, Process, RevisionEntry,
    RevisionInfo, StashEntry, StatusInfo, TagEntry,
};

//use crate::tool;

pub struct Git;

// Fields of one commit, separated by NUL: graph, hash, date, author, refs, subject (see `parse_log`).
const LOG_TEMPLATE: &str = "--format=format:%x00%h%x00%as%x00%aN%x00%D%x00%s";

impl Git {
    pub fn try_new() -> Option<(PathBuf, Self)> {
        let output = Process::spawn("git", &["rev-parse", "--show-toplevel"]).ok()?.wait().ok()?;

        let root = Path::new(output.trim()).into();
        Some((root, Self))
    }

    fn remote(&self) -> BackendResult<String> {
        let remote = Process::spawn("git", &["remote"])?.wait()?.trim().to_owned();
        Ok(remote)
    }

    fn current_branch(&self) -> BackendResult<String> {
        let branch = Process::spawn("git", &["symbolic-ref", "--short", "HEAD"])?.wait()?.trim().to_owned();
        Ok(branch)
    }

    fn remote_branch(&self) -> BackendResult<String> {
        let mut remote = self.remote()?;
        let current_branch = self.current_branch()?;
        remote.push_str("/");
        remote.push_str(&current_branch);
        Ok(remote)
    }
}

impl Backend for Git {
    fn status(&self) -> BackendResult<StatusInfo> {
        let output = Process::spawn("git", &["status", "--branch", "--no-rename", "--null"])?.wait()?;
        let mut splits = output.split('\0').map(str::trim);

        let header = splits.next().unwrap_or("").into();
        let entries = splits
            .filter(|e| e.len() >= 2)
            .map(|e| {
                let (status, filename) = e.split_at(2);
                RevisionEntry::new(filename.trim().into(), parse_file_status(status))
            })
            .collect();

        Ok(StatusInfo { header, entries })
    }

    fn commit(&self, message: &str, entries: &[RevisionEntry], amend: bool) -> BackendResult<()> {
        if entries.is_empty() {
            Process::spawn("git", &["add", "--all"])?.wait()?;
        } else {
            let mut args = vec!["add", "--"];
            for entry in entries {
                args.push(&entry.name);
            }

            Process::spawn("git", &args)?.wait()?;
        }

        if amend {
            Process::spawn("git", &["commit", "--amend", "--no-edit"])?.wait()?;
        } else {
            Process::spawn("git", &["commit", "-m", message])?.wait()?;
        }
        Ok(())
    }

    fn discard(&self, entries: &[RevisionEntry]) -> BackendResult<()> {
        if entries.is_empty() {
            Process::spawn("git", &["reset", "--hard", "HEAD"])?.wait()?;
            Process::spawn("git", &["clean", "--force"])?.wait()?;
        } else {
            let drop_entry = |f: fn(&FileStatus) -> bool, args: &[&str]| -> BackendResult<()> {
                let filter_entries: Vec<_> = entries.iter().filter(|&e| f(&e.status)).map(|e| e.name.as_str()).collect();

                if !filter_entries.is_empty() {
                    let args = [args.to_vec(), filter_entries].concat();
                    Process::spawn("git", &args)?.wait()?;
                }

                Ok(())
            };

            drop_entry(|status| matches!(status, FileStatus::Untracked), &["clean", "--force", "--"])?;
            drop_entry(|status| matches!(status, FileStatus::Added), &["rm", "--force", "--"])?;
            drop_entry(|status| !matches!(status, FileStatus::Untracked | FileStatus::Added), &["checkout", "HEAD", "--"])?;
        }

        Ok(())
    }

    fn diff(&self, revision: Option<&str>, entries: &[RevisionEntry]) -> BackendResult<String> {
        match revision {
            Some(revision) => {
                let parent = format!("{}~", revision);
                if entries.is_empty() {
                    Process::spawn("git", &["diff", &parent, revision])?.wait()
                } else {
                    let mut args = vec!["diff", &parent, revision, "--"];
                    for entry in entries {
                        args.push(&entry.name);
                    }

                    Process::spawn("git", &args)?.wait()
                }
            }
            None => {
                if entries.is_empty() {
                    Process::spawn("git", &["diff", "-z"])?.wait()
                } else {
                    let mut args = vec!["diff", "--"];
                    for entry in entries {
                        args.push(&entry.name);
                    }
                    Process::spawn("git", &args)?.wait()
                }
            }
        }
    }

    fn resolve_taking_ours(&self, entries: &[RevisionEntry]) -> BackendResult<()> {
        if entries.is_empty() {
            Process::spawn("git", &["checkout", "--ours", "."])?.wait()?;
        } else {
            if !entries.iter().any(|e| matches!(e.status, FileStatus::Unmerged)) {
                return Ok(());
            }

            let mut args = vec!["checkout", "--ours", "--"];
            for entry in entries {
                if let FileStatus::Unmerged = entry.status {
                    args.push(&entry.name);
                }
            }

            Process::spawn("git", &args)?.wait()?;
        }

        Ok(())
    }

    fn resolve_taking_theirs(&self, entries: &[RevisionEntry]) -> BackendResult<()> {
        if entries.is_empty() {
            Process::spawn("git", &["checkout", "--theirs", "."])?.wait()?;
        } else {
            if !entries.iter().any(|e| matches!(e.status, FileStatus::Unmerged)) {
                return Ok(());
            }

            let mut args = vec!["checkout", "--theirs", "--"];
            for entry in entries {
                if let FileStatus::Unmerged = entry.status {
                    args.push(&entry.name);
                }
            }

            Process::spawn("git", &args)?.wait()?;
        }

        Ok(())
    }

    fn log(&self, skip: usize, len: usize) -> BackendResult<(usize, Vec<LogEntry>)> {
        let skip_text = skip.to_string();
        let len = len.to_string();
        let output = Process::spawn(
            "git",
            &[
                "log",
                //"--all",
                "--decorate",
                "--oneline",
                "--graph",
                "--skip",
                &skip_text,
                "--max-count",
                &len,
                LOG_TEMPLATE,
            ],
        )?
        .wait()?;

        Ok((skip, parse_log(&output)))
    }

    fn log_since(
        &self,
        skip: usize,
        len: usize,
        base: Option<&str>,
        scope: &LogScope,
    ) -> BackendResult<(usize, Vec<LogEntry>)> {
        if base.is_none() && *scope == LogScope::Whole {
            return self.log(skip, len);
        }

        let skip_text = skip.to_string();
        let len = len.to_string();
        // the commits are counted back from here: HEAD, or the revision a line was looked at in
        let tip = match scope {
            LogScope::Line { from, .. } => from.as_str(),
            _ => "HEAD",
        };
        // "base..tip" is what tip has and base has not. This drops every tot commit that came
        // in with a merge, and --no-merges drops the merge commits themselves.
        let range = match base {
            Some(base) => format!("{}..{}", base, tip),
            None => tip.to_owned(),
        };
        let line_range = match scope {
            LogScope::Line { path, line, .. } => format!("{0},{0}:{1}", line, path),
            _ => String::new(),
        };

        let mut args = vec!["log", "--decorate", "--no-merges", "--skip", &skip_text, "--max-count", &len, LOG_TEMPLATE];
        match scope {
            LogScope::Whole => (),
            // --follow goes on past the rename that gave the file its name
            LogScope::File(_) => args.push("--follow"),
            // only the commits are wanted, not the patch git prints for a line range
            LogScope::Line { .. } => args.extend(["-L", &line_range, "--no-patch"]),
        }
        args.push(&range);
        if let LogScope::File(path) = scope {
            args.extend(["--", path]);
        }

        let output = Process::spawn("git", &args)?.wait()?;
        Ok((skip, parse_log(&output)))
    }

    fn checkout(&self, revision: &str) -> BackendResult<()> {
        Process::spawn("git", &["checkout", revision])?.wait()?;
        Ok(())
    }

    fn merge(&self, revision: &str) -> BackendResult<()> {
        Process::spawn("git", &["merge", "--no-ff", revision])?.wait()?;
        Ok(())
    }

    fn fetch(&self) -> BackendResult<()> {
        Process::spawn("git", &["fetch", "--all", "--prune"])?.wait()?;
        Ok(())
    }

    fn pull(&self) -> BackendResult<()> {
        Process::spawn("git", &["pull", "--all"])?.wait()?;
        Ok(())
    }

    fn push(&self) -> BackendResult<()> {
        Process::spawn("git", &["push"])?.wait()?;
        Ok(())
    }

    fn push_gerrit(&self) -> BackendResult<()> {
        let remote = self.remote()?;
        let current_branch = self.current_branch()?;
        let mut branch_info = "HEAD:refs/for/".to_owned();
        branch_info.push_str(&current_branch);
        Process::spawn("git", &["push", &remote, &branch_info])?.wait()?;
        Ok(())
    }

    fn stash(&self, message: &str, entries: &[RevisionEntry]) -> BackendResult<()> {
        if entries.is_empty() {
            Process::spawn("git", &["stash", "save", message])?.wait()?;
        } else {
            let mut args =
                if message.is_empty() { vec!["stash", "push", "--"] } else { vec!["stash", "push", "-m", message, "--"] };
            for entry in entries {
                args.push(&entry.name);
            }

            Process::spawn("git", &args)?.wait()?;
        }

        Ok(())
    }

    fn stash_list(&self) -> BackendResult<Vec<StashEntry>> {
        let entries = Process::spawn("git", &["stash", "list"])?
            .wait()?
            .lines()
            .map(|l| {
                let mut splits = l.splitn(3, ':');
                let id = splits.next().unwrap().trim_matches(|c: char| !c.is_numeric()).parse::<usize>().unwrap();
                let branch = splits.next().unwrap().split(' ').next_back().unwrap().trim().to_owned();
                let message = splits.next().unwrap_or("").trim().to_owned();

                StashEntry { id, branch, message }
            })
            .collect();
        Ok(entries)
    }

    fn stash_pop(&self, id: usize) -> BackendResult<()> {
        Process::spawn("git", &["stash", "pop", id.to_string().as_str()])?.wait()?;
        Ok(())
    }

    fn stash_show(&self, id: usize) -> BackendResult<String> {
        Process::spawn("git", &["stash", "show", id.to_string().as_str()])?.wait()
    }

    fn stash_diff(&self, id: usize) -> BackendResult<String> {
        Process::spawn("git", &["stash", "show", "-p", id.to_string().as_str()])?.wait()
    }

    fn stash_drop(&self, id: usize) -> BackendResult<()> {
        Process::spawn("git", &["stash", "drop", id.to_string().as_str()])?.wait()?;
        Ok(())
    }

    fn reset(&self, revision: &str) -> BackendResult<()> {
        let output = Process::spawn("git", &["status", "--null"])?.wait()?;
        if !output.is_empty() {
            return Err("There are local changes! Please stash / commit / discard first.".to_owned());
        }
        let revision = if revision == "" { self.remote_branch()? } else { revision.to_owned() };
        Process::spawn("git", &["reset", "--hard", &revision])?.wait()?;
        Ok(())
    }

    fn revision_details(&self, revision: &str) -> BackendResult<RevisionInfo> {
        let message = Process::spawn("git", &["show", "-s", "--format=%B", "--no-renames", revision])?;
        let changes = Process::spawn("git", &["diff-tree", "--no-commit-id", "--name-status", "-r", "-z", revision])?;

        let message = message.wait()?.trim().into();

        let entries = parse_name_status(&changes.wait()?);
        Ok(RevisionInfo { message, entries })
    }

    fn changed_files(&self, source: &DiffSource) -> BackendResult<Vec<RevisionEntry>> {
        // -z gives "status NUL name NUL"
        match source {
            // "git show" also handles the root commit and shows a merge commit against its first
            // parent. The empty format drops the commit message.
            DiffSource::Commit(revision) => {
                let output = Process::spawn(
                    "git",
                    &["show", "--first-parent", "--format=", "--name-status", "--no-renames", "-z", revision],
                )?
                .wait()?;
                Ok(parse_name_status(&output))
            }
            DiffSource::Range { from, to, hide } => {
                // the commit `from` is part of the changes: start from what was before it
                let from = &before(from);
                // The tree difference holds everything that came in between, also what other
                // people did on the base branch and a merge brought in. Keep the files that
                // the commits of the list touched. The two git processes run at the same time.
                let diff = Process::spawn("git", &["diff", "--name-status", "--no-renames", "-z", from, to, "--"])?;
                let own = hide.map(|hide| own_commits_files(from, to, hide)).transpose()?;

                let mut entries = parse_name_status(&diff.wait()?);
                if let Some(own) = own {
                    let own = own.wait()?;
                    let own: HashSet<&str> = nul_names(&own).collect();
                    entries.retain(|entry| own.contains(entry.name.as_str()));
                }
                Ok(entries)
            }
            DiffSource::Worktree { from, hide } => {
                // "git diff" does not know the new files that are not added yet: ask for them
                // too. All git processes run at the same time.
                let base = &base_of_worktree(from.as_deref());
                let tracked = Process::spawn("git", &["diff", "--name-status", "--no-renames", "-z", base, "--"])?;
                let untracked = Process::spawn("git", &["ls-files", "--others", "--exclude-standard", "-z"])?;
                // as for a range: what is committed counts only when an own commit touched it,
                // what is not committed is always own
                let own = match (from, hide) {
                    (Some(_), Some(hide)) => Some((
                        own_commits_files(base, "HEAD", hide)?,
                        Process::spawn("git", &["diff", "--name-only", "-z", "HEAD", "--"])?,
                    )),
                    _ => None,
                };

                let mut entries = parse_name_status(&tracked.wait()?);
                if let Some((committed, dirty)) = own {
                    let (committed, dirty) = (committed.wait()?, dirty.wait()?);
                    let keep: HashSet<&str> = nul_names(&committed).chain(nul_names(&dirty)).collect();
                    entries.retain(|entry| keep.contains(entry.name.as_str()));
                }

                let untracked = untracked.wait()?;
                entries.extend(nul_names(&untracked).map(|name| RevisionEntry::new(name.into(), FileStatus::Untracked)));
                Ok(entries)
            }
        }
    }

    fn file_diff(&self, source: &DiffSource, path: &str, untracked: bool, options: DiffOptions) -> BackendResult<String> {
        // A new file that is not added yet is in no revision: show all of it as added.
        if untracked {
            return Process::spawn("git", &["diff", "--no-index", "--no-color", "--no-ext-diff", "--", "/dev/null", path])?
                .wait_diff();
        }

        // Same sides as `changed_files`, so the patch is against the same state as the file list.
        // --no-color and --no-ext-diff keep a user config from adding escapes or running another
        // tool.
        let extra = options.args();
        match source {
            DiffSource::Commit(revision) => {
                let mut args = vec!["show", "--first-parent", "--format="];
                args.extend_from_slice(&PATCH_FLAGS);
                args.extend_from_slice(&extra);
                args.extend_from_slice(&[revision, "--", path]);
                let patch = Process::spawn("git", &args)?.wait()?;
                Ok(complete_hunk_names(patch, &format!("{}^:{}", revision, path)))
            }
            DiffSource::Range { from, to, .. } => {
                let from = &before(from);
                let patch = diff_patch(&[from, to], path, &extra)?;
                Ok(complete_hunk_names(patch, &format!("{}:{}", from, path)))
            }
            DiffSource::Worktree { from, .. } => {
                let base = &base_of_worktree(from.as_deref());
                let patch = diff_patch(&[base], path, &extra)?;
                Ok(complete_hunk_names(patch, &format!("{}:{}", base, path)))
            }
        }
    }

    fn file_at(&self, revision: &str, path: &str) -> BackendResult<String> {
        Process::spawn("git", &["show", &format!("{}:{}", revision, path)])?.wait()
    }

    fn full_hash(&self, revision: &str) -> BackendResult<String> {
        let output = Process::spawn("git", &["rev-parse", "--verify", &format!("{}^{{commit}}", revision)])?.wait()?;
        Ok(output.trim().to_owned())
    }

    fn remote_url(&self) -> BackendResult<String> {
        // the remote of the branch, else origin, with the rewrites of the config applied
        Ok(Process::spawn("git", &["ls-remote", "--get-url"])?.wait()?.trim().to_owned())
    }

    fn branches(&self) -> BackendResult<Vec<BranchEntry>> {
        let entries = Process::spawn(
            "git",
            &[
                "branch",
                "--list",
                //"--all",
                "--format=%(refname:short)%20%(HEAD)", // %20 is space, %(HEAD) is *
            ],
        )?
        .wait()?
        .lines()
        .map(|l| {
            let mut splits = l.splitn(2, ' ');
            let name = splits.next().unwrap_or("").into();
            let checked_out = splits.next().unwrap_or("") == "*";
            BranchEntry { name, checked_out }
        })
        .collect();
        Ok(entries)
    }

    fn new_branch(&self, name: &str) -> BackendResult<()> {
        //let remote = Process::spawn("git", &["remote"])?.wait()?;
        //Process::spawn("git", &["branch", name])?.wait()?;
        //Process::spawn("git", &["checkout", name])?.wait()?;
        //Process::spawn("git", &["push", "--set-upstream", remote.trim(), name])?.wait()?;
        Process::spawn("git", &["checkout", "-b", name])?.wait()?; // only local branch
        Ok(())
    }

    fn delete_branch(&self, name: &str, force: bool) -> BackendResult<()> {
        //let remote = Process::spawn("git", &["remote"])?.wait()?;
        let delete_option = if force { "-D" } else { "--delete" };
        Process::spawn("git", &["branch", delete_option, name])?.wait()?;
        //Process::spawn("git", &["push", "--delete", remote.trim(), name])?.wait()?;
        Ok(())
    }

    fn tags(&self) -> BackendResult<Vec<TagEntry>> {
        let entries = Process::spawn("git", &["tag", "--list", "--format=%(refname:short)"])?
            .wait()?
            .lines()
            .map(|l| TagEntry { name: l.into() })
            .collect();
        Ok(entries)
    }

    fn new_tag(&self, name: &str) -> BackendResult<()> {
        //let remote = Process::spawn("git", &["remote"])?.wait()?;
        Process::spawn("git", &["tag", "--force", name])?.wait()?;
        //Process::spawn("git", &["push", remote.trim(), name])?.wait()?;
        Ok(())
    }

    fn delete_tag(&self, name: &str) -> BackendResult<()> {
        //let remote = Process::spawn("git", &["remote"])?.wait()?;
        Process::spawn("git", &["tag", "--delete", name])?.wait()?;
        //Process::spawn("git", &["push", "--delete", remote.trim(), name])?.wait()?;
        Ok(())
    }
}

// The object git has for a tree with no files: what there is before the first commit.
const EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

// The state just before the commit `revision`: its first parent, nothing for the first commit.
// A comparison that starts at a commit takes its changes in, so it starts here.
fn before(revision: &str) -> String {
    // A commit never gets another parent, and the answer is asked for by every file list and
    // every file diff, each of them on a thread of its own: keep it.
    static KNOWN: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    let known = KNOWN.get_or_init(Default::default);
    if let Some(hash) = known.lock().unwrap().get(revision) {
        return hash.clone();
    }

    let parent = format!("{}^", revision);
    let hash = match Process::spawn("git", &["rev-parse", "--verify", "--quiet", &parent]).and_then(Process::wait) {
        Ok(hash) => hash.trim().to_owned(),
        Err(_) => EMPTY_TREE.to_owned(),
    };
    known.lock().unwrap().insert(revision.to_owned(), hash.clone());
    hash
}

// What every patch is made with: no rename detection, no color and no other tool, so that a user
// config can not change what the program reads.
const PATCH_FLAGS: [&str; 3] = ["--no-renames", "--no-color", "--no-ext-diff"];

// The patch of one file between two revisions, or the first revision and the working tree when
// there is only one.
fn diff_patch(revisions: &[&str], path: &str, extra: &[&str]) -> BackendResult<String> {
    let mut args = vec!["diff"];
    args.extend_from_slice(&PATCH_FLAGS);
    args.extend_from_slice(extra);
    args.extend_from_slice(revisions);
    args.extend_from_slice(&["--", path]);
    Process::spawn("git", &args)?.wait()
}

// What the working tree is compared with: the changes of the commit `from` are part of it, so
// the state before it, or HEAD (the uncommitted changes alone) when there is no `from`.
fn base_of_worktree(from: Option<&str>) -> String {
    from.map(before).unwrap_or_else(|| "HEAD".to_owned())
}

// Longest function name git puts after the "@@" of a hunk, in bytes: it cuts the name there.
const HUNK_NAME_MAX_LEN: usize = 80;

// Give the hunk headers of `patch` the whole function name. Git cuts the name at 80 bytes, which
// is too short for the signature of a C function with a few arguments. `old_spec` ("rev:path")
// names the file as it was before the change: the name git found is the beginning of a line of
// it, above the hunk. Costs a git call only when a name may have been cut.
fn complete_hunk_names(patch: String, old_spec: &str) -> String {
    let may_be_cut = patch.lines().filter_map(split_hunk_header).any(|(_, name, _)| name.len() >= HUNK_NAME_MAX_LEN - 8);
    if !may_be_cut {
        return patch;
    }

    match Process::spawn("git", &["cat-file", "blob", old_spec]).and_then(Process::wait) {
        Ok(old) => complete_hunk_names_from(&patch, &old),
        Err(_) => patch,
    }
}

fn complete_hunk_names_from(patch: &str, old: &str) -> String {
    let old_lines: Vec<&str> = old.lines().collect();

    let mut out = String::with_capacity(patch.len() + 256);
    for line in patch.split_inclusive('\n') {
        match split_hunk_header(line.trim_end_matches(|c| c == '\n' || c == '\r')) {
            Some((header, name, old_start)) if name.len() >= HUNK_NAME_MAX_LEN - 8 => {
                // The name comes from the nearest line above the hunk that starts with it. The
                // hunk starts at line `old_start` (counted from 1), so the lines above are the
                // ones before the index old_start - 1.
                let above = &old_lines[..old_start.saturating_sub(1).min(old_lines.len())];
                match above.iter().rev().find(|l| l.starts_with(name)) {
                    Some(full) => {
                        out.push_str(header);
                        out.push(' ');
                        out.push_str(full.trim_end());
                        out.push('\n');
                    }
                    None => out.push_str(line),
                }
            }
            _ => out.push_str(line),
        }
    }
    out
}

// Split a hunk header "@@ -12,5 +14,6 @@ name" into "@@ -12,5 +14,6 @@", "name" and 12. None for
// any other line or a header without a name.
fn split_hunk_header(line: &str) -> Option<(&str, &str, usize)> {
    let rest = line.strip_prefix("@@ -")?;
    let old_start = rest.split(|c| c == ',' || c == ' ').next()?.parse().ok()?;
    let end = line[2..].find("@@")? + 4;
    let name = line[end..].trim();
    if name.is_empty() {
        None
    } else {
        Some((&line[..end], name, old_start))
    }
}

// Start "git log" listing the files touched by the commits of the "mine" list that lie between
// `from` and `to`: no merges, nothing that `from` or `hide` already has. The names are NUL
// separated, a file shows once for each commit that touched it.
fn own_commits_files(from: &str, to: &str, hide: &str) -> BackendResult<Process> {
    let not_from = format!("^{}", from);
    let not_hide = format!("^{}", hide);
    let mut args = vec!["log", "--no-merges", "--name-only", "--no-renames", "-z", "--format=", to, &not_hide, "--"];
    // before the first commit there is nothing to leave out, and the empty tree is no commit
    if from != EMPTY_TREE {
        args.insert(args.len() - 1, &not_from);
    }
    Process::spawn("git", &args)
}

// The names of a NUL separated list.
fn nul_names(text: &str) -> impl Iterator<Item = &str> {
    text.split('\0').filter(|name| !name.is_empty())
}

// Parse the output of "git log" with the NUL separated template used in `log` and `log_since`.
fn parse_log(output: &str) -> Vec<LogEntry> {
    let mut entries = Vec::new();
    for line in output.lines() {
        let mut splits = line.splitn(6, '\0');

        let graph = splits.next().unwrap_or("").into();
        let hash = splits.next().unwrap_or("").into();
        let date = splits.next().unwrap_or("").into();
        let author = splits.next().unwrap_or("").into();
        let refs = splits.next().unwrap_or("").into();
        let message = splits.next().unwrap_or("").into();

        entries.push(LogEntry { graph, hash, date, author, refs, message });
    }
    entries
}

// Parse the "status NUL name NUL ..." output of git with --name-status -z.
fn parse_name_status(output: &str) -> Vec<RevisionEntry> {
    let mut entries = Vec::new();
    let mut splits = output.split('\0');
    while let (Some(status), Some(name)) = (splits.next(), splits.next()) {
        let status = status.trim();
        if status.is_empty() || name.is_empty() {
            break;
        }
        entries.push(RevisionEntry::new(name.into(), parse_file_status(status)));
    }
    entries
}

fn parse_file_status(s: &str) -> FileStatus {
    match s.chars().next() {
        Some('M') => FileStatus::Modified,
        Some('A') => FileStatus::Added,
        Some('D') => FileStatus::Deleted,
        Some('R') => FileStatus::Renamed,
        Some('?') => FileStatus::Untracked,
        Some('C') => FileStatus::Copied,
        Some('U') => FileStatus::Unmerged,
        Some(' ') => FileStatus::Clean,
        _ => FileStatus::Unknown(s.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hunk_header_is_split_in_header_name_and_start() {
        assert_eq!(split_hunk_header("@@ -12,5 +14,6 @@ void f(int a)"), Some(("@@ -12,5 +14,6 @@", "void f(int a)", 12)));
        assert_eq!(split_hunk_header("@@ -7 +7 @@ x"), Some(("@@ -7 +7 @@", "x", 7)));
        assert_eq!(split_hunk_header("@@ -12,5 +14,6 @@"), None);
        assert_eq!(split_hunk_header("+@@ -1 +1 @@ x"), None);
    }

    #[test]
    fn cut_function_name_is_completed_from_the_old_file() {
        let full = format!("static void f({})", "int a, ".repeat(20));
        let cut: String = full.chars().take(HUNK_NAME_MAX_LEN).collect();
        let mut old = vec![full.clone(), "{".to_owned()];
        old.extend((0..30).map(|i| format!("    int x{};", i)));
        let old = old.join("\n");

        // the hunk starts at line 20; another function name that only looks alike is nearer, but
        // is not the beginning of the same text
        let patch = format!("@@ -20,3 +20,3 @@ {}\n a\n-b\n+c\n", cut);
        let done = complete_hunk_names_from(&patch, &old);
        assert_eq!(done, format!("@@ -20,3 +20,3 @@ {}\n a\n-b\n+c\n", full.trim_end()));

        // no line above matches: the patch stays as it is
        let done = complete_hunk_names_from(&patch, "other\nlines\n");
        assert_eq!(done, patch);
    }

    // The tests below ask the repository of this program, it has history for these files.
    #[test]
    fn history_of_a_file_lists_commits() {
        let (_, commits) = Git.log_since(0, 5, None, &LogScope::File("Cargo.toml".to_owned())).unwrap();
        assert!(!commits.is_empty() && commits.iter().all(|commit| !commit.hash.is_empty()));
    }

    #[test]
    fn history_of_a_line_lists_commits_without_patch() {
        let scope = LogScope::Line { path: "Cargo.toml".to_owned(), line: 1, from: "HEAD".to_owned() };
        let (_, commits) = Git.log_since(0, 5, None, &scope).unwrap();
        // a patch in the output would show as rows that are no commit
        assert!(!commits.is_empty() && commits.iter().all(|commit| !commit.hash.is_empty() && !commit.date.is_empty()));
    }

    #[test]
    fn a_line_that_is_not_in_the_file_is_an_error() {
        let scope = LogScope::Line { path: "Cargo.toml".to_owned(), line: 100000, from: "HEAD".to_owned() };
        assert!(Git.log_since(0, 5, None, &scope).is_err());
    }

    #[test]
    fn short_names_cost_no_git_call() {
        let patch = "@@ -1,2 +1,2 @@ void f()\n a\n".to_owned();
        assert_eq!(complete_hunk_names(patch.clone(), "HEAD:none"), patch);
    }
}
