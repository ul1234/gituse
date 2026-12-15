use std::{
    collections::{HashMap, HashSet},
    fs,
    hash::Hash,
    ops::Deref,
    path::PathBuf,
    sync::Arc,
    thread,
};

use crate::{
    backend::{
        base_branch, pull_request, Backend, BackendResult, DiffOptions, DiffSource, FileStatus, LogEntry, LogScope,
        RevisionEntry,
    },
    mode::{
        file_diff::{parse_diff, Patch},
        file_tree::{build_rows, TreeRow, TreeRowKind},
        selection::Selection,
        *,
    },
    platform::{open_in_zed, open_url, open_zed_commit, open_zed_diff, set_clipboard_text, Key, MouseEvent, MouseKind},
    ui::{shown_char, text_width, Color, Drawer, Layout, Line, Rect, Span},
};

// Number of commits asked from git at once. The next page is loaded when the cursor reaches the
// last commit, so a long history costs nothing until the user scrolls down to it.
const PAGE_SIZE: usize = 100;

// Most commits whose file lists are kept. A merge or a mass rename can hold tens of thousands of
// files, so the cache is small: git lists the files of one commit fast, a miss is cheap.
const FILES_CACHE_MAX_LEN: usize = 50;

// The changed files of one commit. Shared, so that the copy of the mode kept in the history when
// another screen is entered does not copy the lists.
type Files = BackendResult<Arc<Vec<RevisionEntry>>>;

// Most diffs kept. They are bigger than the file lists, and git makes one in a blink.
const DIFF_CACHE_MAX_LEN: usize = 30;

// Rows a turn of the mouse wheel moves.
const WHEEL_ROWS: usize = 3;

// Cells the code moves with one press of Left or Right in the diff pane.
const HSCROLL_STEP: usize = 8;

// Rows at the bottom of the commit pane for the whole text of the commit under the cursor: a
// separator, the hash with the date and the author, and the rows of the message. The strip is
// left out when it would leave the list less than MIN_LIST_ROWS rows.
const DETAIL_ROWS: usize = 5;
const MIN_LIST_ROWS: usize = 5;

// A diff is identified by what is compared and the path of the file.
type DiffKey = (DiffSource, String);
type FileDiff = BackendResult<Arc<Patch>>;

pub enum Response {
    // A page of commits, and for the first page whether the working tree has uncommitted changes
    // (None for the pages that follow, they say nothing about it).
    Refresh(BackendResult<(usize, Vec<LogEntry>)>, Option<bool>),
    // the changed files of one source
    Files(DiffSource, BackendResult<Vec<RevisionEntry>>),
    // the diff of one file of one commit, made with these options
    Diff(DiffKey, DiffOptions, BackendResult<Patch>),
    // the text for the header, the answer of something that was asked from a thread
    Notice(String),
}

#[derive(Clone, Debug)]
enum WaitOperation {
    Refresh,
    Checkout,
    Merge,
    Fetch,
    Pull,
    Push,
    Reset,
}

#[derive(Clone, Debug)]
enum State {
    Idle,
    Waiting(WaitOperation),
}
impl Default for State {
    fn default() -> Self {
        Self::Idle
    }
}

// The pane that gets the keys.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Focus {
    Commits,
    Files,
    Diff,
}
// The panes, in the order they are drawn.
const PANES: [Focus; 3] = [Focus::Files, Focus::Commits, Focus::Diff];

impl Default for Focus {
    fn default() -> Self {
        Self::Commits
    }
}

// Text being selected with the mouse in a pane.
#[derive(Clone, Debug)]
struct Selecting {
    pane: Focus,
    selection: Selection,
    // the button is down
    dragging: bool,
    // the press was the second of a double click
    double: bool,
}

// The sideways scroll bar in the bottom border of the diff pane: a track `track` cells wide with a
// thumb on it. The code is scrolled from 0 to `max` cells, the thumb goes from the first cell to
// the last one it can take.
struct HBar {
    max: usize,
    track: usize,
    thumb: usize,
}
impl HBar {
    // None when there is nothing to scroll or no room for a bar. The track is as wide as the code
    // that is seen, so the thumb is as long a part of it as the code seen is of all of it.
    fn new(max: usize, track: usize) -> Option<Self> {
        if max == 0 || track < 2 {
            return None;
        }
        let thumb = (track * track / (track + max)).clamp(1, track - 1);
        Some(Self { max, track, thumb })
    }

    // The first cell of the thumb when the code is scrolled `hscroll` cells.
    fn thumb_start(&self, hscroll: usize) -> usize {
        let room = self.track - self.thumb;
        (hscroll.min(self.max) * room + self.max / 2) / self.max
    }

    // The scroll that puts the first cell of the thumb on `start`.
    fn hscroll_at(&self, start: usize) -> usize {
        let room = self.track - self.thumb;
        ((start.min(room) * self.max + room / 2) / room).min(self.max)
    }
}

/// The main screen: files on the left top, commits on the left bottom, the diff on the right.
/// The right pane shows the diff of the file under the cursor of the tree, or the details of the
/// commit when the cursor is not on a file.
#[derive(Default, Clone, Debug)]
pub struct Mode {
    state: State,
    focus: Focus,
    entries: Vec<LogEntry>,
    // error text of the last git call, shown instead of the commits
    error: String,
    select: SelectMenu,
    filter: Filter,
    // true: only my commits (not on the base branch, no merges), false: the whole history, which
    // is what the list starts with
    only_mine: bool,
    // what the commits are about: all of them, or those of one file or one line
    scope: LogScope,
    // true when git has no more commits to give, so the cursor at the end does not ask again
    all_loaded: bool,

    // hash of the commit marked as the base of a comparison: the files and diffs then show what
    // changed from it to the commit under the cursor
    marked: Option<String>,

    // changed files already known
    files_cache: HashMap<DiffSource, Files>,
    // source whose files git is being asked for. One request at a time: when a fast cursor
    // passes many commits only the one it stops on is asked for after the current answer.
    files_pending: Option<DiffSource>,
    // source the rows of the tree belong to, None when the tree is empty
    tree_source: Option<DiffSource>,
    // folders the user closed (full paths)
    collapsed: HashSet<String>,
    tree_rows: Vec<TreeRow>,
    file_select: SelectMenu,

    // diffs already known
    diff_cache: HashMap<DiffKey, FileDiff>,
    // diff git is being asked for, one at a time like the file lists
    diff_pending: Option<DiffKey>,
    // diff the right pane was last pointed at, to start from the top when it changes
    diff_shown: Option<DiffKey>,
    // first row of the diff that is drawn
    diff_scroll: usize,
    // cells of the code that are scrolled out on the left (long lines)
    diff_hscroll: usize,
    // true: one column like "git diff", false: old and new file side by side (what it starts with)
    unified: bool,
    // true: lines that differ in white space only are shown, false: they are left out (what it
    // starts with)
    show_space: bool,
    // true: the diff has the whole file, not only the lines around the changes
    full_file: bool,
    // true: only the diff is drawn, as large as the screen
    zoom: bool,
    // The line of the new file the view was at when the diff was made again with other options:
    // the view goes back to it when the new diff comes.
    keep_line: Option<u32>,
    // text searched for in the diff, it stays marked in the code until it is cleared with Esc
    search: ReadLine,
    // while the text is being typed: the row of the diff the search started from, Esc goes back
    // to it
    search_from: Option<usize>,
    // row of the diff the last jump went to (a match of the search, a hunk), the keys that jump
    // go on from it
    jump_row: Option<usize>,

    // text selected with the mouse, painted until the next key or press
    selecting: Option<Selecting>,
    // While the thumb of the sideways scroll bar is dragged: the cells between its first cell and
    // the place it was taken at, so that it does not jump under the mouse.
    bar_grab: Option<usize>,
    // what was done with the mouse that the user should know, shown in the header
    notice: String,
}
// What the list of commits is asked for.
#[derive(Clone)]
struct LogQuery {
    base: Option<&'static str>,
    scope: LogScope,
}

impl Mode {
    fn side_by_side(&self) -> bool {
        !self.unified
    }

    fn diff_options(&self) -> DiffOptions {
        DiffOptions { ignore_space: !self.show_space, full_file: self.full_file }
    }

    // How the panes lie on the screen.
    fn layout(&self, viewport_size: (u16, u16)) -> Layout {
        if self.zoom {
            Layout::zoomed(viewport_size)
        } else {
            Layout::new(viewport_size)
        }
    }

    fn query(&self) -> LogQuery {
        LogQuery { base: self.base(), scope: self.scope.clone() }
    }

    // Ask for the first page of the list again, after something changed what it shows.
    fn reload(&mut self, ctx: &ModeContext) {
        self.state = State::Waiting(WaitOperation::Refresh);
        self.entries.clear();
        self.error.clear();
        self.all_loaded = false;
        self.select = SelectMenu::default();
        self.filter.filter(self.entries.iter());
        request(ctx, self.query(), |_| Ok(()));
    }

    // The base branch to hide, None when the whole history is shown.
    fn base(&self) -> Option<&'static str> {
        if self.only_mine {
            base_branch()
        } else {
            None
        }
    }

    // Rows of the commit pane that can hold commits (the filter text takes one row).
    fn visible_height(&self, ctx: &ModeContext) -> usize {
        let rows = commit_list_height(self.layout(ctx.viewport_size).commits.inner_height());
        if self.filter.is_filtering() {
            rows.saturating_sub(1)
        } else {
            rows
        }
    }

    // 1 when the first row is the uncommitted changes, 0 when the working tree is clean (the row is
    // left out then) or nothing is loaded yet.
    fn worktree_rows(&self) -> usize {
        self.entries.first().map_or(0, |entry| entry.is_worktree() as usize)
    }

    fn selected_entry(&self) -> Option<&LogEntry> {
        self.filter.get_visible_index(self.select.cursor).map(|i| &self.entries[i])
    }

    // Hash of the commit under the cursor. The graph lines that git prints between commits have
    // no hash, they are not commits, and the uncommitted changes are no commit either.
    fn selected_commit(&self) -> Option<&str> {
        self.selected_entry().filter(|e| !e.is_worktree()).map(|e| e.hash.as_str()).filter(|hash| !hash.is_empty())
    }

    // What the file tree and the diff show for the row under the cursor: the commit alone, the
    // changes from the marked commit to it, or the uncommitted changes.
    fn selected_source(&self) -> Option<DiffSource> {
        let entry = self.selected_entry()?;
        if entry.is_worktree() {
            return Some(DiffSource::Worktree { from: self.marked.clone(), hide: self.base() });
        }

        let hash = self.selected_commit()?.to_owned();
        match &self.marked {
            Some(marked) if *marked != hash => Some(DiffSource::Range { from: marked.clone(), to: hash, hide: self.base() }),
            _ => Some(DiffSource::Commit(hash)),
        }
    }

    // Words for the title of the file pane: what the files are the changes of.
    fn source_label(&self) -> String {
        match self.selected_source() {
            Some(DiffSource::Range { from, to, .. }) => format!(" {}^..{}", from, to),
            Some(DiffSource::Worktree { from: None, .. }) => " uncommitted".to_owned(),
            Some(DiffSource::Worktree { from: Some(from), .. }) => format!(" {}^..uncommitted", from),
            _ => String::new(),
        }
    }

    // Background of the row under the cursor: it stays visible in a pane that has no focus, but dimmer.
    fn cursor_bg(&self, pane: Focus) -> Color {
        if self.focus == pane {
            Color::DarkMagenta
        } else {
            Color::DarkGray
        }
    }

    // The files the tree shows.
    fn tree_entries(&self) -> &[RevisionEntry] {
        match self.tree_source.as_ref().and_then(|source| self.files_cache.get(source)) {
            Some(Ok(entries)) => entries.as_slice(),
            _ => &[],
        }
    }

    fn clear_tree(&mut self) {
        self.tree_source = None;
        self.tree_rows.clear();
        self.file_select = SelectMenu::default();
    }

    fn rebuild_tree(&mut self) {
        let rows = build_rows(self.tree_entries(), &self.collapsed);
        self.tree_rows = rows;
        self.file_select.saturate_cursor(self.tree_rows.len());
    }

    // Close the folder when it is open, else open it.
    fn toggle_folder(&mut self, path: String) {
        if !self.collapsed.remove(&path) {
            self.collapsed.insert(path);
        }
        self.rebuild_tree();
    }

    // Forget what is known about the working tree, it changes while the program runs.
    fn forget_worktree(&mut self) {
        self.files_cache.retain(|source, _| !source.is_worktree());
        self.diff_cache.retain(|(source, _), _| !source.is_worktree());
    }

    // Keep the file tree in step with the row under the cursor: show its files when they are
    // known, else ask git for them.
    fn sync_files(&mut self, ctx: &ModeContext) {
        let source = match self.selected_source() {
            Some(source) => source,
            None => {
                self.clear_tree();
                return;
            }
        };

        if self.files_cache.contains_key(&source) {
            if self.tree_source.as_ref() != Some(&source) {
                self.tree_source = Some(source);
                self.collapsed.clear();
                self.file_select = SelectMenu::default();
                self.rebuild_tree();

                // start on the file the user is after when the commit has it, else on the first
                // file, so the diff pane has something to show at once
                let wanted = self.wanted_path(ctx);
                let is_wanted =
                    |row: &TreeRow| matches!(&row.kind, TreeRowKind::File { path, .. } if Some(path) == wanted.as_ref());
                let first_file = self.tree_rows.iter().position(|row| matches!(row.kind, TreeRowKind::File { .. }));
                self.file_select.cursor = self.tree_rows.iter().position(is_wanted).or(first_file).unwrap_or(0);
                self.file_select.show_cursor(self.layout(ctx.viewport_size).files.inner_height());
            }
            return;
        }

        // not known yet: the tree stays empty until the answer comes
        self.clear_tree();
        if self.files_pending.is_none() {
            self.files_pending = Some(source.clone());
            let ctx = ctx.clone();
            thread::spawn(move || {
                let result = ctx.backend.changed_files(&source);
                ctx.event_sender.send_response(ModeResponse::Workspace(Response::Files(source, result)));
            });
        }
    }

    // The file the user is after: the one whose history is shown, else the one the editor has open.
    fn wanted_path(&self, ctx: &ModeContext) -> Option<String> {
        match &self.scope {
            LogScope::File(path) | LogScope::Line { path, .. } => Some(path.clone()),
            LogScope::Whole => ctx.editor.as_ref().map(|editor| editor.path.clone()),
        }
    }

    // The file whose diff the right pane shows: the file under the cursor of the tree.
    fn diff_target(&self) -> Option<DiffKey> {
        match self.tree_rows.get(self.file_select.cursor) {
            Some(TreeRow { kind: TreeRowKind::File { path, .. }, .. }) => {
                self.tree_source.clone().map(|source| (source, path.clone()))
            }
            _ => None,
        }
    }

    // The diff that is shown, if it is loaded.
    fn diff_patch(&self) -> Option<&Patch> {
        match self.diff_target().and_then(|key| self.diff_cache.get(&key)) {
            Some(Ok(patch)) => Some(patch),
            _ => None,
        }
    }

    // Rows of the diff that is shown, 0 when there is none.
    fn diff_len(&self) -> usize {
        self.diff_patch().map_or(0, |patch| patch.row_count(self.side_by_side()))
    }

    // Show the diff from its top left corner, the jumps of the search are forgotten.
    fn reset_diff_view(&mut self) {
        self.diff_scroll = 0;
        self.diff_hscroll = 0;
        self.jump_row = None;
        self.keep_line = None;
    }

    // Keep the diff pane in step with the file under the cursor, like `sync_files` does for the
    // tree: ask git only when the diff is not known and no other request is running.
    fn sync_diff(&mut self, ctx: &ModeContext) {
        let key = match self.diff_target() {
            Some(key) => key,
            None => {
                self.diff_shown = None;
                return;
            }
        };

        if self.diff_shown.as_ref() != Some(&key) {
            self.reset_diff_view();
            self.diff_shown = Some(key.clone());
        }

        if !self.diff_cache.contains_key(&key) && self.diff_pending.is_none() {
            self.diff_pending = Some(key.clone());
            // a new file git does not know yet is shown from the file itself
            let untracked = matches!(
                self.tree_rows.get(self.file_select.cursor),
                Some(TreeRow { kind: TreeRowKind::File { status: FileStatus::Untracked, .. }, .. })
            );
            let options = self.diff_options();
            let ctx = ctx.clone();
            thread::spawn(move || {
                let result = ctx.backend.file_diff(&key.0, &key.1, untracked, options).map(|text| {
                    let mut patch = parse_diff(&text);
                    patch.highlight(&key.1);
                    patch
                });
                ctx.event_sender.send_response(ModeResponse::Workspace(Response::Diff(key, options, result)));
            });
        }
    }

    // Everything that follows the cursor of the commit list: the files, then their diff.
    fn sync(&mut self, ctx: &ModeContext) {
        self.sync_files(ctx);
        self.sync_diff(ctx);
    }

    fn on_key_commits(&mut self, ctx: &ModeContext, key: Key) -> ModeStatus {
        if self.filter.has_focus() {
            self.filter.on_key(key);
            self.filter.filter(self.entries.iter());
            self.select.saturate_cursor(self.filter.visible_indices().len());

            return ModeStatus { pending_input: true };
        }

        // Esc takes the scope away, and is no "back" then
        if key.is_cancel() && self.scope != LogScope::Whole {
            if matches!(self.state, State::Idle) {
                self.scope = LogScope::Whole;
                self.reload(ctx);
            }
            return ModeStatus { pending_input: true };
        }

        let available_height = self.visible_height(ctx);
        self.select.on_key(self.filter.visible_indices().len(), available_height, key);

        let current_entry_index = self.filter.get_visible_index(self.select.cursor);

        // The cursor reached the last loaded commit: ask git for the next page.
        let at_last_entry = current_entry_index.map(|i| i + 1 == self.entries.len()).unwrap_or(false);
        if matches!(self.state, State::Idle) && !self.all_loaded && at_last_entry {
            self.state = State::Waiting(WaitOperation::Refresh);
            // the row of the working tree, when there is one, is no commit of git
            let start = self.entries.len() - self.worktree_rows();
            let query = self.query();
            let ctx = ctx.clone();
            thread::spawn(move || {
                let result = ctx.backend.log_since(start, PAGE_SIZE, query.base, &query.scope);
                ctx.event_sender.send_response(ModeResponse::Workspace(Response::Refresh(result, None)));
            });
        }

        // the commit under the cursor, None on the row of the uncommitted changes
        let current_commit = self.selected_commit().map(str::to_owned);

        if let Key::Enter = key {
            if let Some(hash) = current_commit {
                ctx.event_sender
                    .send_mode_change(ModeKind::RevisionDetails, ModeChangeInfo::revision(ModeKind::Workspace, hash));
            }
        } else if let Key::Ctrl('f') = key {
            self.filter.enter();
        } else if let Key::Char('d') = key {
            self.open_commit_in_editor(ctx);
        } else if let State::Idle = self.state {
            match key {
                // switch between my commits and the whole history
                Key::Char('o') => {
                    self.only_mine = !self.only_mine;
                    self.reload(ctx);
                }
                Key::Char('c') => {
                    if let Some(revision) = current_commit {
                        self.state = State::Waiting(WaitOperation::Checkout);
                        request(ctx, self.query(), move |b| b.checkout(&revision));
                    }
                }
                Key::Char('r') => {
                    if let Some(revision) = current_commit {
                        self.state = State::Waiting(WaitOperation::Reset);
                        request(ctx, self.query(), move |b| b.reset(&revision));
                    }
                }
                Key::Char('R') => {
                    self.state = State::Waiting(WaitOperation::Reset);
                    request(ctx, self.query(), move |b| b.reset(""));
                }
                // mark the commit as the base of a comparison, or take the mark away
                Key::Char('m') => {
                    if let Some(hash) = current_commit {
                        self.marked = if self.marked.as_ref() == Some(&hash) { None } else { Some(hash) };
                    }
                }
                Key::Char('M') => {
                    if let Some(revision) = current_commit {
                        self.state = State::Waiting(WaitOperation::Merge);
                        request(ctx, self.query(), move |b| b.merge(&revision));
                    }
                }
                Key::Char('f') => {
                    self.state = State::Waiting(WaitOperation::Fetch);
                    request(ctx, self.query(), Backend::fetch);
                }
                Key::Char('p') => {
                    self.state = State::Waiting(WaitOperation::Pull);
                    request(ctx, self.query(), Backend::pull);
                }
                Key::Char('P') => {
                    self.state = State::Waiting(WaitOperation::Push);
                    request(ctx, self.query(), Backend::push);
                }
                Key::Char('g') => {
                    self.state = State::Waiting(WaitOperation::Push);
                    request(ctx, self.query(), Backend::push_gerrit); // push to gerrit
                }
                _ => (),
            }
        }

        ModeStatus { pending_input: false }
    }

    // The keys that move the cursor visit the files only: when one lands on a folder row, go on to
    // the nearest file in the direction it moved. The cursor never moves against that direction,
    // so it stays at `before` when no file is left that way. A folder gets the cursor with the
    // mouse, or when Left closes the folder of a file.
    fn skip_folders(&mut self, before: usize, available_height: usize) {
        let is_file = |row: &TreeRow| matches!(row.kind, TreeRowKind::File { .. });
        let cursor = self.file_select.cursor;
        if cursor == before || self.tree_rows.get(cursor).map_or(true, is_file) {
            return;
        }

        let rows = &self.tree_rows;
        let ahead = (cursor..rows.len()).find(|&i| is_file(&rows[i]));
        let behind = (0..cursor).rev().find(|&i| is_file(&rows[i]));
        self.file_select.cursor = if cursor > before {
            ahead.or(behind).map_or(before, |i| i.max(before))
        } else {
            behind.or(ahead).map_or(before, |i| i.min(before))
        };
        self.file_select.show_cursor(available_height);
    }

    // The folder row a row is in: the nearest one above it that is less indented.
    fn parent_folder(&self, index: usize) -> Option<usize> {
        let depth = self.tree_rows.get(index)?.depth;
        (0..index).rev().find(|&i| self.tree_rows[i].depth < depth)
    }

    // Close the folder of the row under the cursor and put the cursor on the folder, as the
    // file it was on is hidden now.
    fn close_parent_folder(&mut self, available_height: usize) {
        if let Some(parent) = self.parent_folder(self.file_select.cursor) {
            if let TreeRowKind::Dir { path, .. } = self.tree_rows[parent].kind.clone() {
                self.file_select.cursor = parent;
                self.file_select.show_cursor(available_height);
                self.toggle_folder(path);
            }
        }
    }

    fn on_key_files(&mut self, ctx: &ModeContext, key: Key) -> ModeStatus {
        let available_height = self.layout(ctx.viewport_size).files.inner_height();
        // the toggle actions of the select menu (space, a) are not used here
        let before = self.file_select.cursor;
        self.file_select.on_key(self.tree_rows.len(), available_height, key);
        self.skip_folders(before, available_height);

        let kind = self.tree_rows.get(self.file_select.cursor).map(|row| row.kind.clone());
        match (key, kind) {
            // open or close a folder; Right only opens, Left only closes
            (Key::Enter | Key::Char(' '), Some(TreeRowKind::Dir { path, .. }))
            | (Key::Right, Some(TreeRowKind::Dir { path, collapsed: true }))
            | (Key::Left, Some(TreeRowKind::Dir { path, collapsed: false })) => self.toggle_folder(path),
            // go and read the diff of the file
            (Key::Enter, Some(TreeRowKind::File { .. })) => self.focus = Focus::Diff,
            // open the file in the editor, at its first change
            (Key::Char('e'), Some(TreeRowKind::File { .. })) => self.open_diff_row(0),
            (Key::Char('d'), Some(TreeRowKind::File { .. })) => self.open_diff_in_editor(ctx),
            // a file in a folder: close the folder, the cursor goes to it
            (Key::Left, Some(TreeRowKind::File { .. })) if self.parent_folder(self.file_select.cursor).is_some() => {
                self.close_parent_folder(available_height)
            }
            _ => (),
        }

        // Left is "back" for the whole program, but here it belongs to the tree. The panes are
        // changed with Tab only, so the arrows stay in the pane they are used in.
        ModeStatus { pending_input: key == Key::Left }
    }

    fn on_key_diff(&mut self, ctx: &ModeContext, key: Key) -> ModeStatus {
        let height = self.layout(ctx.viewport_size).diff.inner_height();

        // the other keys that scroll, as in the lists
        let scroll_key = match key {
            Key::Ctrl('n') | Key::Char('j') => Key::Down,
            Key::Ctrl('p') | Key::Char('k') => Key::Up,
            Key::Ctrl('d') => Key::PageDown,
            Key::Ctrl('u') => Key::PageUp,
            key => key,
        };
        self.diff_scroll = scrolled(self.diff_scroll, self.diff_len(), height, scroll_key);

        // Right and Left move the code sideways, for lines that are longer than the pane. They
        // stop at the edges and never change the pane, it would be too easy to do by mistake.
        let width = self.layout(ctx.viewport_size).diff.inner_width();
        match key {
            Key::Right => {
                let max = self.diff_patch().map_or(0, |patch| patch.max_hscroll(self.side_by_side(), width));
                self.diff_hscroll = (self.diff_hscroll + HSCROLL_STEP).min(max);
            }
            Key::Left => self.diff_hscroll = self.diff_hscroll.saturating_sub(HSCROLL_STEP),
            Key::Char('e') => self.open_diff_row(self.diff_scroll),
            Key::Char('d') => self.open_diff_in_editor(ctx),
            Key::Char('n') => self.find_next(ctx, true),
            Key::Char('N') => self.find_next(ctx, false),
            Key::Char(']') => self.jump_hunk(ctx, true),
            Key::Char('[') => self.jump_hunk(ctx, false),
            Key::Char('}') => self.jump_file(ctx, true),
            Key::Char('{') => self.jump_file(ctx, false),
            _ => (),
        }

        // Esc takes the marks of the search away, and is no "back" then
        let clears_search = key.is_cancel() && !self.search.input().is_empty();
        if clears_search {
            self.search.clear();
        }

        // Left is "back" for the whole program, but here it belongs to the diff
        ModeStatus { pending_input: key == Key::Left || clears_search }
    }

    // The options of the diff were changed: forget the diffs, they were made with the old ones,
    // and keep the place the view is at.
    fn remake_diffs(&mut self) {
        self.keep_line = self.diff_target().map(|_| self.line_at(self.diff_scroll));
        self.diff_cache.clear();
    }

    // Put the line the view was at before the diff was made again at the top of the pane.
    fn scroll_back_to_kept_line(&mut self, ctx: &ModeContext) {
        if let Some(line) = self.keep_line.take() {
            let row = self.diff_patch().and_then(|patch| patch.row_of_new_line(self.side_by_side(), line));
            let height = self.layout(ctx.viewport_size).diff.inner_height();
            self.diff_scroll = row.unwrap_or(0).min(self.diff_len().saturating_sub(height));
        }
    }

    // Show the row of the diff at the top of the pane, as far as the last page stays full.
    fn show_diff_row(&mut self, ctx: &ModeContext, row: usize) {
        let height = self.layout(ctx.viewport_size).diff.inner_height();
        self.diff_scroll = row.min(self.diff_len().saturating_sub(height));
        self.jump_row = Some(row);
    }

    // Go to the first row from `start` on that has the searched text. False when there is none.
    fn find_row(&mut self, ctx: &ModeContext, start: usize, forward: bool) -> bool {
        let row =
            self.diff_patch().and_then(|patch| patch.find_row(self.side_by_side(), self.search.input(), start, forward));
        if let Some(row) = row {
            self.show_diff_row(ctx, row);
        }
        row.is_some()
    }

    // The row the keys that jump in the diff look from: the one after (or before) the last jump,
    // or the top of the pane when that row was scrolled out of it. None is above the first row.
    fn jump_start(&self, ctx: &ModeContext, forward: bool) -> Option<usize> {
        let height = self.layout(ctx.viewport_size).diff.inner_height();
        let on_screen = self.jump_row.filter(|&row| row >= self.diff_scroll && row < self.diff_scroll + height);
        match (forward, on_screen) {
            (true, Some(row)) => Some(row + 1),
            (true, None) => Some(self.diff_scroll),
            (false, row) => row.unwrap_or(self.diff_scroll).checked_sub(1),
        }
    }

    // n and N: the next or the previous row with the searched text.
    fn find_next(&mut self, ctx: &ModeContext, forward: bool) {
        if self.search.input().is_empty() {
            return;
        }

        // above the first row the search goes round to the end, usize::MAX is the last row
        let start = self.jump_start(ctx, forward).unwrap_or(usize::MAX);
        if !self.find_row(ctx, start, forward) {
            self.notice = format!("no match for \"{}\"", self.search.input());
        }
    }

    // ] and [: the next or the previous hunk of the diff.
    fn jump_hunk(&mut self, ctx: &ModeContext, forward: bool) {
        let start = self.jump_start(ctx, forward);
        let row =
            start.and_then(|start| self.diff_patch().and_then(|patch| patch.find_hunk(self.side_by_side(), start, forward)));
        match row {
            Some(row) => self.show_diff_row(ctx, row),
            None => self.notice = format!("no hunk {}", if forward { "below" } else { "above" }),
        }
    }

    // } and {: the diff of the next or the previous file of the tree, without going back to it.
    fn jump_file(&mut self, ctx: &ModeContext, forward: bool) {
        let before = self.file_select.cursor;
        self.on_key_files(ctx, if forward { Key::Down } else { Key::Up });
        if self.file_select.cursor == before {
            self.notice = format!("no file {}", if forward { "after" } else { "before" });
        }
    }

    // The keys while the text to search for is typed. Everything but the keys of the mouse is
    // for the text, so that no letter of it is taken for a command.
    fn on_key_search(&mut self, ctx: &ModeContext, key: Key, origin: usize) -> ModeStatus {
        if key.is_submit() {
            self.search_from = None;
        } else if key.is_cancel() {
            self.search_from = None;
            self.search.clear();
            self.diff_scroll = origin;
        } else {
            // the view goes to the first match from where the search started, as the text grows
            self.search.on_key(key);
            self.find_row(ctx, origin, true);
        }
        ModeStatus { pending_input: true }
    }

    // The sideways scroll bar of the diff pane `rect`, None when the code has no room to move.
    fn diff_bar(&self, rect: Rect) -> Option<HBar> {
        let width = rect.inner_width();
        let max = self.diff_patch()?.max_hscroll(self.side_by_side(), width);
        HBar::new(max, width)
    }

    // The mouse went down on the bottom border of the diff pane where the bar is: the thumb comes
    // to the mouse, and follows it sideways while the button is down (see `bar_drag`). Returns
    // false when the press is not on the bar.
    fn bar_press(&mut self, layout: &Layout, mouse: MouseEvent) -> bool {
        let rect = layout.diff;
        let on_border = rect.w > 2 && mouse.y + 1 == rect.y + rect.h && mouse.x > rect.x && mouse.x + 1 < rect.x + rect.w;
        let bar = match self.diff_bar(rect) {
            Some(bar) if on_border => bar,
            _ => return false,
        };

        // on the thumb it is taken where it is, on the track the thumb comes to the mouse
        let cell = (mouse.x - rect.x - 1) as usize;
        let start = bar.thumb_start(self.diff_hscroll);
        let grab = if cell >= start && cell < start + bar.thumb { cell - start } else { bar.thumb / 2 };
        self.bar_grab = Some(grab);
        self.focus = Focus::Diff;
        self.bar_drag(layout, mouse.x);
        true
    }

    // Move the code sideways to where the thumb, held as it was taken, is under column `x`.
    fn bar_drag(&mut self, layout: &Layout, x: u16) {
        let rect = layout.diff;
        if let (Some(grab), Some(bar)) = (self.bar_grab, self.diff_bar(rect)) {
            let cell = x.saturating_sub(rect.x + 1) as usize;
            self.diff_hscroll = bar.hscroll_at(cell.saturating_sub(grab));
        }
    }

    // The pane under the mouse (the border included).
    fn pane_at(layout: &Layout, x: u16, y: u16) -> Option<Focus> {
        PANES.iter().copied().find(|&pane| Self::pane_rect(layout, pane).contains(x, y))
    }

    // The keys for one pane, the one that has the focus or the one under the wheel.
    fn on_key_pane(&mut self, ctx: &ModeContext, pane: Focus, key: Key) -> ModeStatus {
        match pane {
            Focus::Commits => self.on_key_commits(ctx, key),
            Focus::Files => self.on_key_files(ctx, key),
            Focus::Diff => self.on_key_diff(ctx, key),
        }
    }

    fn pane_rect(layout: &Layout, pane: Focus) -> Rect {
        match pane {
            Focus::Files => layout.files,
            Focus::Commits => layout.commits,
            Focus::Diff => layout.diff,
        }
    }

    // The cell of a pane the mouse is on, (row, column) inside the border. Outside the pane it is
    // the nearest cell inside, so a drag that leaves the pane still selects in it.
    fn cell_in(rect: Rect, x: u16, y: u16) -> (usize, usize) {
        let row = (y.saturating_sub(rect.y + 1) as usize).min(rect.inner_height().saturating_sub(1));
        let col = (x.saturating_sub(rect.x + 1) as usize).min(rect.inner_width().saturating_sub(1));
        (row, col)
    }

    // The rows of a pane as they are drawn.
    fn pane_lines(&self, pane: Focus, layout: &Layout) -> Vec<Line> {
        let rect = Self::pane_rect(layout, pane);
        match pane {
            Focus::Files => self.file_lines(rect.inner_height()),
            Focus::Commits => self.commit_lines(rect.inner_width(), rect.inner_height()),
            Focus::Diff => self.diff_rows(rect.inner_width(), rect.inner_height()),
        }
    }

    fn pane_title(&self, pane: Focus) -> String {
        match pane {
            Focus::Files => {
                let file_count = self.tree_entries().len();
                let label = self.source_label();
                if file_count > 0 {
                    format!("Files{} ({})", label, file_count)
                } else {
                    format!("Files{}", label)
                }
            }
            Focus::Commits => {
                let base = self.marked.as_ref().map(|marked| format!(" base:{}", marked)).unwrap_or_default();
                // the hint comes last, it is the first thing to lose when the title is cut
                let (shown, other) = if self.only_mine { ("mine", "all") } else { ("all", "mine") };
                let scope = match &self.scope {
                    LogScope::Whole => String::new(),
                    LogScope::File(path) => format!(" of {} (esc: all)", path),
                    LogScope::Line { path, line, .. } => format!(" of {}:{} (esc: all)", path, line),
                };
                format!("Commits [{}]{}{} (o: {})", shown, scope, base, other)
            }
            Focus::Diff => self.diff_title(),
        }
    }

    // Paint the selected text on the rows of `pane`, if it has the selection.
    fn paint_selection(&self, pane: Focus, rect: Rect, lines: &mut Vec<Line>) {
        match &self.selecting {
            Some(selecting) if selecting.pane == pane && !selecting.selection.is_empty() => {
                selecting.selection.apply(lines, rect.inner_width(), rect.inner_height())
            }
            _ => (),
        }
    }

    // The line of the new file that a row of the diff stands for.
    fn line_at(&self, row: usize) -> u32 {
        self.diff_patch().and_then(|patch| patch.new_line_at(self.side_by_side(), row)).unwrap_or(1)
    }

    // y: put on the clipboard what the pane has under its cursor: the hash of the commit, the path
    // of the file, or the path and the line in the diff.
    fn copy_target(&mut self, ctx: &ModeContext) {
        let text = match self.focus {
            Focus::Commits => self.selected_commit().and_then(|hash| ctx.backend.full_hash(hash).ok()),
            Focus::Files => self.diff_target().map(|(_, path)| path),
            Focus::Diff => self.diff_target().map(|(_, path)| format!("{}:{}", path, self.line_at(self.diff_scroll))),
        };
        self.notice = match text {
            Some(text) if set_clipboard_text(&text) => format!("copied {}", text),
            Some(_) => "could not copy to the clipboard".to_owned(),
            None => "nothing to copy here".to_owned(),
        };
    }

    // B: open the pull request of the commit under the cursor of the list in the browser. The host
    // is asked in a thread, and some commits have no pull request: the header says so.
    fn open_pull_request(&mut self, ctx: &ModeContext) {
        let hash = match self.selected_commit() {
            Some(hash) => hash.to_owned(),
            None => {
                self.notice = "no pull request: this is no commit".to_owned();
                return;
            }
        };
        self.notice = format!("looking for the pull request of {} ...", hash);

        let ctx = ctx.clone();
        thread::spawn(move || {
            let backend = ctx.backend.deref();
            let found = backend.full_hash(&hash).and_then(|full| pull_request::find(&backend.remote_url()?, &full));
            let text = match found {
                Ok(Some(pr)) => {
                    let what = format!("#{} [{}] {}", pr.number, pr.state, pr.title);
                    if open_url(&pr.url) {
                        format!("opened {}", what)
                    } else {
                        format!("could not open the browser for {}", what)
                    }
                }
                Ok(None) => format!("{} has no pull request", hash),
                Err(error) => format!("pull request of {}: {}", hash, error.trim()),
            };
            ctx.event_sender.send_response(ModeResponse::Workspace(Response::Notice(text)));
        });
    }

    // Open the file of the diff in the editor at the line of a row of the view. The line is the one
    // of the file as it is on the disk now: when the diff is of an older commit the file may have
    // changed since, and the line is only close.
    fn open_diff_row(&mut self, row: usize) {
        let (source, path) = match self.diff_target() {
            Some(key) => key,
            None => return,
        };
        let line = self.line_at(row);

        let full = worktree_file(&path);
        self.notice = if !full.exists() {
            format!("{} is not in the working tree (deleted or renamed)", path)
        } else if !open_in_zed(&full, line) {
            "could not start zed, is it on the PATH?".to_owned()
        } else if source.is_worktree() {
            format!("opened {}:{} in zed", path, line)
        } else {
            format!("opened {}:{} in zed (the file may have changed since this commit)", path, line)
        };
    }

    // h and H: the file, the line in it and the revision that line is counted in, as the keys
    // that show a history want them. In the list of commits this is the place the editor was at
    // when the program started, if it told; in the other panes it is the file under the cursor of
    // the tree, and the row of the diff at the top.
    fn history_target(&self, ctx: &ModeContext) -> Option<(String, u32, String)> {
        if let (Focus::Commits, Some(editor)) = (self.focus, &ctx.editor) {
            return Some((editor.path.clone(), editor.line, "HEAD".to_owned()));
        }

        let (source, path) = self.diff_target()?;
        let row = if self.focus == Focus::Diff { self.diff_scroll } else { 0 };
        // the line is the one of the file as the diff shows it: in the newer side
        let from = source.new_revision().unwrap_or("HEAD").to_owned();
        Some((path, self.line_at(row), from))
    }

    // h shows the history of a file in the list of commits, H the history of a line of it.
    fn show_history(&mut self, ctx: &ModeContext, line: bool) {
        if !matches!(self.state, State::Idle) {
            self.notice = "git is busy, try again".to_owned();
            return;
        }
        let (path, number, from) = match self.history_target(ctx) {
            Some(target) => target,
            None => {
                self.notice = "no file to show the history of".to_owned();
                return;
            }
        };

        self.notice = if line { format!("history of {}:{}", path, number) } else { format!("history of {}", path) };
        self.scope = if line { LogScope::Line { path, line: number, from } } else { LogScope::File(path) };
        self.focus = Focus::Commits;
        self.zoom = false;
        self.reload(ctx);
    }

    // d in the list of commits: show the commit under the cursor in the editor, as its page of
    // changes. The editor takes a while when it has to open the repository first, so this is done
    // in a thread.
    fn open_commit_in_editor(&mut self, ctx: &ModeContext) {
        let hash = match self.selected_commit() {
            Some(hash) => hash.to_owned(),
            None => {
                self.notice = "no commit here (d in the files shows the changes of a file)".to_owned();
                return;
            }
        };
        self.notice = format!("opening {} in zed ...", hash);

        let ctx = ctx.clone();
        thread::spawn(move || {
            let text = match ctx.backend.full_hash(&hash) {
                Ok(full) => match std::env::current_dir() {
                    Ok(repo) if open_zed_commit(&repo, &full) => format!("opened {} in zed", hash),
                    _ => "could not start zed, is it on the PATH?".to_owned(),
                },
                Err(error) => format!("{} in zed: {}", hash, error.trim()),
            };
            ctx.event_sender.send_response(ModeResponse::Workspace(Response::Notice(text)));
        });
    }

    // d: show the changes of the file in the editor, as a diff of the two sides. The sides are
    // written to files in the temp folder first, in a thread: git is asked for both.
    fn open_diff_in_editor(&mut self, ctx: &ModeContext) {
        let (source, path) = match self.diff_target() {
            Some(key) => key,
            None => return,
        };
        self.notice = format!("opening the diff of {} in zed ...", path);

        let ctx = ctx.clone();
        thread::spawn(move || {
            let text = match write_diff_sides(ctx.backend.deref(), &source, &path) {
                Ok((old, new)) if open_zed_diff(&old, &new) => format!("opened the diff of {} in zed", path),
                Ok(_) => "could not start zed, is it on the PATH?".to_owned(),
                Err(error) => format!("diff of {} in zed: {}", path, error),
            };
            ctx.event_sender.send_response(ModeResponse::Workspace(Response::Notice(text)));
        });
    }

    // A click on a row: the folder opens or closes, a double click on a file goes to its diff, a
    // double click on a row of the diff opens the file in the editor.
    // This is done when the button goes up, as a button that goes up on another cell is a selection.
    fn click_row(&mut self, pane: Focus, row: usize, double: bool) {
        if pane == Focus::Diff {
            if double {
                self.open_diff_row(self.diff_scroll + row);
            }
            return;
        }
        if pane != Focus::Files {
            return;
        }
        let index = self.file_select.scroll + row;
        match self.tree_rows.get(index).map(|row| &row.kind) {
            // the second press of a double click would close what the first one opened
            Some(TreeRowKind::Dir { path, .. }) if !double => {
                let path = path.clone();
                self.toggle_folder(path);
            }
            Some(TreeRowKind::File { .. }) if double => self.focus = Focus::Diff,
            _ => (),
        }
    }

    // Put the cursor of `pane` on the row the mouse is on.
    fn select_row(&mut self, pane: Focus, layout: &Layout, row: usize) {
        match pane {
            Focus::Commits => {
                // the filter text takes the first row, the strip of the commit text the last ones
                let first_row = if self.filter.is_filtering() { 1 } else { 0 };
                let in_list = row < commit_list_height(layout.commits.inner_height());
                if let Some(row) = row.checked_sub(first_row).filter(|_| in_list) {
                    let index = self.select.scroll + row;
                    if index < self.filter.visible_indices().len() {
                        self.select.cursor = index;
                    }
                }
            }
            Focus::Files => {
                let index = self.file_select.scroll + row;
                if index < self.tree_rows.len() {
                    self.file_select.cursor = index;
                }
            }
            Focus::Diff => (),
        }
    }

    // A press puts the keys on the pane under the mouse and selects the row. Dragging from there
    // selects text of the pane, which is put on the clipboard when the button goes up. The wheel
    // scrolls the pane under the mouse, it does not take the keys.
    fn on_mouse(&mut self, ctx: &ModeContext, mouse: MouseEvent) -> ModeStatus {
        let layout = self.layout(ctx.viewport_size);

        // while the filter text is typed the keys belong to it
        if self.filter.has_focus() {
            return ModeStatus { pending_input: true };
        }

        match mouse.kind {
            MouseKind::ScrollUp | MouseKind::ScrollDown => {
                if let Some(pane) = Self::pane_at(&layout, mouse.x, mouse.y) {
                    // three rows a turn, as the terminals do
                    let key = if mouse.kind == MouseKind::ScrollUp { Key::Up } else { Key::Down };
                    for _ in 0..WHEEL_ROWS {
                        self.on_key_pane(ctx, pane, key);
                    }
                    // the painted text would stay where it is while the text under it moves
                    self.selecting = None;
                }
            }
            MouseKind::Press | MouseKind::DoublePress => {
                self.selecting = None;
                if self.bar_press(&layout, mouse) {
                    return ModeStatus { pending_input: false };
                }
                if let Some(pane) = Self::pane_at(&layout, mouse.x, mouse.y) {
                    self.focus = pane;
                    let cell = Self::cell_in(Self::pane_rect(&layout, pane), mouse.x, mouse.y);
                    // a press on the border selects nothing
                    if Self::pane_rect(&layout, pane).inner_row(mouse.x, mouse.y).is_some() {
                        self.select_row(pane, &layout, cell.0);
                        let double = mouse.kind == MouseKind::DoublePress;
                        self.selecting = Some(Selecting { pane, selection: Selection::new(cell), dragging: true, double });
                    }
                }
            }
            MouseKind::Drag => {
                if self.bar_grab.is_some() {
                    self.bar_drag(&layout, mouse.x);
                } else if let Some(selecting) = self.selecting.as_mut().filter(|selecting| selecting.dragging) {
                    let rect = Self::pane_rect(&layout, selecting.pane);
                    selecting.selection.end = Self::cell_in(rect, mouse.x, mouse.y);
                }
            }
            MouseKind::Release => {
                if self.bar_grab.take().is_some() {
                    return ModeStatus { pending_input: false };
                }
                let (pane, selection, double) = match self.selecting.as_mut().filter(|selecting| selecting.dragging) {
                    Some(selecting) => {
                        selecting.dragging = false;
                        (selecting.pane, selecting.selection, selecting.double)
                    }
                    None => return ModeStatus { pending_input: false },
                };

                if selection.is_empty() {
                    // it was a click
                    self.selecting = None;
                    self.click_row(pane, selection.anchor.0, double);
                } else {
                    let rect = Self::pane_rect(&layout, pane);
                    let text = selection.text(&self.pane_lines(pane, &layout), rect.inner_width());
                    self.notice = if set_clipboard_text(&text) {
                        format!("copied {} chars to the clipboard", text.chars().count())
                    } else {
                        "could not copy to the clipboard".to_owned()
                    };
                }
            }
        }

        ModeStatus { pending_input: false }
    }

    fn commit_lines(&self, width: usize, height: usize) -> Vec<Line> {
        let list_height = commit_list_height(height);
        let mut lines = Vec::new();

        if self.filter.is_filtering() {
            lines.push(Line::new(Color::DarkRed, vec![Span::new(Color::White, format!("filter:{}", self.filter.as_str()))]));
        }

        if !self.error.is_empty() {
            lines.extend(error_lines(&self.error));
            return lines;
        }

        let cursor_bg = self.cursor_bg(Focus::Commits);

        let rows = list_height.saturating_sub(lines.len());
        let visible = self.filter.visible_indices();
        for (i, &entry_index) in visible.iter().enumerate().skip(self.select.scroll).take(rows) {
            let entry = &self.entries[entry_index];
            let hovered = i == self.select.cursor;
            let color = |color: Color| if hovered { Color::White } else { color };

            let mut spans = Vec::new();
            if self.marked.as_deref() == Some(entry.hash.as_str()) {
                spans.push(Span::new(color(Color::DarkGreen), "[base] "));
            }
            // the hash is in the strip below the list; the mine list has no graph from git, it
            // is one commit per row, so a star marks the row as git does
            if !entry.graph.is_empty() {
                spans.push(Span::new(color(Color::White), format!("{} ", entry.graph)));
            } else {
                let mark = if entry.is_worktree() { "~ " } else { "* " };
                spans.push(Span::new(color(Color::DarkYellow), mark));
            }
            if !entry.refs.is_empty() {
                spans.push(Span::new(color(Color::DarkRed), format!("({}) ", short_refs(&entry.refs))));
            }
            spans.push(Span::new(color(Color::White), entry.message.clone()));

            lines.push(Line::new(if hovered { cursor_bg } else { Color::Black }, spans));
        }

        // the row of the uncommitted changes is no commit
        if self.entries.iter().all(LogEntry::is_worktree) {
            let text = match self.state {
                State::Idle => "no commits",
                State::Waiting(_) => "working...",
            };
            lines.push(Line::plain(Color::DarkYellow, text));
        }

        // the strip keeps its place at the bottom, whatever the list has in it
        if list_height < height {
            lines.resize_with(list_height, || Line::plain(Color::White, ""));
            lines.extend(self.commit_detail(width, height - list_height));
        }

        lines
    }

    // The strip under the commit list: what the list row cannot show of the commit under the
    // cursor, its whole message and who made it when.
    fn commit_detail(&self, width: usize, rows: usize) -> Vec<Line> {
        let mut lines = vec![Line::rule(Color::DarkGray, width)];

        if let Some(entry) = self.selected_entry() {
            // the uncommitted changes have no hash, date or author to tell
            if !entry.is_worktree() {
                lines.push(Line::new(
                    Color::Black,
                    vec![
                        Span::new(Color::DarkYellow, format!("{} ", entry.hash)),
                        Span::new(Color::DarkBlue, format!("{} ", entry.date)),
                        Span::new(Color::DarkGreen, entry.author.clone()),
                    ],
                ));
            }
            let color = if entry.is_worktree() { Color::DarkYellow } else { Color::White };
            let message = wrap_text(&entry.message, width, rows - lines.len());
            lines.extend(message.into_iter().map(|row| Line::plain(color, row)));
        }

        lines
    }

    fn file_lines(&self, height: usize) -> Vec<Line> {
        let mut lines = Vec::new();

        if self.tree_rows.is_empty() {
            // say why there is nothing to show
            if let Some(source) = self.selected_source() {
                match self.files_cache.get(&source) {
                    Some(Ok(_)) => lines.push(Line::plain(Color::DarkGray, "no files")),
                    Some(Err(error)) => lines.extend(error_lines(error)),
                    None => lines.push(Line::plain(Color::DarkYellow, "loading...")),
                }
            }
            return lines;
        }

        let cursor_bg = self.cursor_bg(Focus::Files);

        for (i, row) in self.tree_rows.iter().enumerate().skip(self.file_select.scroll).take(height) {
            let hovered = i == self.file_select.cursor;
            let color = |color: Color| if hovered { Color::White } else { color };
            let indent = "  ".repeat(row.depth);

            let spans = match &row.kind {
                TreeRowKind::Dir { collapsed, .. } => {
                    let fold = if *collapsed { '+' } else { '-' };
                    vec![Span::new(color(Color::DarkBlue), format!("{}{} {}", indent, fold, row.label))]
                }
                TreeRowKind::File { status, .. } => vec![
                    Span::new(color(Color::White), indent),
                    Span::new(color(status_color(status)), format!("{} ", status.letter())),
                    Span::new(color(Color::White), row.label.clone()),
                ],
            };

            lines.push(Line::new(if hovered { cursor_bg } else { Color::Black }, spans));
        }

        lines
    }

    // Title of the right pane: the file of the diff, or details when there is no such file.
    fn diff_title(&self) -> String {
        let key = match self.diff_target() {
            Some(key) => key,
            None => return "Details".to_owned(),
        };

        // the file name first: the title is cut on the right when the path is long
        let name = key.1.rsplit('/').next().unwrap_or(&key.1);
        let mut view = if self.side_by_side() { "split" } else { "unified" }.to_owned();
        if !self.show_space {
            view.push_str(", -w");
        }
        if self.full_file {
            view.push_str(", full");
        }
        let shifted = if self.diff_hscroll > 0 { format!(", col {}", self.diff_hscroll) } else { String::new() };
        let found = if self.search.input().is_empty() { String::new() } else { format!(", /{}", self.search.input()) };
        format!("Diff ({}{}{}): {}  {}", view, found, shifted, name, key.1)
    }

    // Rows of the right pane: the diff of the file under the tree cursor, or the commit details
    // when there is no such file.
    fn diff_rows(&self, width: usize, height: usize) -> Vec<Line> {
        let key = match self.diff_target() {
            Some(key) => key,
            None => return self.detail_lines(),
        };

        match self.diff_cache.get(&key) {
            // git has nothing to show when the changes are white space only and that is left out
            Some(Ok(patch)) if patch.row_count(self.side_by_side()) == 0 => {
                let text = if self.show_space { "no changes" } else { "no changes apart from white space (W shows them)" };
                vec![Line::plain(Color::DarkGray, text)]
            }
            Some(Ok(patch)) if self.side_by_side() => {
                patch.split_lines(self.diff_scroll, height, width, self.diff_hscroll, self.search.input())
            }
            Some(Ok(patch)) => patch.unified_lines(self.diff_scroll, height, width, self.diff_hscroll, self.search.input()),
            Some(Err(error)) => error_lines(error).collect(),
            None => vec![Line::plain(Color::DarkYellow, "loading...")],
        }
    }

    fn detail_lines(&self) -> Vec<Line> {
        let mut lines = Vec::new();

        if let Some(entry) = self.selected_entry() {
            if entry.is_worktree() {
                lines.push(Line::plain(Color::DarkYellow, "Uncommitted changes"));
                lines.push(Line::plain(Color::DarkGray, "staged, not staged and new files, against HEAD or the base commit"));
                return lines;
            }
            lines.push(Line::plain(Color::DarkYellow, format!("commit {}", entry.hash)));
            lines.push(Line::plain(Color::DarkGreen, format!("Author: {}", entry.author)));
            lines.push(Line::plain(Color::DarkBlue, format!("Date:   {}", entry.date)));
            if !entry.refs.is_empty() {
                lines.push(Line::plain(Color::DarkRed, format!("Refs:   {}", entry.refs)));
            }
            lines.push(Line::plain(Color::White, ""));
            lines.push(Line::plain(Color::White, entry.message.clone()));
        }

        lines
    }
}

// Rows of the commit pane (`inner_height` of it) that are for the list, the rest is the strip
// with the text of the commit under the cursor.
fn commit_list_height(inner_height: usize) -> usize {
    if inner_height >= DETAIL_ROWS + MIN_LIST_ROWS {
        inner_height - DETAIL_ROWS
    } else {
        inner_height
    }
}

// The refs of a commit for the list row: the first one and how many more there are, a commit
// with many branches and tags would take the row. The strip of the pane has the commit's text.
fn short_refs(refs: &str) -> String {
    let mut names = refs.split(", ");
    let first = names.next().unwrap_or("");
    match names.count() {
        0 => first.to_owned(),
        more => format!("{} +{}", first, more),
    }
}

// Cut a text in rows of at most `width` cells, at a space when the row has one. What does not fit
// in `max_rows` rows is replaced by "..." at the end of the last row.
fn wrap_text(text: &str, width: usize, max_rows: usize) -> Vec<String> {
    let mut rows = Vec::new();
    if width == 0 {
        return rows;
    }

    let mut rest: Vec<(char, usize)> = text.chars().map(shown_char).collect();
    while !rest.is_empty() && rows.len() < max_rows {
        // the chars that fit in the row, at least one so that the loop always ends
        let mut used = 0;
        let mut fit = rest
            .iter()
            .take_while(|(_, w)| {
                used += w;
                used <= width
            })
            .count()
            .max(1);
        if fit < rest.len() && rest[fit].0 != ' ' {
            // the row ends after the last space it has, the word that does not fit goes on the next one
            if let Some(space) = rest[..fit].iter().rposition(|(c, _)| *c == ' ').filter(|&space| space > 0) {
                fit = space;
            }
        }
        rows.push(rest[..fit].iter().map(|(c, _)| *c).collect::<String>().trim_end().to_owned());
        let skipped = rest[fit..].iter().take_while(|(c, _)| *c == ' ').count();
        rest.drain(..fit + skipped);
    }

    // the text goes on: show it with the dots, in the cells of the last row
    if !rest.is_empty() {
        if let Some(last) = rows.last_mut() {
            while !last.is_empty() && text_width(last) + 3 > width {
                last.pop();
            }
            last.push_str("...");
        }
    }
    rows
}

// Color of the status letter of a changed file.
fn status_color(status: &FileStatus) -> Color {
    match status {
        FileStatus::Modified => Color::DarkYellow,
        FileStatus::Added => Color::DarkGreen,
        FileStatus::Deleted | FileStatus::Unmerged => Color::DarkRed,
        FileStatus::Renamed | FileStatus::Copied => Color::DarkBlue,
        _ => Color::DarkGray,
    }
}

fn error_lines(text: &str) -> impl Iterator<Item = Line> + '_ {
    text.lines().map(|line| Line::plain(Color::DarkRed, line))
}

impl ModeTrait for Mode {
    fn on_enter(&mut self, ctx: &ModeContext, _info: ModeChangeInfo) {
        if let State::Waiting(_) = self.state {
            return;
        }
        self.state = State::Waiting(WaitOperation::Refresh);

        self.error.clear();
        self.filter.filter(self.entries.iter());
        self.select.saturate_cursor(self.filter.visible_indices().len());
        self.sync(ctx);

        request(ctx, self.query(), |_| Ok(()));
    }

    fn on_key(&mut self, ctx: &ModeContext, key: Key) -> ModeStatus {
        // a key ends the selection, and any input takes the notice away (a copy sets it again
        // when the button goes up)
        if !matches!(key, Key::Mouse(_)) {
            self.selecting = None;
        }
        self.notice.clear();

        // the text to search for is being typed
        match self.search_from {
            Some(origin) if !matches!(key, Key::Mouse(_)) => return self.on_key_search(ctx, key, origin),
            _ => (),
        }

        // / starts a search in the diff, from the tree or from the diff itself
        if key == Key::Char('/') && matches!(self.focus, Focus::Files | Focus::Diff) {
            self.focus = Focus::Diff;
            self.search_from = Some(self.diff_scroll);
            self.search.clear();
            return ModeStatus { pending_input: false };
        }

        // Tab moves the keys on to the next pane clockwise (files, diff, commits), Shift+Tab
        // counterclockwise, unless the filter text is being typed
        if matches!(key, Key::Tab | Key::BackTab) && !self.filter.has_focus() && !self.zoom {
            self.focus = match (self.focus, key == Key::Tab) {
                (Focus::Files, true) | (Focus::Commits, false) => Focus::Diff,
                (Focus::Diff, true) | (Focus::Files, false) => Focus::Commits,
                (Focus::Commits, true) | (Focus::Diff, false) => Focus::Files,
            };
            return ModeStatus { pending_input: false };
        }

        // v switches the diff between unified and side by side, from any pane
        if key == Key::Char('v') && !self.filter.has_focus() {
            self.unified = !self.unified;
            self.reset_diff_view();
            return ModeStatus { pending_input: false };
        }

        // W shows or hides the changes of white space, F the whole file or only the changes and
        // the lines around them: the diff is made again
        if !self.filter.has_focus() && matches!(key, Key::Char('W' | 'F')) {
            if key == Key::Char('W') {
                self.show_space = !self.show_space;
            } else {
                self.full_file = !self.full_file;
            }
            self.remake_diffs();
            self.sync(ctx);
            return ModeStatus { pending_input: false };
        }

        // z gives all the room to the diff, and takes it back
        if key == Key::Char('z') && !self.filter.has_focus() {
            self.zoom = !self.zoom;
            if self.zoom {
                self.focus = Focus::Diff;
            }
            return ModeStatus { pending_input: false };
        }

        // y, B, h and H work in every pane, unless the filter text is being typed
        if !self.filter.has_focus() && matches!(key, Key::Char('y' | 'B' | 'h' | 'H')) {
            match key {
                Key::Char('y') => self.copy_target(ctx),
                Key::Char('B') => self.open_pull_request(ctx),
                _ => self.show_history(ctx, key == Key::Char('H')),
            }
            return ModeStatus { pending_input: false };
        }

        let before = self.selected_source();
        let status = match key {
            Key::Mouse(mouse) => self.on_mouse(ctx, mouse),
            _ => self.on_key_pane(ctx, self.focus, key),
        };

        // Coming to the uncommitted changes (or marking a base while on them): look at the working
        // tree again, files may have been saved since the last time.
        if self.selected_source() != before && self.selected_entry().map_or(false, LogEntry::is_worktree) {
            self.forget_worktree();
        }

        // the cursor may have moved to another commit or file, or the list was cleared
        self.sync(ctx);

        status
    }

    fn on_response(&mut self, ctx: &ModeContext, response: ModeResponse) {
        let response = as_variant!(response, ModeResponse::Workspace).unwrap();
        match response {
            Response::Refresh(result, dirty) => {
                self.error.clear();
                self.state = State::Idle;

                // the working tree may have changed since it was looked at
                self.forget_worktree();

                match result {
                    Ok((start_index, entries)) => {
                        // a short page means git has nothing more
                        self.all_loaded = entries.len() < PAGE_SIZE;

                        // The uncommitted changes are the first row, the commits follow it. The row
                        // is there only while the working tree has changes: the first page says so,
                        // the pages after it keep what the list has. A new list has the cursor on
                        // its first row, the changes or else the newest commit.
                        let was_loaded = !self.entries.is_empty();
                        let had_row = self.worktree_rows();
                        match dirty {
                            Some(dirty) => {
                                self.entries.clear();
                                if dirty {
                                    self.entries.push(LogEntry::worktree());
                                }
                            }
                            None => self.entries.truncate(start_index + had_row),
                        }
                        self.entries.extend(entries);

                        // a reloaded list keeps the commit under the cursor, the row came or went
                        if was_loaded {
                            self.select.cursor = (self.select.cursor + self.worktree_rows()).saturating_sub(had_row);
                        }
                    }
                    Err(error) => {
                        self.entries.clear();
                        self.error = error;
                    }
                }

                self.filter.filter(self.entries.iter());
                self.select.saturate_cursor(self.filter.visible_indices().len());
            }
            Response::Files(hash, result) => {
                self.files_pending = None;
                evict_all_but(&mut self.files_cache, FILES_CACHE_MAX_LEN, self.tree_source.as_ref());
                self.files_cache.insert(hash, result.map(Arc::new));
            }
            Response::Notice(text) => self.notice = text,
            Response::Diff(key, options, result) => {
                self.diff_pending = None;
                // an answer made with options that were changed since is no use, the diff is asked
                // for again below
                if options == self.diff_options() {
                    evict_all_but(&mut self.diff_cache, DIFF_CACHE_MAX_LEN, self.diff_shown.as_ref());
                    self.diff_cache.insert(key.clone(), result.map(Arc::new));
                    if self.diff_shown.as_ref() == Some(&key) {
                        self.scroll_back_to_kept_line(ctx);
                    }
                }
            }
        }

        // show the files of the commit under the cursor and the diff of the file, ask for them
        // if still unknown (the cursor may have moved on while git was working)
        self.sync(ctx);
    }

    fn is_waiting_response(&self) -> bool {
        match self.state {
            State::Idle => false,
            State::Waiting(_) => true,
        }
    }

    fn header(&self) -> (&str, &str, &str) {
        let name = match self.state {
            State::Idle | State::Waiting(WaitOperation::Refresh) => "workspace",
            State::Waiting(WaitOperation::Reset) => "reset",
            State::Waiting(WaitOperation::Checkout) => "checkout",
            State::Waiting(WaitOperation::Merge) => "merge",
            State::Waiting(WaitOperation::Fetch) => "fetch",
            State::Waiting(WaitOperation::Pull) => "pull",
            State::Waiting(WaitOperation::Push) => "push",
        };

        if self.search_from.is_some() {
            return ("search", self.search.input(), "[enter]keep [esc]cancel");
        }

        // what the mouse did is shown in place of the help until the next key
        if !self.notice.is_empty() {
            return (name, &self.notice, "");
        }

        match self.focus {
            Focus::Commits => {
                let left_help =
                    "[m]mark [c]checkout [enter]details [y]copy [B]PR [d]zed [f]fetch [p]pull [P]push [g]gerrit [r/R]reset [M]merge";
                let right_help = "[tab]pane [o]mine/all [h/H]file/line history [ctrl+f]filter";
                (name, left_help, right_help)
            }
            Focus::Files => {
                let left_help = "[enter]read diff [left/right]close/open folder [/]search [v]split/unified";
                let right_help = "[e/d]zed [y]copy [B]PR [h/H]history [tab]pane";
                (name, left_help, right_help)
            }
            Focus::Diff => {
                let left_help = "[/]search [n/N]match []/[]hunk [}/{]file [v]split [F]full [W]space [z]zoom";
                let right_help = if self.zoom {
                    "[z]back [e/d/dbl-click]zed [y]copy [B]PR [h/H]history [esc]clear"
                } else {
                    "[e/d/dbl-click]zed [y]copy [B]PR [h/H]history [esc]clear [tab]pane"
                };
                (name, left_help, right_help)
            }
        }
    }

    fn draw(&self, drawer: &mut Drawer) {
        let layout = self.layout(drawer.viewport_size);

        for pane in PANES {
            let rect = Self::pane_rect(&layout, pane);
            if rect.w == 0 {
                continue;
            }
            let mut lines = self.pane_lines(pane, &layout);
            self.paint_selection(pane, rect, &mut lines);
            let bar = match pane {
                Focus::Diff => self.diff_bar(rect).map(|bar| (bar.thumb_start(self.diff_hscroll), bar.thumb)),
                _ => None,
            };
            drawer.pane(rect, &self.pane_title(pane), self.focus == pane, &lines, bar);
        }
    }
}

// Write the two sides of the changes of a file to files in the temp folder, for an editor that
// shows two files as a diff. A side that git does not have (a new or a deleted file) is empty.
// The new side of the working tree is the file itself.
fn write_diff_sides(backend: &dyn Backend, source: &DiffSource, path: &str) -> BackendResult<(PathBuf, PathBuf)> {
    let (old_rev, new_rev) = (source.old_revision(), source.new_revision());

    // one folder for each pair of revisions, the sides keep the name of the file for the editor
    // (its language comes from the extension)
    let label: String = format!("{}-{}", old_rev, new_rev.unwrap_or("worktree"))
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' })
        .collect();
    let name = path.rsplit('/').next().unwrap_or(path);
    let dir = std::env::temp_dir().join("gituse-diff").join(label);

    let write_side = |side: &str, text: String| -> BackendResult<PathBuf> {
        let folder = dir.join(side);
        fs::create_dir_all(&folder).map_err(|error| error.to_string())?;
        let file = folder.join(name);
        fs::write(&file, text).map_err(|error| error.to_string())?;
        Ok(file)
    };

    let old = write_side("old", backend.file_at(&old_rev, path).unwrap_or_default())?;
    let new = match new_rev {
        Some(rev) => write_side("new", backend.file_at(rev, path).unwrap_or_default())?,
        None if worktree_file(path).exists() => worktree_file(path),
        None => write_side("new", String::new())?,
    };
    Ok((old, new))
}

// The file of a path of git in the working tree, written the way Windows writes paths (the paths
// of git have / in them).
fn worktree_file(path: &str) -> PathBuf {
    let relative = path.replace('/', std::path::MAIN_SEPARATOR_STR);
    std::env::current_dir().map(|dir| dir.join(&relative)).unwrap_or_else(|_| relative.into())
}

// Make room in a cache that is full by dropping all of it but the entry that is on the screen,
// which would otherwise be asked from git again at once.
fn evict_all_but<K: Hash + Eq, V>(cache: &mut HashMap<K, V>, max_len: usize, keep: Option<&K>) {
    if cache.len() >= max_len {
        cache.retain(|key, _| Some(key) == keep);
    }
}

// Run `f` on a thread, then load the first page of commits again (the list may have changed),
// and look whether the working tree has uncommitted changes.
fn request<F>(ctx: &ModeContext, query: LogQuery, f: F)
where
    F: 'static + Send + Sync + FnOnce(&dyn Backend) -> BackendResult<()>,
{
    let ctx = ctx.clone();
    thread::spawn(move || {
        let result = f(ctx.backend.deref()).and_then(|_| {
            // git status is slow on a big repository: let it run while the log is read
            let status = {
                let ctx = ctx.clone();
                thread::spawn(move || ctx.backend.status().map(|info| !info.entries.is_empty()))
            };
            let page = ctx.backend.log_since(0, PAGE_SIZE, query.base, &query.scope)?;
            // a status that cannot be read counts as no changes, the commits are still worth showing
            let dirty = status.join().ok().and_then(Result::ok).unwrap_or(false);
            Ok((page, dirty))
        });
        let response = match result {
            Ok((page, dirty)) => Response::Refresh(Ok(page), Some(dirty)),
            Err(error) => Response::Refresh(Err(error), None),
        };
        ctx.event_sender.send_response(ModeResponse::Workspace(response));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scroll_bar_thumb_follows_the_scroll() {
        // 100 cells of code more than the 30 that are seen: the thumb is a fifth of the track
        let bar = HBar::new(100, 30).unwrap();
        assert_eq!(bar.thumb, 6);
        assert_eq!(bar.thumb_start(0), 0);
        assert_eq!(bar.thumb_start(100), 24);
        assert_eq!(bar.thumb_start(50), 12);
        // the way back, and the ends are held
        assert_eq!(bar.hscroll_at(0), 0);
        assert_eq!(bar.hscroll_at(24), 100);
        assert_eq!(bar.hscroll_at(99), 100);
        assert_eq!(bar.hscroll_at(12), 50);
        // no bar when there is nothing to scroll or no room
        assert!(HBar::new(0, 30).is_none());
        assert!(HBar::new(10, 1).is_none());
    }

    #[test]
    fn text_is_wrapped_at_spaces() {
        let rows = wrap_text("fix the long running message of a commit", 12, 5);
        assert_eq!(rows, ["fix the long", "running", "message of a", "commit"]);
    }

    #[test]
    fn word_longer_than_a_row_is_cut() {
        assert_eq!(wrap_text("abcdefghij", 4, 5), ["abcd", "efgh", "ij"]);
    }

    #[test]
    fn rest_that_does_not_fit_ends_with_dots() {
        let rows = wrap_text("one two three four five six", 9, 2);
        assert_eq!(rows, ["one two", "three..."]);
        assert!(rows.iter().all(|row| text_width(row) <= 9));
    }

    #[test]
    fn wide_chars_count_two_cells() {
        // 3 wide chars take 6 cells: two rows of 4 cells hold 2 + 1 of them
        assert_eq!(wrap_text("\u{4e2d}\u{6587}\u{5b57}", 4, 3), ["\u{4e2d}\u{6587}", "\u{5b57}"]);
        // a row narrower than a wide char still takes one, so the loop ends
        assert_eq!(wrap_text("\u{4e2d}\u{6587}", 1, 5).len(), 2);
    }

    #[test]
    fn refs_are_counted() {
        assert_eq!(short_refs("HEAD -> master"), "HEAD -> master");
        assert_eq!(short_refs("HEAD -> master, origin/master, tag: v1"), "HEAD -> master +2");
    }

    #[test]
    fn strip_is_left_out_of_a_small_pane() {
        assert_eq!(commit_list_height(30), 30 - DETAIL_ROWS);
        assert_eq!(commit_list_height(DETAIL_ROWS + MIN_LIST_ROWS - 1), DETAIL_ROWS + MIN_LIST_ROWS - 1);
    }
}
