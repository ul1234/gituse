use bounded_vec_deque::BoundedVecDeque;
use std::{path::Path, sync::Arc};

use crate::{application::EventSender, backend::Backend, platform::Key, tool::*, ui::Drawer};

pub mod branches;
pub mod diff;
pub mod file_diff;
pub mod file_tree;
pub mod log;
pub mod message_input;
pub mod revision_details;
pub mod selection;
pub mod stash;
pub mod stash_details;
pub mod status;
pub mod syntax;
pub mod tags;
pub mod word_diff;
pub mod workspace;

pub enum ModeResponse {
    Status(status::Response),
    Log(log::Response),
    RevisionDetails(revision_details::Response),
    Branches(branches::Response),
    Tags(tags::Response),
    Stash(stash::Response),
    Diff(diff::Response),
    StashDetails(stash_details::Response),
    _MessageInput(message_input::Response),
    Workspace(workspace::Response),
}
impl ModeResponse {
    pub fn mode_kind(&self) -> ModeKind {
        match self {
            ModeResponse::Status(_) => ModeKind::Status,
            ModeResponse::Log(_) => ModeKind::Log,
            ModeResponse::RevisionDetails(_) => ModeKind::RevisionDetails,
            ModeResponse::Branches(_) => ModeKind::Branches,
            ModeResponse::Tags(_) => ModeKind::Tags,
            ModeResponse::Stash(_) => ModeKind::Stash,
            ModeResponse::Diff(_) => ModeKind::Diff,
            ModeResponse::StashDetails(_) => ModeKind::StashDetails,
            ModeResponse::_MessageInput(_) => ModeKind::MessageInput,
            ModeResponse::Workspace(_) => ModeKind::Workspace,
        }
    }
}

#[derive(Clone, Debug)]
pub enum Mode {
    Status(status::Mode),
    Log(log::Mode),
    RevisionDetails(revision_details::Mode),
    Branches(branches::Mode),
    Tags(tags::Mode),
    Stash(stash::Mode),
    Diff(diff::Mode),
    StashDetails(stash_details::Mode),
    MessageInput(message_input::Mode),
    Workspace(workspace::Mode),
}
impl Default for Mode {
    fn default() -> Self {
        Self::Workspace(workspace::Mode::default())
    }
}

impl Mode {
    fn default_from_mode_kind(mode_kind: ModeKind) -> Self {
        match mode_kind {
            ModeKind::Status => Self::Status(status::Mode::default()),
            ModeKind::Log => Self::Log(log::Mode::default()),
            ModeKind::RevisionDetails => Self::RevisionDetails(revision_details::Mode::default()),
            ModeKind::Branches => Self::Branches(branches::Mode::default()),
            ModeKind::Tags => Self::Tags(tags::Mode::default()),
            ModeKind::Stash => Self::Stash(stash::Mode::default()),
            ModeKind::Diff => Self::Diff(diff::Mode::default()),
            ModeKind::StashDetails => Self::StashDetails(stash_details::Mode::default()),
            ModeKind::MessageInput => Self::MessageInput(message_input::Mode::default()),
            ModeKind::Workspace => Self::Workspace(workspace::Mode::default()),
        }
    }

    fn mode(&mut self) -> &mut dyn ModeTrait {
        match self {
            Self::Status(mode) => mode,
            Self::Log(mode) => mode,
            Self::RevisionDetails(mode) => mode,
            Self::Branches(mode) => mode,
            Self::Tags(mode) => mode,
            Self::Stash(mode) => mode,
            Self::Diff(mode) => mode,
            Self::StashDetails(mode) => mode,
            Self::MessageInput(mode) => mode,
            Self::Workspace(mode) => mode,
        }
    }

    pub fn mode_kind(&self) -> ModeKind {
        match self {
            Self::Status(_) => ModeKind::Status,
            Self::Log(_) => ModeKind::Log,
            Self::RevisionDetails(_) => ModeKind::RevisionDetails,
            Self::Branches(_) => ModeKind::Branches,
            Self::Tags(_) => ModeKind::Tags,
            Self::Stash(_) => ModeKind::Stash,
            Self::Diff(_) => ModeKind::Diff,
            Self::StashDetails(_) => ModeKind::StashDetails,
            Self::MessageInput(_) => ModeKind::MessageInput,
            Self::Workspace(_) => ModeKind::Workspace,
        }
    }
}

pub const BOUNDED_VEC_DEQUE_MAX_LEN: usize = 5;
#[derive(Debug)]
pub struct ModeBuf {
    mode: Mode,
    history: BoundedVecDeque<Mode>,
}
impl Default for ModeBuf {
    fn default() -> Self {
        Self { mode: Mode::default(), history: BoundedVecDeque::<Mode>::new(BOUNDED_VEC_DEQUE_MAX_LEN) }
    }
}

impl ModeBuf {
    pub fn mode(&mut self) -> &mut dyn ModeTrait {
        self.mode.mode()
    }

    pub fn mode_kind(&self) -> ModeKind {
        self.mode.mode_kind()
    }

    pub fn enter_mode(&mut self, ctx: &ModeContext, mode_kind: ModeKind, info: ModeChangeInfo) {
        if self.mode.mode_kind() != mode_kind {
            // The debug text of a mode holds all its lists: build it only when it will be written.
            if LOG_TO_FILE_ENABLE {
                log(format!("before enter mode to {:?}:\n {:?}\n", mode_kind, self.mode));
            }
            // the old mode goes to the history as it is, a copy would clone all its lists
            let old = std::mem::replace(&mut self.mode, Mode::default_from_mode_kind(mode_kind));
            self.history.push_back(old);
        } else {
            self.mode = Mode::default_from_mode_kind(mode_kind);
        }
        self.mode().on_enter(ctx, info);
    }

    pub fn revert_mode(&mut self, _ctx: &ModeContext) {
        //log(format!("revert: \n "));
        if let Some(mode) = self.history.pop_back() {
            if LOG_TO_FILE_ENABLE {
                log(format!("revert to mode: \n {:?}\n", mode));
            }
            self.mode = mode;
        }
    }
}

pub struct ModeChangeInfo {
    from: ModeKind,
    info: Option<ModeInfo>,
}
pub enum ModeInfo {
    RevisionDetails(String),
    StashDetails(usize),
    MessageInput(message_input::ModeInfo),
}

impl ModeChangeInfo {
    pub fn new(from: ModeKind) -> Self {
        Self { from, info: None }
    }

    pub fn revision(from: ModeKind, revision: String) -> Self {
        Self { from, info: Some(ModeInfo::RevisionDetails(revision)) }
    }

    pub fn stash(from: ModeKind, stash_id: usize) -> Self {
        Self { from, info: Some(ModeInfo::StashDetails(stash_id)) }
    }

    pub fn message_input<S: Into<String>>(
        from: ModeKind,
        not_empty: bool,
        placeholder: S,
        on_submit: fn(&ModeContext, String),
    ) -> Self {
        Self {
            from,
            info: Some(ModeInfo::MessageInput(message_input::ModeInfo::new(not_empty, placeholder.into(), on_submit))),
        }
    }
}

#[derive(Clone, PartialEq, Debug)]
pub enum ModeKind {
    Status,
    Log,
    RevisionDetails,
    Branches,
    Tags,
    Stash,
    Diff,
    StashDetails,
    MessageInput,
    Workspace,
}
impl Default for ModeKind {
    fn default() -> Self {
        Self::Workspace
    }
}

pub trait ModeTrait {
    fn on_enter(&mut self, ctx: &ModeContext, info: ModeChangeInfo);
    fn on_key(&mut self, ctx: &ModeContext, key: Key) -> ModeStatus;
    fn is_waiting_response(&self) -> bool;
    fn on_response(&mut self, ctx: &ModeContext, response: ModeResponse);
    fn header(&self) -> (&str, &str, &str);
    fn draw(&self, drawer: &mut Drawer);
}

/// The place in a file the editor was at when the program was started from it.
#[derive(Clone, PartialEq, Debug)]
pub struct EditorPos {
    /// Path from the root of the repository, with / in it as git writes it.
    pub path: String,
    pub line: u32,
}
impl EditorPos {
    /// None when the file is not in the repository at `root`, or is not there at all.
    pub fn new(root: &Path, file: &str, line: u32) -> Option<Self> {
        // Both sides are resolved, so that links and the spelling of the drive and the folders
        // do not matter. A path that is not absolute is no place the editor can have told.
        let file = Path::new(file);
        if !file.is_absolute() {
            return None;
        }
        let file = file.canonicalize().ok()?;
        let relative = file.strip_prefix(root.canonicalize().ok()?).ok()?;
        let names: Vec<_> = relative.components().map(|part| part.as_os_str().to_string_lossy()).collect();
        Some(Self { path: names.join("/"), line: line.max(1) })
    }
}

#[derive(Clone)]
pub struct ModeContext {
    pub backend: Arc<dyn Backend>,
    pub event_sender: EventSender,
    pub viewport_size: (u16, u16),
    /// Where the editor was, when the program was started with it.
    pub editor: Option<EditorPos>,
}

pub struct ModeStatus {
    pub pending_input: bool,
}

#[derive(Default, Clone, Debug)]
pub struct Output {
    text: String,
    line_count: usize,
    scroll: usize,
}
impl Output {
    pub fn new(text: String) -> Self {
        let mut output = Output::default();
        output.set(text);
        output
    }

    pub fn set(&mut self, output: String) {
        self.text = output;
        self.line_count = self.text.lines().count();
        self.scroll = 0;
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn line_count(&self) -> usize {
        self.line_count
    }

    pub fn lines_from_scroll<'a>(&'a self) -> impl 'a + Iterator<Item = &'a str> {
        self.text.lines().skip(self.scroll)
    }

    pub fn on_key(&mut self, available_height: usize, key: Key) {
        self.scroll = scrolled(self.scroll, self.line_count, available_height, key);
    }
}

/// First visible row after a scroll key, for `line_count` rows in a window of `available_height`
/// rows. The last page stays full.
pub fn scrolled(scroll: usize, line_count: usize, available_height: usize, key: Key) -> usize {
    let half_height = available_height / 2;

    let scroll = match key {
        Key::Down => scroll + 1,
        Key::Up => scroll.saturating_sub(1),
        Key::Home => 0,
        Key::End => usize::MAX,
        Key::PageDown => scroll + half_height,
        Key::PageUp => scroll.saturating_sub(half_height),
        _ => scroll,
    };

    line_count.saturating_sub(available_height).min(scroll)
}

#[derive(Default, Clone, Debug)]
pub struct ReadLine {
    input: String,
}
impl ReadLine {
    pub fn clear(&mut self) {
        self.input.clear();
    }

    pub fn input(&self) -> &str {
        &self.input
    }

    pub fn on_key(&mut self, key: Key) {
        match key {
            Key::Home | Key::Ctrl('u') => self.input.clear(),
            Key::Ctrl('w') => {
                fn is_word(c: char) -> bool {
                    c.is_alphanumeric() || c == '_'
                }

                fn rfind_boundary(mut chars: std::str::Chars, f: fn(&char) -> bool) -> usize {
                    match chars.rfind(f) {
                        Some(c) => chars.as_str().len() + c.len_utf8(),
                        None => 0,
                    }
                }

                let mut chars = self.input.chars();
                if let Some(c) = chars.next_back() {
                    let len = if is_word(c) {
                        rfind_boundary(chars, |&c| !is_word(c))
                    } else if c.is_ascii_whitespace() {
                        rfind_boundary(chars, |&c| is_word(c) || !c.is_ascii_whitespace())
                    } else {
                        rfind_boundary(chars, |&c| is_word(c) || c.is_ascii_whitespace())
                    };
                    self.input.truncate(len);
                }
            }
            Key::Backspace => {
                if let Some((last_char_index, _)) = self.input.char_indices().next_back() {
                    self.input.truncate(last_char_index);
                }
            }
            Key::Char(c) => self.input.push(c),
            _ => (),
        }
    }
}

pub enum SelectMenuAction {
    None,
    Toggle(usize),
    ToggleAll,
}

#[derive(Default, Clone, Debug)]
pub struct SelectMenu {
    pub cursor: usize,
    pub scroll: usize, // index of the first line when scrolling
}
impl SelectMenu {
    pub fn saturate_cursor(&mut self, entries_len: usize) {
        self.cursor = entries_len.saturating_sub(1).min(self.cursor);
    }

    /// Scroll the minimum needed to bring the cursor into a window of `available_height` rows.
    pub fn show_cursor(&mut self, available_height: usize) {
        if self.cursor < self.scroll {
            self.scroll = self.cursor;
        } else if self.cursor >= self.scroll + available_height {
            self.scroll = self.cursor + 1 - available_height;
        }
    }

    pub fn on_remove_entry(&mut self, index: usize) {
        if index <= self.cursor {
            self.cursor = self.cursor.saturating_sub(1);
        }
    }

    pub fn on_key(&mut self, entries_len: usize, available_height: usize, key: Key) -> SelectMenuAction {
        let half_height = available_height / 2;

        self.cursor = match key {
            Key::Down | Key::Ctrl('n') | Key::Char('j') => self.cursor + 1,
            Key::Up | Key::Ctrl('p') | Key::Char('k') => self.cursor.saturating_sub(1),
            Key::Ctrl('h') | Key::Home => 0,
            Key::Ctrl('e') | Key::End => usize::MAX,
            Key::Ctrl('d') | Key::PageDown => self.cursor + half_height,
            Key::Ctrl('u') | Key::PageUp => self.cursor.saturating_sub(half_height),
            _ => self.cursor,
        };

        self.saturate_cursor(entries_len);

        self.show_cursor(available_height);

        match key {
            Key::Char(' ') if self.cursor < entries_len => SelectMenuAction::Toggle(self.cursor),
            Key::Char('a') => SelectMenuAction::ToggleAll,
            _ => SelectMenuAction::None,
        }
    }
}

pub trait FilterEntry {
    fn fuzzy_matches(&self, pattern: &str) -> bool;
}

#[derive(Default, Clone, Debug)]
pub struct Filter {
    has_focus: bool,
    readline: ReadLine,
    visible_indices: Vec<usize>,
}
impl Filter {
    pub fn clear(&mut self) {
        self.has_focus = false;
        self.readline.clear();
        self.visible_indices.clear();
    }

    pub fn enter(&mut self) {
        self.has_focus = true;
        self.readline.clear();
    }

    pub fn on_key(&mut self, key: Key) {
        if key.is_submit() || key == Key::Ctrl('f') {
            self.has_focus = false;
        } else if key.is_cancel() {
            self.has_focus = false;
            self.readline.clear();
        } else {
            self.readline.on_key(key);
        }
    }

    pub fn filter<'entries, I, E>(&mut self, entries: I)
    where
        I: 'entries + Iterator<Item = &'entries E>,
        E: 'entries + FilterEntry,
    {
        self.visible_indices.clear();
        for (i, entry) in entries.enumerate() {
            if entry.fuzzy_matches(self.as_str()) {
                self.visible_indices.push(i);
            }
        }
    }

    pub fn on_remove_entry(&mut self, entry_index: usize) {
        for i in (0..self.visible_indices.len()).rev() {
            if entry_index < i {
                self.visible_indices[i] -= 1;
            } else if entry_index == i {
                self.visible_indices.remove(i);
            } else {
                break;
            }
        }
    }

    pub fn get_visible_index(&self, index: usize) -> Option<usize> {
        self.visible_indices.get(index).cloned()
    }

    pub fn visible_indices(&self) -> &[usize] {
        &self.visible_indices
    }

    pub fn is_filtering(&self) -> bool {
        self.has_focus || !self.readline.input().is_empty()
    }

    pub fn has_focus(&self) -> bool {
        self.has_focus
    }

    pub fn as_str(&self) -> &str {
        self.readline.input()
    }
}

pub fn fuzzy_matches(text: &str, pattern: &str) -> bool {
    let mut pattern_chars = pattern.chars();
    let mut pattern_char = match pattern_chars.next() {
        Some(c) => c,
        None => return true,
    };

    let mut previous_matched_index = 0;
    let mut was_alphanumeric = false;

    for (i, text_char) in text.char_indices() {
        if text_char.eq_ignore_ascii_case(&pattern_char) {
            let is_alphanumeric = text_char.is_ascii_alphanumeric();
            let matched = !is_alphanumeric || !was_alphanumeric || previous_matched_index + 1 == i;
            was_alphanumeric = is_alphanumeric;

            if matched {
                previous_matched_index = i;
                pattern_char = match pattern_chars.next() {
                    Some(c) => c,
                    None => return true,
                };
            }
        }
    }

    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editor_place_is_a_path_from_the_root() {
        let root = std::env::current_dir().unwrap();
        let file = root.join("src").join("mode.rs");
        let editor = EditorPos::new(&root, file.to_str().unwrap(), 0).unwrap();
        assert_eq!(editor, EditorPos { path: "src/mode.rs".to_owned(), line: 1 });
    }

    #[test]
    fn editor_place_outside_the_repository_is_none() {
        let root = std::env::current_dir().unwrap();
        let outside = std::env::temp_dir();
        assert_eq!(EditorPos::new(&root, outside.to_str().unwrap(), 5), None);
        // a relative path, or the "none" a task puts where it has no file, is no place
        assert_eq!(EditorPos::new(&root, "none", 5), None);
        assert_eq!(EditorPos::new(&root, "src/mode.rs", 5), None);
    }
}
