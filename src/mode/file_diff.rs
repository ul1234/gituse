use std::{borrow::Cow, ops::Range, sync::OnceLock};

use crate::{
    mode::{
        syntax::{self, Highlighter, Token},
        word_diff::pair_lines,
    },
    ui::{char_width, shown_char, text_width, Color, Line, Span},
};

// Longest diff that is kept. A generated or minified file can have a diff of millions of lines,
// the pane needs only the top of it and the rest would just eat memory.
const MAX_LINES: usize = 20_000;

// Longest line that is highlighted, in bytes. A generated table can have lines of many kilobytes
// with a token for every few bytes, and every token costs memory and time at each redraw.
const MAX_HIGHLIGHT_LINE_LEN: usize = 2000;

const TAB_WIDTH: usize = 4;

// Background of the text that matches the search.
const MATCH_BG: Color = Color::DarkYellow;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum DiffKind {
    Added,
    Removed,
    Context,
    // the line that starts a hunk, "@@ -1,5 +1,6 @@ function name": the text of the row is the
    // function name (what git tells of the place) without the numbers, which are in the gutter
    Hunk,
    // anything else: "\ No newline at end of file", "Binary files differ", ...
    Note,
    // a line across the pane, put in front of each hunk but the first to set it apart
    Rule,
}
impl DiffKind {
    pub fn color(&self) -> Color {
        match self {
            Self::Added | Self::Removed | Self::Context | Self::Hunk => Color::White,
            Self::Note => Color::DarkGray,
            Self::Rule => Color::Rule,
        }
    }

    /// Background of the whole row: green for what was added, red for what was removed, so the
    /// text itself keeps one color that is easy to read.
    pub fn row_bg(&self) -> Option<Color> {
        match self {
            Self::Added => Some(Color::DeepGreen),
            Self::Removed => Some(Color::DeepRed),
            Self::Hunk => Some(Color::Band),
            _ => None,
        }
    }

    /// Background of the words that were edited in a line that was added or removed.
    pub fn emphasis_bg(&self) -> Option<Color> {
        match self {
            Self::Added => Some(Color::StrongGreen),
            Self::Removed => Some(Color::StrongRed),
            _ => None,
        }
    }
}

/// What is known of a piece of code that changes how it is drawn.
#[derive(Clone, Debug, Default)]
pub struct Decor {
    // the parts (byte ranges of the text) that were edited, for a line that has a partner
    pub marks: Vec<Range<usize>>,
    // the parts that are a comment, a string, a keyword and so on
    pub tokens: Vec<Token>,
}
impl Decor {
    // The same for the text without its first `dropped` bytes, with `pad` bytes put in front.
    fn shifted(&self, dropped: usize, pad: usize) -> Self {
        let shift = |range: &Range<usize>| (range.start.max(dropped) - dropped + pad)..(range.end - dropped + pad);
        Self {
            marks: self.marks.iter().filter(|mark| mark.end > dropped).map(shift).collect(),
            tokens: self
                .tokens
                .iter()
                .filter(|(range, _)| range.end > dropped)
                .map(|(range, class)| (shift(range), *class))
                .collect(),
        }
    }
}

/// One row of the diff of a file. `text` is ready to draw: tabs are expanded, no line end, and
/// the +/- or space in front of added, removed and context rows is left out, `kind` says it.
#[derive(Clone, Debug)]
pub struct DiffLine {
    pub kind: DiffKind,
    pub text: String,
    pub decor: Decor,
    // for a removed line: the row of the diff that has the added line this one is an edit of, a
    // line that is alike with some words changed
    pub partner: Option<usize>,
    // line numbers in the old and in the new file, 0 where the line is not in that file
    pub old_no: u32,
    pub new_no: u32,
}
impl DiffLine {
    fn new(kind: DiffKind, text: String) -> Self {
        Self { kind, text, decor: Decor::default(), partner: None, old_no: 0, new_no: 0 }
    }
}

/// A row of the side by side view. The numbers are rows of `Patch::unified`, which has the text.
#[derive(Clone, Copy, Debug)]
pub enum SplitRow {
    // a row over the full width: hunk header, line or note
    Full(usize),
    // old side and new side, None where the other side has a line the first one has not; a line
    // that did not change is on both sides
    Pair(Option<usize>, Option<usize>),
}

/// The diff of one file, in the two shapes the pane can show.
#[derive(Clone, Debug, Default)]
pub struct Patch {
    pub unified: Vec<DiffLine>,
    // made when the side by side view is first asked for: most of the time only the unified one
    // is looked at
    split: OnceLock<Vec<SplitRow>>,
    // cells of the longest line of code, to know how far the view can be scrolled to the right
    max_code_width: usize,
    // same for the longest hunk header ("@@ -1,2 +1,3 @@ function name"), which scrolls too
    max_hunk_width: usize,
    // digits of the biggest line number
    number_width: usize,
}
impl Patch {
    fn new(unified: Vec<DiffLine>) -> Self {
        let max_code_width = unified
            .iter()
            .filter(|line| matches!(line.kind, DiffKind::Added | DiffKind::Removed | DiffKind::Context))
            .map(|line| text_width(&line.text))
            .max()
            .unwrap_or(0);
        let max_hunk_width =
            unified.iter().filter(|line| line.kind == DiffKind::Hunk).map(|line| text_width(&line.text)).max().unwrap_or(0);
        let max_no = unified.iter().map(|line| line.old_no.max(line.new_no)).max().unwrap_or(0);
        Self { unified, split: OnceLock::new(), max_code_width, max_hunk_width, number_width: max_no.to_string().len() }
    }

    /// Mark the pieces of code of the file `path` that are comments, strings, keywords and so on,
    /// when its language is known. The old file and the new file are read each as one piece of
    /// code: a context line is part of both, a removed line only of the old one, an added line
    /// only of the new one. Each hunk starts afresh, as what comes before it is not known.
    pub fn highlight(&mut self, path: &str) {
        if !syntax::is_highlighted(path) {
            return;
        }

        // the lines that are too long have no tokens, and leave the state of the reading as it is
        let tokens = |reader: &mut Highlighter, text: &str| {
            if text.len() > MAX_HIGHLIGHT_LINE_LEN {
                Vec::new()
            } else {
                reader.line(text)
            }
        };

        let (mut old, mut new) = (Highlighter::default(), Highlighter::default());
        let mut at_hunk_start = true;
        for line in self.unified.iter_mut() {
            match line.kind {
                DiffKind::Hunk => {
                    at_hunk_start = true;
                    // what git tells of the place is code, a function name or the like
                    line.decor.tokens = tokens(&mut Highlighter::default(), &line.text);
                }
                DiffKind::Note | DiffKind::Rule => (),
                kind => {
                    if at_hunk_start {
                        at_hunk_start = false;
                        old = Highlighter::for_first_line(&line.text);
                        new = old.clone();
                    }
                    match kind {
                        DiffKind::Removed => line.decor.tokens = tokens(&mut old, &line.text),
                        DiffKind::Added => line.decor.tokens = tokens(&mut new, &line.text),
                        // both files have it. When they read alike up to here the line is read
                        // once; else the old reading goes on apart, and only the new one is kept
                        _ => {
                            let alike = old == new;
                            line.decor.tokens = tokens(&mut new, &line.text);
                            if alike {
                                old = new.clone();
                            } else {
                                tokens(&mut old, &line.text);
                            }
                        }
                    }
                }
            }
        }
    }

    /// The rows of the side by side view, made on the first call.
    pub fn split_view(&self) -> &[SplitRow] {
        self.split.get_or_init(|| build_split(&self.unified))
    }

    /// How many cells the code can be scrolled to the right in a pane `width` cells wide: up to
    /// the point where the longest line ends at the right edge.
    pub fn max_hscroll(&self, split: bool, width: usize) -> usize {
        let visible = if split {
            side_widths(width).0.saturating_sub(self.number_width + 1)
        } else {
            width.saturating_sub(self.numbers_width())
        };
        let code = self.max_code_width.saturating_sub(visible);
        // a hunk header takes the whole width, but for its line numbers
        let hunk = self.max_hunk_width.saturating_sub(width.saturating_sub(self.numbers_width()));
        code.max(hunk)
    }

    // Cells of the line numbers in front of a row of the unified view, and of a hunk header in
    // both views: the number in the old file, a space, the number in the new file, a space.
    fn numbers_width(&self) -> usize {
        2 * self.number_width + 2
    }

    /// Number of rows of the unified or of the side by side view.
    pub fn row_count(&self, split: bool) -> usize {
        if split {
            self.split_view().len()
        } else {
            self.unified.len()
        }
    }

    // The row of `unified` that is a row that goes across the pane, in the unified view and in the
    // side by side view alike: the numbers (none in a header), the code, the color of the row. A
    // line across the pane has no text.
    fn full_row(&self, line: &DiffLine, width: usize, hscroll: usize, query: &[char]) -> Line {
        if line.kind == DiffKind::Rule {
            return Line::rule(Color::Rule, width);
        }

        // a note stays where it is when the code is scrolled, and has no line number, it starts
        // at the left edge
        let note = line.kind == DiffKind::Note;
        let (text, decor) = scrolled(&line.text, &line.decor, if note { 0 } else { hscroll });
        let mut spans = Vec::new();
        if !note {
            spans.push(Span::new(Color::DarkGray, numbers_text(line.old_no, line.new_no, self.number_width)));
        }
        spans.extend(code_spans(&text, line.kind.color(), None, line.kind.emphasis_bg(), &decor, query));
        Line::new(line.kind.row_bg().unwrap_or(Color::Black), spans)
    }

    /// Rows of the unified view. The code is shifted `hscroll` cells to the left. The color of the
    /// row says if it was added or removed. The text that matches `query` stands out.
    pub fn unified_lines(&self, scroll: usize, height: usize, width: usize, hscroll: usize, query: &str) -> Vec<Line> {
        let query = lowered(query);
        self.unified.iter().skip(scroll).take(height).map(|line| self.full_row(line, width, hscroll, &query)).collect()
    }

    /// Rows of the side by side view for a pane `width` cells wide: old file on the left, new file
    /// on the right, a line number in front of each side. The code of both sides is shifted
    /// `hscroll` cells to the left. The text that matches `query` stands out.
    pub fn split_lines(&self, scroll: usize, height: usize, width: usize, hscroll: usize, query: &str) -> Vec<Line> {
        let (left_w, right_w) = side_widths(width);
        let query = lowered(query);

        let mut lines = Vec::new();
        for row in self.split_view().iter().skip(scroll).take(height) {
            lines.push(match *row {
                SplitRow::Full(at) => self.full_row(&self.unified[at], width, hscroll, &query),
                SplitRow::Pair(old, new) => {
                    let mut spans = self.side_spans(old.map(|at| &self.unified[at]), false, left_w, hscroll, &query);
                    spans.push(Span::new(Color::DarkGray, "\u{2502}"));
                    spans.extend(self.side_spans(new.map(|at| &self.unified[at]), true, right_w, hscroll, &query));
                    Line::new(Color::Black, spans)
                }
            });
        }
        lines
    }

    // Number and code of one side of a row of the side by side view, together exactly `width`
    // cells. A line that was added or removed has its color on the whole side, the number too.
    fn side_spans(&self, line: Option<&DiffLine>, new_side: bool, width: usize, hscroll: usize, query: &[char]) -> Vec<Span> {
        let line = match line {
            Some(line) => line,
            None => return vec![Span::new(Color::White, fit("", width))],
        };

        // the number and the space after it
        let gutter = self.number_width + 1;
        let bg = line.kind.row_bg();
        let no = if new_side { line.new_no } else { line.old_no };
        let number = fit(&format!("{} ", number_text(no, self.number_width)), width.min(gutter));
        let (code, decor) = scrolled(&line.text, &line.decor, hscroll);
        let code = fit(&code, width.saturating_sub(gutter));
        let mut spans = vec![Span::with_bg(Color::DarkGray, bg, number)];
        spans.extend(code_spans(&code, line.kind.color(), bg, line.kind.emphasis_bg(), &decor, query));
        spans
    }

    /// The row of the view that has `query` in its code (case ignored), the first one from row
    /// `start` on (it included) going down, or up when `forward` is false. The search goes round
    /// the end of the diff. A `start` past the end is the last row going up, the first one going
    /// down.
    pub fn find_row(&self, split: bool, query: &str, start: usize, forward: bool) -> Option<usize> {
        let query = lowered(query);
        let count = self.row_count(split);
        if query.is_empty() || count == 0 {
            return None;
        }

        let start = if forward && start >= count { 0 } else { start.min(count - 1) };
        (0..count).map(|step| if forward { (start + step) % count } else { (start + count - step) % count }).find(|&row| {
            let (first, second) = self.unified_rows(split, row);
            first.into_iter().chain(second).any(|at| has(&self.unified[at].text, &query))
        })
    }

    /// The first row of a hunk header from row `start` on (it included) going down, or up when
    /// `forward` is false. None when there is no such row: the search does not go round.
    pub fn find_hunk(&self, split: bool, start: usize, forward: bool) -> Option<usize> {
        let count = self.row_count(split);
        let is_hunk = |&row: &usize| {
            let first = self.unified_rows(split, row).0;
            first.map_or(false, |at| self.unified[at].kind == DiffKind::Hunk)
        };
        if forward {
            (start..count).find(is_hunk)
        } else if count > 0 {
            (0..=start.min(count - 1)).rev().find(is_hunk)
        } else {
            None
        }
    }

    /// The line of the new file that a row of the view stands for, to open the file there. A row
    /// without a line in the new file (a removed line, a header) stands for the next line that
    /// has one, or for the last one when the diff ends with removed lines.
    pub fn new_line_at(&self, split: bool, row: usize) -> Option<u32> {
        if row >= self.row_count(split) {
            return None;
        }
        let (first, second) = self.unified_rows(split, row);
        // on a pair the new side is the second line
        let at = second.or(first)?;
        let line = &self.unified[at];
        if line.new_no > 0 {
            return Some(line.new_no);
        }
        let ahead = self.unified[at..].iter().find(|line| line.new_no > 0);
        let behind = self.unified[..at].iter().rev().find(|line| line.new_no > 0);
        ahead.or(behind).map(|line| line.new_no)
    }

    /// The first row of the view that stands for the line `line` of the new file, or for a later
    /// one when that line is not in the diff.
    pub fn row_of_new_line(&self, split: bool, line: u32) -> Option<usize> {
        (0..self.row_count(split)).find(|&row| {
            let (first, second) = self.unified_rows(split, row);
            second.or(first).map_or(false, |at| self.unified[at].new_no >= line.max(1))
        })
    }

    // The rows of `unified` that a row of the view shows: the row itself in the unified view, a
    // full row or the line of one side of a pair in the side by side view.
    fn unified_rows(&self, split: bool, row: usize) -> (Option<usize>, Option<usize>) {
        if !split {
            return (Some(row), None);
        }
        match self.split_view()[row] {
            SplitRow::Full(at) => (Some(at), None),
            SplitRow::Pair(old, new) => (old, new),
        }
    }
}

// The chars of a text in lower case, to compare ignoring the case.
fn lowered(text: &str) -> Vec<char> {
    text.chars().map(|c| c.to_lowercase().next().unwrap_or(c)).collect()
}

// Where the lowercased `query` (not empty) starts in the lowercased chars, the matches that do
// not overlap.
fn match_starts(lower: &[char], query: &[char]) -> Vec<usize> {
    let mut starts = Vec::new();
    let mut at = 0;
    while at + query.len() <= lower.len() {
        if lower[at..at + query.len()] == *query {
            starts.push(at);
            at += query.len();
        } else {
            at += 1;
        }
    }
    starts
}

// True when `text` has the lowercased `query` (not empty) in it. This is asked for every row of
// a big diff at each typed letter, so the usual query, plain ASCII, is compared on the bytes
// without making a copy of the text.
fn has(text: &str, query: &[char]) -> bool {
    if query.iter().all(char::is_ascii) {
        // the bytes of a char that is not ASCII are never ASCII, they cannot match
        let same = |window: &[u8]| window.iter().zip(query).all(|(byte, q)| byte.to_ascii_lowercase() as char == *q);
        return text.as_bytes().windows(query.len()).any(same);
    }
    !match_starts(&lowered(text), query).is_empty()
}

// The number of a line in front of its code, `width` digits wide, blank when it is 0.
fn number_text(no: u32, width: usize) -> String {
    if no == 0 {
        " ".repeat(width)
    } else {
        format!("{:>w$}", no, w = width)
    }
}

// The line numbers in front of a row: the old one, a space, the new one, a space.
fn numbers_text(old_no: u32, new_no: u32, width: usize) -> String {
    format!("{} {} ", number_text(old_no, width), number_text(new_no, width))
}

// The text of a row after the code was scrolled `hscroll` cells to the left, with its decor moved
// along. Nothing is copied when the code is not scrolled, the usual case.
fn scrolled<'a>(text: &'a str, decor: &'a Decor, hscroll: usize) -> (Cow<'a, str>, Cow<'a, Decor>) {
    if hscroll == 0 {
        (Cow::Borrowed(text), Cow::Borrowed(decor))
    } else {
        let (text, decor) = skip_cells_decor(text, hscroll, decor);
        (Cow::Owned(text), Cow::Owned(decor))
    }
}

// `text` as spans of color `fg` on `bg`. The edited parts (the marks of `decor`) are on the
// `emphasis` color, when there is one. The tokens of `decor` have the color of their class. The
// parts that match the lowercased `query` have the color of the search, which wins over the other.
// Nothing to show makes one span.
fn code_spans(text: &str, fg: Color, bg: Option<Color>, emphasis: Option<Color>, decor: &Decor, query: &[char]) -> Vec<Span> {
    let marks = if emphasis.is_some() { decor.marks.as_slice() } else { &[] };
    // no edit, no token and no search is the usual case for a plain file, and it needs no look at the chars
    if marks.is_empty() && decor.tokens.is_empty() && query.is_empty() {
        return vec![Span::with_bg(fg, bg, text)];
    }

    // the chars that the search found, by their place in the text
    let mut found = vec![false; if query.is_empty() { 0 } else { text.chars().count() }];
    if !query.is_empty() {
        for start in match_starts(&lowered(text), query) {
            found[start..start + query.len()].fill(true);
        }
    }

    // The marks and the tokens are in order and do not overlap, so a cursor on each goes along
    // with the chars. A run of chars that are shown the same way is one span.
    let (mut mark, mut token) = (0, 0);
    let mut spans = Vec::new();
    let mut run: Option<(usize, (Color, Option<Color>))> = None;
    let mut end_run = |run: &mut Option<(usize, (Color, Option<Color>))>, to: usize| {
        if let Some((from, (run_fg, run_bg))) = run.take() {
            spans.push(Span::with_bg(run_fg, run_bg, &text[from..to]));
        }
    };
    for (k, (byte, _)) in text.char_indices().enumerate() {
        while mark < marks.len() && marks[mark].end <= byte {
            mark += 1;
        }
        while token < decor.tokens.len() && decor.tokens[token].0.end <= byte {
            token += 1;
        }

        let style = if found.get(k) == Some(&true) {
            (Color::Black, Some(MATCH_BG))
        } else {
            let token_fg = decor.tokens.get(token).filter(|t| t.0.start <= byte).map_or(fg, |t| t.1.color());
            let edited = marks.get(mark).map_or(false, |range| range.start <= byte);
            (token_fg, if edited { emphasis } else { bg })
        };
        if run.map_or(true, |(_, current)| current != style) {
            end_run(&mut run, byte);
            run = Some((byte, style));
        }
    }
    end_run(&mut run, text.len());
    if spans.is_empty() {
        spans.push(Span::with_bg(fg, bg, ""));
    }
    spans
}

// Widths of the old and the new side of the split view in a pane `width` cells wide. One cell
// goes to the separator, the right side gets the odd one.
fn side_widths(width: usize) -> (usize, usize) {
    let left = width.saturating_sub(1) / 2;
    (left, width.saturating_sub(1) - left)
}

// `text` without its first `cells` cells, with its `decor` moved along. A wide char cut in the
// middle is replaced by a space, so the rest keeps its place.
fn skip_cells_decor(text: &str, cells: usize, decor: &Decor) -> (String, Decor) {
    let mut skipped = 0;
    let mut chars = text.chars();
    while skipped < cells {
        match chars.next() {
            Some(c) => skipped += shown_char(c).1,
            None => break,
        }
    }
    let pad = skipped.saturating_sub(cells);
    let dropped = text.len() - chars.as_str().len();

    let mut out = " ".repeat(pad);
    out.push_str(chars.as_str());
    (out, decor.shifted(dropped, pad))
}

// Clip `text` to `width` cells, or pad it with spaces up to that. A control char counts as one
// cell, as the drawer shows it as a space.
fn fit(text: &str, width: usize) -> String {
    let mut out = String::new();
    let mut used = 0;
    for c in text.chars() {
        let (c, w) = shown_char(c);
        if used + w > width {
            break;
        }
        out.push(c);
        used += w;
    }
    out.extend(std::iter::repeat(' ').take(width - used));
    out
}

// Set the removed and the added lines of the unified rows against each other. The lines that are
// an edit of one another (see `mark_edits`) share a row; between two such pairs the lines that
// have no partner are set against each other in order.
fn build_split(lines: &[DiffLine]) -> Vec<SplitRow> {
    // `removed` and `added` are the rows of `lines` of a change
    fn flush(rows: &mut Vec<SplitRow>, lines: &[DiffLine], removed: &mut Vec<usize>, added: &mut Vec<usize>) {
        let mut added = added.drain(..).peekable();
        let (mut loose_removed, mut loose_added) = (Vec::new(), Vec::new());
        for old in removed.drain(..) {
            match lines[old].partner {
                Some(partner) => {
                    // the added lines before the partner have none themselves
                    while let Some(new) = added.next_if(|&new| new < partner) {
                        loose_added.push(new);
                    }
                    set_against(rows, &mut loose_removed, &mut loose_added);
                    if let Some(new) = added.next() {
                        rows.push(SplitRow::Pair(Some(old), Some(new)));
                    }
                }
                None => loose_removed.push(old),
            }
        }
        loose_added.extend(added);
        set_against(rows, &mut loose_removed, &mut loose_added);
    }

    // the first removed line sits against the first added one, and so on
    fn set_against(rows: &mut Vec<SplitRow>, removed: &mut Vec<usize>, added: &mut Vec<usize>) {
        let mut removed = removed.drain(..);
        let mut added = added.drain(..);
        loop {
            match (removed.next(), added.next()) {
                (None, None) => break,
                (old, new) => rows.push(SplitRow::Pair(old, new)),
            }
        }
    }

    let mut rows = Vec::new();
    let (mut removed, mut added) = (Vec::new(), Vec::new());
    for (at, line) in lines.iter().enumerate() {
        match line.kind {
            DiffKind::Removed => removed.push(at),
            DiffKind::Added => added.push(at),
            kind => {
                flush(&mut rows, lines, &mut removed, &mut added);
                rows.push(if kind == DiffKind::Context { SplitRow::Pair(Some(at), Some(at)) } else { SplitRow::Full(at) });
            }
        }
    }
    flush(&mut rows, lines, &mut removed, &mut added);
    rows
}

// Find the lines of the diff that are an edit of one another, to show the words that were
// changed. A run of removed lines followed by a run of added lines is a change: the lines of it
// that are alike get the changed parts as marks, and the removed one the added one as partner.
fn mark_edits(lines: &mut [DiffLine]) {
    let mut at = 0;
    while at < lines.len() {
        let removed_end = at + lines[at..].iter().take_while(|line| line.kind == DiffKind::Removed).count();
        let added_end = removed_end + lines[removed_end..].iter().take_while(|line| line.kind == DiffKind::Added).count();

        if removed_end > at && added_end > removed_end {
            let pairs = {
                let minus: Vec<&str> = lines[at..removed_end].iter().map(|line| line.text.as_str()).collect();
                let plus: Vec<&str> = lines[removed_end..added_end].iter().map(|line| line.text.as_str()).collect();
                pair_lines(&minus, &plus)
            };
            for pair in pairs {
                lines[at + pair.minus].partner = Some(removed_end + pair.plus);
                lines[at + pair.minus].decor.marks = pair.minus_marks;
                lines[removed_end + pair.plus].decor.marks = pair.plus_marks;
            }
        }
        at = added_end.max(at + 1);
    }
}

// What a hunk header "@@ -12,5 +14,6 @@ int main(void)" tells: the first line numbers (old, new) and
// the function name git found for the place, which is empty when it found none.
fn hunk_header(header: &str) -> ((u32, u32), &str) {
    let rest = header.get(2..).unwrap_or("");
    let (numbers, name) = match rest.find("@@") {
        Some(end) => (&rest[..end], rest[end + 2..].trim()),
        None => (rest, ""),
    };

    let mut fields = numbers.split_whitespace();
    let mut number = || {
        let field = fields.next().unwrap_or("");
        field.trim_start_matches(|c| c == '-' || c == '+').split(',').next().and_then(|n| n.parse().ok()).unwrap_or(1)
    };
    let old = number();
    let new = number();
    ((old, new), name)
}

/// Turn the output of "git show -- <file>" into rows. The file header (diff --git, index, ---, +++)
/// is dropped: the pane title names the file.
pub fn parse_diff(text: &str) -> Patch {
    // Without a hunk there is no code to show (binary file, mode change only). The whole text is
    // kept then, as it says what happened.
    let has_hunk = text.lines().any(|line| line.starts_with("@@"));

    let mut in_header = has_hunk;
    let mut lines = Vec::new();
    let (mut old_no, mut new_no) = (1, 1);
    for line in text.lines() {
        if in_header {
            in_header = !line.starts_with("@@");
        }
        if in_header {
            continue;
        }

        let kind = match line.chars().next() {
            _ if !has_hunk => DiffKind::Note,
            Some('+') => DiffKind::Added,
            Some('-') => DiffKind::Removed,
            Some(' ') | None => DiffKind::Context,
            Some('@') => DiffKind::Hunk,
            Some(_) => DiffKind::Note,
        };
        let row = match kind {
            // the header has no numbers of its own: they are those of the row below it
            DiffKind::Hunk => {
                let (start, name) = hunk_header(line);
                (old_no, new_no) = start;
                DiffLine::new(kind, name.to_owned())
            }
            DiffKind::Added | DiffKind::Removed | DiffKind::Context => {
                // the first char is the +, - or space, it is not code
                let mut row = DiffLine::new(kind, expand_tabs(line.get(1..).unwrap_or("")));
                if kind != DiffKind::Added {
                    row.old_no = old_no;
                    old_no += 1;
                }
                if kind != DiffKind::Removed {
                    row.new_no = new_no;
                    new_no += 1;
                }
                row
            }
            _ => DiffLine::new(kind, line.to_owned()),
        };
        // the hunks are set apart by a line in front of each, but the first
        if kind == DiffKind::Hunk && !lines.is_empty() {
            lines.push(DiffLine::new(DiffKind::Rule, String::new()));
        }
        lines.push(row);

        if lines.len() >= MAX_LINES {
            lines.push(DiffLine::new(DiffKind::Note, "... diff too long, the rest is not shown".to_owned()));
            break;
        }
    }
    mark_edits(&mut lines);
    Patch::new(lines)
}

// Replace the tabs of the code of a diff row by spaces up to the next tab stop.
fn expand_tabs(code: &str) -> String {
    let mut out = String::with_capacity(code.len());

    let mut column = 0;
    for c in code.chars() {
        if c == '\t' {
            let spaces = TAB_WIDTH - column % TAB_WIDTH;
            out.extend(std::iter::repeat(' ').take(spaces));
            column += spaces;
        } else {
            out.push(c);
            column += char_width(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_is_dropped_and_lines_are_classified() {
        let text = "diff --git a/f b/f\nindex 1..2 100644\n--- a/f\n+++ b/f\n@@ -1,2 +1,2 @@ fn x()\n ctx\n-old\n+new\n\\ No newline at end of file\n";
        let lines = parse_diff(text).unified;
        let kinds: Vec<_> = lines.iter().map(|l| l.kind).collect();
        assert_eq!(kinds, [DiffKind::Hunk, DiffKind::Context, DiffKind::Removed, DiffKind::Added, DiffKind::Note]);
        assert_eq!(lines[3].text, "new");
    }

    #[test]
    fn no_hunk_keeps_the_text() {
        let lines = parse_diff("diff --git a/f b/f\nBinary files a/f and b/f differ\n").unified;
        assert_eq!(lines.len(), 2);
        assert!(lines.iter().all(|l| l.kind == DiffKind::Note));
    }

    #[test]
    fn tabs_go_to_the_stops_of_the_code() {
        assert_eq!(expand_tabs("\tx"), "    x");
        assert_eq!(expand_tabs("ab\tx"), "ab  x");
        assert_eq!(expand_tabs("\t\ty"), format!("{}y", " ".repeat(8)));
    }

    #[test]
    fn changes_are_paired_and_numbered() {
        let text = "@@ -5,4 +5,4 @@\n a\n-b\n-c\n+B\n d\n";
        let patch = parse_diff(text);
        let pair = |i: usize| match patch.split_view()[i] {
            SplitRow::Pair(old, new) => (
                old.map(|at| (patch.unified[at].old_no, patch.unified[at].text.clone())),
                new.map(|at| (patch.unified[at].new_no, patch.unified[at].text.clone())),
            ),
            SplitRow::Full(..) => panic!("full row"),
        };
        assert_eq!(patch.split_view().len(), 5);
        assert_eq!(pair(2), (Some((6, "b".to_owned())), Some((6, "B".to_owned()))));
        // "c" has nothing against it
        assert_eq!(pair(3), (Some((7, "c".to_owned())), None));
        assert_eq!(pair(4), (Some((8, "d".to_owned())), Some((7, "d".to_owned()))));
    }

    #[test]
    fn split_rows_have_the_width_of_the_pane() {
        let patch = parse_diff("@@ -1 +1 @@\n-old \u{4e2d}\n+new\n");
        for width in [21, 40, 41] {
            let lines = patch.split_lines(0, 10, width, 0, "");
            let pair = &lines[1];
            let cells: usize = pair.spans.iter().map(|s| s.text.chars().map(char_width).sum::<usize>()).sum();
            assert_eq!(cells, width);
        }
    }

    #[test]
    fn code_scrolls_to_the_left() {
        assert_eq!(skip_cells_decor("abcdef", 2, &Decor::default()).0, "cdef");
        assert_eq!(skip_cells_decor("ab", 5, &Decor::default()).0, "");
        // the wide char is cut in half: its second cell becomes a space
        assert_eq!(skip_cells_decor("\u{4e2d}x", 1, &Decor::default()).0, " x");

        let patch = parse_diff("@@ -1 +1 @@ fn name_of_a_function()\n+abcdef\n");
        let row = |line: &Line| line.spans.iter().map(|s| s.text.as_str()).collect::<String>();
        // the numbers (none in the old file, 1 in the new one) stay where they are
        assert_eq!(row(&patch.unified_lines(0, 5, 80, 2, "")[1]), "  1 cdef");
        // the name of the function in the header moves with the code
        assert_eq!(row(&patch.unified_lines(0, 5, 30, 2, "")[0]), "     name_of_a_function()");
        let split = patch.split_lines(0, 5, 21, 2, "");
        assert!(split[1].spans.iter().any(|s| s.text.starts_with("cdef")));
        // the longest code is 6 cells, and the 4 cells of the numbers are no room for it; the
        // name of the function in the header is 23 cells and takes the whole width but the numbers
        assert_eq!(patch.max_hscroll(false, 4), 23);
        assert_eq!(patch.max_hscroll(false, 8), 19);
        // 20 wide split leaves 10-2=8 for the code of a side, enough for the code but not the name
        assert_eq!(patch.max_hscroll(true, 21), 6);
    }

    #[test]
    fn added_and_removed_rows_have_a_background() {
        let patch = parse_diff("@@ -1,2 +1,2 @@\n ctx\n-old\n+new\n");
        let unified = patch.unified_lines(0, 10, 80, 0, "");
        let bgs: Vec<_> = unified.iter().map(|line| line.bg).collect();
        // the header is a band, the lines that did not change have no color
        assert_eq!(bgs, [Color::Band, Color::Black, Color::DeepRed, Color::DeepGreen]);

        // the old side of the pair is red, the new one green, the gutter included
        let split = patch.split_lines(0, 10, 41, 0, "");
        let pair = &split[2];
        assert!(pair.spans.iter().take(2).all(|s| matches!(s.bg, Some(Color::DeepRed))));
        assert!(pair.spans.iter().rev().take(2).all(|s| matches!(s.bg, Some(Color::DeepGreen))));
    }

    #[test]
    fn rows_are_found_ignoring_case_and_wrap_round() {
        let patch = parse_diff("@@ -1,4 +1,4 @@\n a Foo\n-bar\n+FOO bar\n z\n");
        // the +/- in front is no code
        assert_eq!(patch.find_row(false, "-bar", 0, true), None);
        assert_eq!(patch.find_row(false, "foo", 0, true), Some(1));
        assert_eq!(patch.find_row(false, "foo", 2, true), Some(3));
        // after the last one it goes round
        assert_eq!(patch.find_row(false, "foo", 4, true), Some(1));
        assert_eq!(patch.find_row(false, "foo", 2, false), Some(1));
        assert_eq!(patch.find_row(false, "foo", 0, false), Some(3));
        assert_eq!(patch.find_row(false, "foo", usize::MAX, false), Some(3));
        // the split view has the pair of -bar and +FOO bar on one row
        assert_eq!(patch.find_row(true, "bar", 0, true), Some(2));
        assert_eq!(patch.find_row(true, "nothing", 0, true), None);
        assert_eq!(patch.find_row(false, "", 0, true), None);
    }

    #[test]
    fn matches_stand_out_in_the_code_only() {
        let patch = parse_diff("@@ -1 +1 @@\n+a Foo b foo\n");
        let line = &patch.unified_lines(0, 5, 80, 0, "FOO")[1];
        let marked: Vec<&str> = line.spans.iter().filter(|s| s.bg.is_some()).map(|s| s.text.as_str()).collect();
        assert_eq!(marked, ["Foo", "foo"]);
        let text: String = line.spans.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(text, "  1 a Foo b foo");
    }

    #[test]
    fn edited_words_are_on_a_stronger_background() {
        let patch = parse_diff("@@ -1 +1 @@\n-int a = get_total(x);\n+int a = get_sum(x);\n");
        let unified = patch.unified_lines(0, 10, 80, 0, "");
        let strong = |line: &Line, color: Color| -> Vec<String> {
            line.spans.iter().filter(|s| s.bg == Some(color)).map(|s| s.text.clone()).collect()
        };
        assert_eq!(strong(&unified[1], Color::StrongRed), ["get_total"]);
        assert_eq!(strong(&unified[2], Color::StrongGreen), ["get_sum"]);

        // moved along with the code when it is scrolled sideways
        let unified = patch.unified_lines(0, 10, 80, 4, "");
        assert_eq!(strong(&unified[1], Color::StrongRed), ["get_total"]);
        let unified = patch.unified_lines(0, 10, 80, 12, "");
        assert_eq!(strong(&unified[1], Color::StrongRed), ["total"]);
    }

    #[test]
    fn lines_that_are_an_edit_share_a_row() {
        let text = "@@ -1,2 +1,3 @@\n-first line here\n-second line here\n+first line there\n+a brand new unrelated statement\n+second line there\n";
        let patch = parse_diff(text);
        let rows = patch.split_view();
        let pair = |i: usize| match rows[i] {
            SplitRow::Pair(old, new) => {
                (old.map(|at| patch.unified[at].text.clone()), new.map(|at| patch.unified[at].text.clone()))
            }
            SplitRow::Full(..) => panic!("full row"),
        };
        assert_eq!(rows.len(), 4);
        assert_eq!(pair(1), (Some("first line here".to_owned()), Some("first line there".to_owned())));
        // the new line between the two pairs has nothing against it
        assert_eq!(pair(2), (None, Some("a brand new unrelated statement".to_owned())));
        assert_eq!(pair(3), (Some("second line here".to_owned()), Some("second line there".to_owned())));
    }

    #[test]
    fn hunks_are_found_in_both_views() {
        let patch = parse_diff("@@ -1 +1 @@\n a\n@@ -9 +9 @@\n b\n@@ -20 +20 @@\n c\n");
        // the rows: hunk, a, line, hunk, b, line, hunk, c
        for split in [false, true] {
            assert_eq!(patch.find_hunk(split, 1, true), Some(3));
            assert_eq!(patch.find_hunk(split, 4, true), Some(6));
            assert_eq!(patch.find_hunk(split, 7, true), None);
            assert_eq!(patch.find_hunk(split, 4, false), Some(3));
            assert_eq!(patch.find_hunk(split, 1, false), Some(0));
        }
    }

    #[test]
    fn unified_rows_have_the_line_numbers_of_both_files() {
        let patch = parse_diff("@@ -8,3 +10,3 @@\n a\n-b\n+c\n d\n");
        let row = |line: &Line| line.spans.iter().map(|s| s.text.as_str()).collect::<String>();
        let rows: Vec<String> = patch.unified_lines(0, 10, 80, 0, "").iter().map(row).collect();
        // the header has no numbers, they are those of the row below it
        assert_eq!(rows, ["      ", " 8 10 a", " 9    b", "   11 c", "10 12 d"]);
        // the split view has the same numbers, one on each side
        let SplitRow::Pair(Some(old), Some(new)) = patch.split_view()[3] else { panic!("not a pair") };
        assert_eq!((patch.unified[old].old_no, patch.unified[new].new_no), (10, 12));
    }

    #[test]
    fn a_row_stands_for_a_line_of_the_new_file() {
        // rows: header, a (10), b removed, c added (11), d (12)
        let patch = parse_diff("@@ -8,3 +10,3 @@\n a\n-b\n+c\n d\n");
        let lines: Vec<_> = (0..5).map(|row| patch.new_line_at(false, row)).collect();
        // the header and the removed line stand for the next line that is in the new file
        assert_eq!(lines, [Some(10), Some(10), Some(11), Some(11), Some(12)]);
        // the split view has a pair for b and c, which is the new line
        assert_eq!(patch.new_line_at(true, 2), Some(11));
        assert_eq!(patch.new_line_at(false, 9), None);

        // a diff that ends with removed lines stands for the last line of the new file
        let patch = parse_diff("@@ -1,2 +1,1 @@\n a\n-b\n");
        assert_eq!(patch.new_line_at(false, 2), Some(1));
    }

    #[test]
    fn a_line_of_the_new_file_is_found_in_the_rows() {
        let patch = parse_diff("@@ -8,3 +10,3 @@\n a\n-b\n+c\n d\n");
        // c is line 11, on the row of its pair in the split view
        assert_eq!(patch.row_of_new_line(false, 11), Some(3));
        assert_eq!(patch.row_of_new_line(true, 11), Some(2));
        // a line that is not in the diff stands for the next one that is
        assert_eq!(patch.row_of_new_line(false, 1), Some(1));
        assert_eq!(patch.row_of_new_line(false, 13), None);
    }

    #[test]
    fn code_has_the_colors_of_its_pieces() {
        let mut patch = parse_diff("@@ -1,2 +1,2 @@\n int x = \"s\";\n-  // old\n+  // new\n");
        patch.highlight("dir/file.c");
        let rows = patch.unified_lines(0, 10, 80, 0, "");
        let colored = |row: usize, color: Color| -> Vec<String> {
            rows[row].spans.iter().filter(|s| s.fg == color).map(|s| s.text.clone()).collect()
        };
        assert_eq!(colored(1, Color::SyntaxType), ["int"]);
        assert_eq!(colored(1, Color::SyntaxString), ["\"s\""]);
        // the edited word is a piece of its own, in the same color
        assert_eq!(colored(2, Color::SyntaxComment).concat(), "// old");
        assert_eq!(colored(3, Color::SyntaxComment).concat(), "// new");

        // moved along when the code is scrolled sideways
        let rows = patch.unified_lines(0, 10, 80, 4, "");
        assert_eq!(rows[1].spans.iter().filter(|s| s.fg == Color::SyntaxString).count(), 1);
        assert_eq!(rows[1].spans.iter().filter(|s| s.fg == Color::SyntaxType).count(), 0);

        // a file that is not code stays plain
        let mut plain = parse_diff("@@ -1 +1 @@\n int x;\n");
        plain.highlight("notes.txt");
        assert!(plain.unified[1].decor.tokens.is_empty());
    }

    #[test]
    fn a_hunk_can_start_in_a_comment_and_the_old_file_is_read_apart() {
        let mut patch = parse_diff("@@ -4,3 +4,3 @@\n */\n-int a; /* open\n+int b;\n still open\n");
        patch.highlight("x.h");
        let tokens = |row: usize| patch.unified[row].decor.tokens.clone();
        assert_eq!(tokens(1), [(0..2, syntax::Class::Comment)]);
        // the old file has an open comment after its removed line, the new file has not
        assert!(tokens(2).iter().any(|(_, class)| *class == syntax::Class::Type));
        assert!(tokens(3).iter().any(|(_, class)| *class == syntax::Class::Type));
        // the line both files have is plain for the new file, which closed nothing: it is code
        assert!(tokens(4).iter().all(|(_, class)| *class != syntax::Class::Comment));
    }

    #[test]
    fn hunk_row_is_the_name_of_the_function_in_a_band() {
        let mut patch = parse_diff("@@ -64,7 +69,7 @@ TEST_GROUP(a_group)\n x\n@@ -80 +85 @@\n y\n");
        patch.highlight("t.cpp");
        let texts: Vec<&str> = patch.unified.iter().filter(|l| l.kind == DiffKind::Hunk).map(|l| l.text.as_str()).collect();
        // what git tells after the numbers, as it is; nothing when it tells nothing
        assert_eq!(texts, ["TEST_GROUP(a_group)", ""]);
        assert_eq!(patch.unified[0].decor.tokens[0], (0..10, syntax::Class::Function));
        // the numbers are still used for the rows below it
        assert_eq!(patch.unified[1].old_no, 64);
        assert_eq!(patch.unified[1].new_no, 69);
        let rows = patch.unified_lines(0, 5, 80, 0, "");
        assert_eq!(rows[0].bg, Color::Band);
        // the place of the numbers is blank, the name starts where the code of the rows does
        assert_eq!(rows[0].spans[0].text, "      ");
        assert_eq!(rows[3].spans[0].text, "      ");
        let split = patch.split_lines(0, 5, 40, 0, "");
        assert_eq!(split[0].spans[0].text, "      ");
    }

    #[test]
    fn a_line_is_put_in_front_of_each_hunk_but_the_first() {
        let patch = parse_diff("@@ -1 +1 @@\n a\n@@ -9 +9 @@\n b\n");
        let kinds: Vec<_> = patch.unified.iter().map(|l| l.kind).collect();
        assert_eq!(kinds, [DiffKind::Hunk, DiffKind::Context, DiffKind::Rule, DiffKind::Hunk, DiffKind::Context]);

        // the line goes across the pane, in both views
        let line = "\u{2500}".repeat(30);
        for rows in [patch.unified_lines(0, 5, 30, 0, ""), patch.split_lines(0, 5, 30, 0, "")] {
            assert_eq!(rows[2].spans.len(), 1);
            assert_eq!(rows[2].spans[0].text, line);
            assert_eq!(rows[2].spans[0].fg, Color::Rule);
        }
        assert!(matches!(patch.split_view()[2], SplitRow::Full(at) if patch.unified[at].kind == DiffKind::Rule));
    }

    #[test]
    fn rows_that_are_not_scrolled_are_not_copied() {
        let decor = Decor::default();
        assert!(matches!(scrolled("abc", &decor, 0), (Cow::Borrowed(_), Cow::Borrowed(_))));
        assert!(matches!(scrolled("abc", &decor, 1), (Cow::Owned(_), Cow::Owned(_))));
    }

    #[test]
    fn long_lines_have_no_tokens() {
        let long = format!("int x = {};", "1 + ".repeat(MAX_HIGHLIGHT_LINE_LEN));
        let mut patch = parse_diff(&format!("@@ -1 +1 @@\n {}\n int y;\n", long));
        patch.highlight("a.c");
        assert!(patch.unified[1].decor.tokens.is_empty());
        assert!(!patch.unified[2].decor.tokens.is_empty());
    }

    #[test]
    fn crlf_is_removed() {
        let lines = parse_diff("@@ -1 +1 @@\r\n+a\r\n").unified;
        assert_eq!(lines[1].text, "a");
    }
}
