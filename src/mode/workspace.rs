use std::{
    collections::{HashMap, HashSet},
    ops::Deref,
    sync::Arc,
    thread,
};

use crate::{
    backend::{Backend, BackendResult, FileStatus, LogEntry, RevisionEntry, BASE_BRANCH},
    mode::{
        file_tree::{build_rows, TreeRow, TreeRowKind},
        *,
    },
    platform::Key,
    ui::{Color, Drawer, Layout, Line, Span},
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

pub enum Response {
    Refresh(BackendResult<(usize, Vec<LogEntry>)>),
    // the changed files of one commit (identified by its hash)
    Files(String, BackendResult<Vec<RevisionEntry>>),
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
}
impl Default for Focus {
    fn default() -> Self {
        Self::Commits
    }
}

/// The main screen: files on the left top, commits on the left bottom, the diff on the right.
/// For now the right pane shows the details of the commit under the cursor.
#[derive(Default, Clone, Debug)]
pub struct Mode {
    state: State,
    focus: Focus,
    entries: Vec<LogEntry>,
    // error text of the last git call, shown instead of the commits
    error: String,
    select: SelectMenu,
    filter: Filter,
    // false: only my commits (not on the base branch, no merges), true: the whole history
    show_all: bool,
    // true when git has no more commits to give, so the cursor at the end does not ask again
    all_loaded: bool,

    // changed files already known, by commit hash
    files_cache: HashMap<String, Files>,
    // hash of the commit whose files git is being asked for. One request at a time: when a fast
    // cursor passes many commits only the one it stops on is asked for after the current answer.
    files_pending: Option<String>,
    // commit the rows of the tree belong to, empty when the tree is empty
    tree_hash: String,
    // folders the user closed (full paths)
    collapsed: HashSet<String>,
    tree_rows: Vec<TreeRow>,
    file_select: SelectMenu,
}
impl Mode {
    // The base branch to hide, None when the whole history is shown.
    fn base(&self) -> Option<&'static str> {
        if self.show_all {
            None
        } else {
            Some(BASE_BRANCH)
        }
    }

    // Rows of the commit pane that can hold commits (the filter text takes one row).
    fn visible_height(&self, ctx: &ModeContext) -> usize {
        let rows = Layout::new(ctx.viewport_size).commits.inner_height();
        if self.filter.is_filtering() {
            rows.saturating_sub(1)
        } else {
            rows
        }
    }

    fn selected_entry(&self) -> Option<&LogEntry> {
        self.filter.get_visible_index(self.select.cursor).map(|i| &self.entries[i])
    }

    // Hash of the commit under the cursor. The graph lines that git prints between commits have
    // no hash, they are not commits.
    fn selected_hash(&self) -> Option<&str> {
        self.selected_entry().map(|e| e.hash.as_str()).filter(|hash| !hash.is_empty())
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
        match self.files_cache.get(&self.tree_hash) {
            Some(Ok(entries)) => entries.as_slice(),
            _ => &[],
        }
    }

    fn clear_tree(&mut self) {
        self.tree_hash.clear();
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

    // Keep the file tree in step with the commit under the cursor: show its files when they are
    // known, else ask git for them.
    fn sync_files(&mut self, ctx: &ModeContext) {
        let hash = match self.selected_hash() {
            Some(hash) => hash.to_owned(),
            None => {
                self.clear_tree();
                return;
            }
        };

        if self.files_cache.contains_key(&hash) {
            if self.tree_hash != hash {
                self.tree_hash = hash;
                self.collapsed.clear();
                self.file_select = SelectMenu::default();
                self.rebuild_tree();
            }
            return;
        }

        // not known yet: the tree stays empty until the answer comes
        self.clear_tree();
        if self.files_pending.is_none() {
            self.files_pending = Some(hash.clone());
            let ctx = ctx.clone();
            thread::spawn(move || {
                let result = ctx.backend.changed_files(&hash);
                ctx.event_sender.send_response(ModeResponse::Workspace(Response::Files(hash, result)));
            });
        }
    }

    fn on_key_commits(&mut self, ctx: &ModeContext, key: Key) -> ModeStatus {
        if self.filter.has_focus() {
            self.filter.on_key(key);
            self.filter.filter(self.entries.iter());
            self.select.saturate_cursor(self.filter.visible_indices().len());

            return ModeStatus { pending_input: true };
        }

        let available_height = self.visible_height(ctx);
        self.select.on_key(self.filter.visible_indices().len(), available_height, key);

        let current_entry_index = self.filter.get_visible_index(self.select.cursor);

        // The cursor reached the last loaded commit: ask git for the next page.
        let at_last_entry = current_entry_index.map(|i| i + 1 == self.entries.len()).unwrap_or(false);
        if matches!(self.state, State::Idle) && !self.all_loaded && at_last_entry {
            self.state = State::Waiting(WaitOperation::Refresh);
            let start = self.entries.len();
            let base = self.base();
            let ctx = ctx.clone();
            thread::spawn(move || {
                let result = ctx.backend.log_since(start, PAGE_SIZE, base);
                ctx.event_sender.send_response(ModeResponse::Workspace(Response::Refresh(result)));
            });
        }

        if let Key::Enter = key {
            if let Some(i) = current_entry_index {
                let hash = self.entries[i].hash.clone();
                ctx.event_sender
                    .send_mode_change(ModeKind::RevisionDetails, ModeChangeInfo::revision(ModeKind::Workspace, hash));
            }
        } else if let Key::Ctrl('f') = key {
            self.filter.enter();
        } else if let State::Idle = self.state {
            match key {
                // switch between my commits and the whole history
                Key::Char('o') => {
                    self.show_all = !self.show_all;
                    self.state = State::Waiting(WaitOperation::Refresh);
                    self.entries.clear();
                    self.error.clear();
                    self.all_loaded = false;
                    self.select = SelectMenu::default();
                    self.filter.filter(self.entries.iter());
                    request(ctx, self.base(), |_| Ok(()));
                }
                Key::Char('c') => {
                    if let Some(i) = current_entry_index {
                        self.state = State::Waiting(WaitOperation::Checkout);
                        let revision = self.entries[i].hash.clone();
                        request(ctx, self.base(), move |b| b.checkout(&revision));
                    }
                }
                Key::Char('r') => {
                    if let Some(i) = current_entry_index {
                        self.state = State::Waiting(WaitOperation::Reset);
                        let revision = self.entries[i].hash.clone();
                        request(ctx, self.base(), move |b| b.reset(&revision));
                    }
                }
                Key::Char('R') => {
                    self.state = State::Waiting(WaitOperation::Reset);
                    request(ctx, self.base(), move |b| b.reset(""));
                }
                Key::Char('m') => {
                    if let Some(i) = current_entry_index {
                        self.state = State::Waiting(WaitOperation::Merge);
                        let revision = self.entries[i].hash.clone();
                        request(ctx, self.base(), move |b| b.merge(&revision));
                    }
                }
                Key::Char('f') => {
                    self.state = State::Waiting(WaitOperation::Fetch);
                    request(ctx, self.base(), Backend::fetch);
                }
                Key::Char('p') => {
                    self.state = State::Waiting(WaitOperation::Pull);
                    request(ctx, self.base(), Backend::pull);
                }
                Key::Char('P') => {
                    self.state = State::Waiting(WaitOperation::Push);
                    request(ctx, self.base(), Backend::push);
                }
                Key::Char('g') => {
                    self.state = State::Waiting(WaitOperation::Push);
                    request(ctx, self.base(), Backend::push_gerrit); // push to gerrit
                }
                _ => (),
            }
        }

        ModeStatus { pending_input: false }
    }

    fn on_key_files(&mut self, ctx: &ModeContext, key: Key) -> ModeStatus {
        let available_height = Layout::new(ctx.viewport_size).files.inner_height();
        // the toggle actions of the select menu (space, a) are not used here
        self.file_select.on_key(self.tree_rows.len(), available_height, key);

        // only a folder under the cursor is of interest: its path and if it is closed
        let dir = match self.tree_rows.get(self.file_select.cursor) {
            Some(TreeRow { kind: TreeRowKind::Dir { path, collapsed }, .. }) => Some((path.clone(), *collapsed)),
            _ => None,
        };
        match (key, dir) {
            // open or close a folder; Right only opens, Left only closes
            (Key::Enter | Key::Char(' '), Some((path, _)))
            | (Key::Right, Some((path, true)))
            | (Key::Left, Some((path, false))) => self.toggle_folder(path),
            // nothing left to close: give the keys back to the commit list
            (Key::Left, _) => self.focus = Focus::Commits,
            _ => (),
        }

        // Left is "back" for the whole program, but here it belongs to the tree
        ModeStatus { pending_input: key == Key::Left }
    }

    fn commit_lines(&self, height: usize) -> Vec<Line> {
        let mut lines = Vec::new();

        if self.filter.is_filtering() {
            lines.push(Line::new(Color::DarkRed, vec![Span::new(Color::White, format!("filter:{}", self.filter.as_str()))]));
        }

        if !self.error.is_empty() {
            lines.extend(error_lines(&self.error));
            return lines;
        }

        let cursor_bg = self.cursor_bg(Focus::Commits);

        let rows = height.saturating_sub(lines.len());
        let visible = self.filter.visible_indices();
        for (i, &entry_index) in visible.iter().enumerate().skip(self.select.scroll).take(rows) {
            let entry = &self.entries[entry_index];
            let hovered = i == self.select.cursor;
            let color = |color: Color| if hovered { Color::White } else { color };

            let mut spans = Vec::new();
            if !entry.graph.is_empty() {
                spans.push(Span::new(color(Color::White), format!("{} ", entry.graph)));
            }
            spans.push(Span::new(color(Color::DarkYellow), format!("{} ", entry.hash)));
            if !entry.refs.is_empty() {
                spans.push(Span::new(color(Color::DarkRed), format!("({}) ", entry.refs)));
            }
            spans.push(Span::new(color(Color::White), entry.message.clone()));

            lines.push(Line::new(if hovered { cursor_bg } else { Color::Black }, spans));
        }

        if self.entries.is_empty() {
            let text = match self.state {
                State::Idle => "no commits",
                State::Waiting(_) => "working...",
            };
            lines.push(Line::plain(Color::DarkYellow, text));
        }

        lines
    }

    fn file_lines(&self, height: usize) -> Vec<Line> {
        let mut lines = Vec::new();

        if self.tree_rows.is_empty() {
            // say why there is nothing to show
            if let Some(hash) = self.selected_hash() {
                match self.files_cache.get(hash) {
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

    fn detail_lines(&self) -> Vec<Line> {
        let mut lines = Vec::new();

        if let Some(entry) = self.selected_entry() {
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
        self.sync_files(ctx);

        request(ctx, self.base(), |_| Ok(()));
    }

    fn on_key(&mut self, ctx: &ModeContext, key: Key) -> ModeStatus {
        // Tab moves the keys between the file tree and the commit list (unless the filter text is
        // being typed)
        if key == Key::Tab && !self.filter.has_focus() {
            self.focus = match self.focus {
                Focus::Commits => Focus::Files,
                Focus::Files => Focus::Commits,
            };
            return ModeStatus { pending_input: false };
        }

        let status = match self.focus {
            Focus::Commits => self.on_key_commits(ctx, key),
            Focus::Files => self.on_key_files(ctx, key),
        };

        // the cursor may have moved to another commit, or the list was cleared
        self.sync_files(ctx);

        status
    }

    fn on_response(&mut self, ctx: &ModeContext, response: ModeResponse) {
        let response = as_variant!(response, ModeResponse::Workspace).unwrap();
        match response {
            Response::Refresh(result) => {
                self.error.clear();
                self.state = State::Idle;

                match result {
                    Ok((start_index, entries)) => {
                        // a short page means git has nothing more
                        self.all_loaded = entries.len() < PAGE_SIZE;
                        self.entries.truncate(start_index);
                        self.entries.extend(entries);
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
                if self.files_cache.len() >= FILES_CACHE_MAX_LEN {
                    self.files_cache.clear();
                }
                self.files_cache.insert(hash, result.map(Arc::new));
            }
        }

        // show the files of the commit under the cursor, ask for them if still unknown (the
        // cursor may have moved on while git was working)
        self.sync_files(ctx);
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

        match self.focus {
            Focus::Commits => {
                let left_help = "[c]checkout [enter]details [f]fetch [p]pull [P]push [g]gerrit [r]reset [R]reset to remote";
                let right_help = "[tab]files [o]mine/all [arrows]move [ctrl+f]filter";
                (name, left_help, right_help)
            }
            Focus::Files => {
                let left_help = "[enter]open/close folder [right]open [left]close/back to commits";
                let right_help = "[tab]commits [arrows]move";
                (name, left_help, right_help)
            }
        }
    }

    fn draw(&self, drawer: &mut Drawer) {
        let layout = Layout::new(drawer.viewport_size);

        let file_count = self.tree_entries().len();
        let title = if file_count > 0 { format!("Files ({})", file_count) } else { "Files".to_owned() };
        drawer.pane(layout.files, &title, self.focus == Focus::Files, &self.file_lines(layout.files.inner_height()));

        let title = format!("Commits [{}]", if self.show_all { "all" } else { "mine" });
        drawer.pane(layout.commits, &title, self.focus == Focus::Commits, &self.commit_lines(layout.commits.inner_height()));

        drawer.pane(layout.diff, "Details", false, &self.detail_lines());
    }
}

// Run `f` on a thread, then load the first page of commits again (the list may have changed).
fn request<F>(ctx: &ModeContext, base: Option<&'static str>, f: F)
where
    F: 'static + Send + Sync + FnOnce(&dyn Backend) -> BackendResult<()>,
{
    let ctx = ctx.clone();
    thread::spawn(move || {
        let result = f(ctx.backend.deref()).and_then(|_| ctx.backend.log_since(0, PAGE_SIZE, base));
        ctx.event_sender.send_response(ModeResponse::Workspace(Response::Refresh(result)));
    });
}
