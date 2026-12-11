use std::sync::OnceLock;

use crate::ui::{char_width, shown_char, text_width, Color, Line, Span};

// Longest diff that is kept. A generated or minified file can have a diff of millions of lines,
// the pane needs only the top of it and the rest would just eat memory.
const MAX_LINES: usize = 20_000;

const TAB_WIDTH: usize = 4;

// Background of the text that matches the search.
const MATCH_BG: Color = Color::DarkYellow;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum DiffKind {
    Added,
    Removed,
    Context,
    // "@@ -1,5 +1,6 @@ ..." line that starts a hunk
    Hunk,
    // anything else: "\ No newline at end of file", "Binary files differ", ...
    Note,
}
impl DiffKind {
    pub fn color(&self) -> Color {
        match self {
            Self::Added | Self::Removed | Self::Context => Color::White,
            Self::Hunk => Color::DarkMagenta,
            Self::Note => Color::DarkGray,
        }
    }

    /// Background of the whole row: green for what was added, red for what was removed, so the
    /// text itself keeps one color that is easy to read.
    pub fn row_bg(&self) -> Option<Color> {
        match self {
            Self::Added => Some(Color::DeepGreen),
            Self::Removed => Some(Color::DeepRed),
            _ => None,
        }
    }
}

/// One row of the diff of a file. `text` is ready to draw: tabs are expanded, no line end.
#[derive(Clone, Debug)]
pub struct DiffLine {
    pub kind: DiffKind,
    pub text: String,
}

/// One side of a row of the side by side view.
#[derive(Clone, Debug)]
pub struct SplitCell {
    // line number in the old (left) or new (right) file
    pub no: u32,
    pub kind: DiffKind,
    // the code, without the +/- of the unified view
    pub text: String,
}

#[derive(Clone, Debug)]
pub enum SplitRow {
    // a row over the full width: hunk header or note
    Full(DiffKind, String),
    // old side and new side, None where the other side has a line the first one has not
    Pair(Option<SplitCell>, Option<SplitCell>),
}

/// The rows of the side by side view of a diff.
#[derive(Clone, Debug, Default)]
pub struct SplitView {
    pub rows: Vec<SplitRow>,
    // digits of the biggest line number
    number_width: usize,
}

/// The diff of one file, in the two shapes the pane can show.
#[derive(Clone, Debug, Default)]
pub struct Patch {
    pub unified: Vec<DiffLine>,
    // made when the side by side view is first asked for: most of the time only the unified one
    // is looked at, and a second copy of the text of a big diff is not free
    split: OnceLock<SplitView>,
    // cells of the longest line of code, to know how far the view can be scrolled to the right
    max_code_width: usize,
    // same for the longest hunk header ("@@ -1,2 +1,3 @@ function name"), which scrolls too
    max_hunk_width: usize,
}
impl Patch {
    fn new(unified: Vec<DiffLine>) -> Self {
        let max_code_width = unified
            .iter()
            .filter(|line| matches!(line.kind, DiffKind::Added | DiffKind::Removed | DiffKind::Context))
            .map(|line| text_width(line.text.get(1..).unwrap_or("")))
            .max()
            .unwrap_or(0);
        let max_hunk_width =
            unified.iter().filter(|line| line.kind == DiffKind::Hunk).map(|line| text_width(&line.text)).max().unwrap_or(0);
        Self { unified, split: OnceLock::new(), max_code_width, max_hunk_width }
    }

    /// The side by side view, made on the first call.
    pub fn split_view(&self) -> &SplitView {
        self.split.get_or_init(|| {
            let rows = build_split(&self.unified);
            let max_no = rows
                .iter()
                .filter_map(|row| match row {
                    SplitRow::Pair(old, new) => Some(old.iter().chain(new.iter()).map(|cell| cell.no).max()),
                    SplitRow::Full(..) => None,
                })
                .flatten()
                .max()
                .unwrap_or(0);
            SplitView { rows, number_width: max_no.to_string().len() }
        })
    }

    /// How many cells the code can be scrolled to the right in a pane `width` cells wide: up to
    /// the point where the longest line ends at the right edge.
    pub fn max_hscroll(&self, split: bool, width: usize) -> usize {
        let visible = if split {
            side_widths(width).0.saturating_sub(self.split_view().number_width + 1)
        } else {
            width.saturating_sub(1)
        };
        let code = self.max_code_width.saturating_sub(visible);
        // a hunk header takes the whole width
        let hunk = self.max_hunk_width.saturating_sub(width);
        code.max(hunk)
    }

    /// Rows of the unified view. The code is shifted `hscroll` cells to the left, the +/- in
    /// front of it stays. The text that matches `query` stands out.
    pub fn unified_lines(&self, scroll: usize, height: usize, hscroll: usize, query: &str) -> Vec<Line> {
        let query = lowered(query);
        let mut lines = Vec::new();
        for line in self.unified.iter().skip(scroll).take(height) {
            let (prefix, code) = match line.kind {
                DiffKind::Added | DiffKind::Removed | DiffKind::Context => {
                    line.text.split_at(line.text.chars().next().map_or(0, char::len_utf8))
                }
                // a header has no +/- in front, and a note stays where it is
                DiffKind::Hunk | DiffKind::Note => ("", line.text.as_str()),
            };
            let code = if line.kind == DiffKind::Note { code.to_owned() } else { skip_cells(code, hscroll) };

            let mut spans = Vec::new();
            if !prefix.is_empty() {
                spans.push(Span::new(line.kind.color(), prefix));
            }
            spans.extend(code_spans(&code, line.kind.color(), None, &query));
            lines.push(Line::new(line.kind.row_bg().unwrap_or(Color::Black), spans));
        }
        lines
    }

    /// Rows of the side by side view for a pane `width` cells wide: old file on the left, new file
    /// on the right, a line number in front of each side. The code of both sides is shifted
    /// `hscroll` cells to the left. The text that matches `query` stands out.
    pub fn split_lines(&self, scroll: usize, height: usize, width: usize, hscroll: usize, query: &str) -> Vec<Line> {
        let (left_w, right_w) = side_widths(width);
        let view = self.split_view();
        let query = lowered(query);

        let mut lines = Vec::new();
        for row in view.rows.iter().skip(scroll).take(height) {
            let line = match row {
                SplitRow::Full(DiffKind::Hunk, text) => {
                    Line::new(Color::Black, code_spans(&skip_cells(text, hscroll), DiffKind::Hunk.color(), None, &query))
                }
                SplitRow::Full(kind, text) => Line::new(Color::Black, code_spans(text, kind.color(), None, &query)),
                SplitRow::Pair(old, new) => {
                    let mut spans = view.cell_spans(old, left_w, hscroll, &query);
                    spans.push(Span::new(Color::DarkGray, "\u{2502}"));
                    spans.extend(view.cell_spans(new, right_w, hscroll, &query));
                    Line::new(Color::Black, spans)
                }
            };
            lines.push(line);
        }
        lines
    }

    /// The row of the view that has `query` in its code (case ignored), the first one from row
    /// `start` on (it included) going down, or up when `forward` is false. The search goes round
    /// the end of the diff. A `start` past the end is the last row going up, the first one going
    /// down.
    pub fn find_row(&self, split: bool, query: &str, start: usize, forward: bool) -> Option<usize> {
        let query = lowered(query);
        let count = if split { self.split_view().rows.len() } else { self.unified.len() };
        if query.is_empty() || count == 0 {
            return None;
        }

        let start = if forward {
            if start >= count {
                0
            } else {
                start
            }
        } else {
            start.min(count - 1)
        };
        (0..count)
            .map(|step| if forward { (start + step) % count } else { (start + count - step) % count })
            .find(|&row| self.row_has(split, row, &query))
    }

    // True when the code of the row has the lowercased `query`.
    fn row_has(&self, split: bool, row: usize, query: &[char]) -> bool {
        if split {
            match &self.split_view().rows[row] {
                SplitRow::Full(_, text) => has(text, query),
                SplitRow::Pair(old, new) => old.iter().chain(new.iter()).any(|cell| has(&cell.text, query)),
            }
        } else {
            let line = &self.unified[row];
            match line.kind {
                // the +/- in front is no code
                DiffKind::Added | DiffKind::Removed | DiffKind::Context => has(line.text.get(1..).unwrap_or(""), query),
                DiffKind::Hunk | DiffKind::Note => has(&line.text, query),
            }
        }
    }
}
impl SplitView {
    // Number and code of one side, together exactly `width` cells. A row that was added or removed
    // has its color on the whole side, the number too.
    fn cell_spans(&self, cell: &Option<SplitCell>, width: usize, hscroll: usize, query: &[char]) -> Vec<Span> {
        // the number and the space after it
        let gutter = self.number_width + 1;
        match cell {
            Some(cell) => {
                let bg = cell.kind.row_bg();
                let number = fit(&format!("{:>w$} ", cell.no, w = self.number_width), width.min(gutter));
                let code = fit(&skip_cells(&cell.text, hscroll), width.saturating_sub(gutter));
                let mut spans = vec![Span { fg: Color::DarkGray, bg, text: number }];
                spans.extend(code_spans(&code, cell.kind.color(), bg, query));
                spans
            }
            None => vec![Span::new(Color::White, fit("", width))],
        }
    }
}

// The chars of a text in lower case, to compare ignoring the case.
fn lowered(text: &str) -> Vec<char> {
    text.chars().map(|c| c.to_lowercase().next().unwrap_or(c)).collect()
}

// True when `text` has the lowercased `query` (not empty) in it.
fn has(text: &str, query: &[char]) -> bool {
    lowered(text).windows(query.len()).any(|window| window == query)
}

// `text` as spans of color `fg` on `bg`; the parts that match the lowercased `query` have the
// color of the search. No match, or no query, makes one span.
fn code_spans(text: &str, fg: Color, bg: Option<Color>, query: &[char]) -> Vec<Span> {
    let chars: Vec<char> = text.chars().collect();
    let lower = lowered(text);
    let piece = |from: usize, to: usize| chars[from..to].iter().collect::<String>();

    let mut spans = Vec::new();
    let (mut done, mut at) = (0, 0);
    while !query.is_empty() && at + query.len() <= lower.len() {
        if lower[at..at + query.len()] == *query {
            if done < at {
                spans.push(Span { fg, bg, text: piece(done, at) });
            }
            spans.push(Span { fg: Color::Black, bg: Some(MATCH_BG), text: piece(at, at + query.len()) });
            at += query.len();
            done = at;
        } else {
            at += 1;
        }
    }
    if done < chars.len() || spans.is_empty() {
        spans.push(Span { fg, bg, text: piece(done, chars.len()) });
    }
    spans
}

// Widths of the old and the new side of the split view in a pane `width` cells wide. One cell
// goes to the separator, the right side gets the odd one.
fn side_widths(width: usize) -> (usize, usize) {
    let left = width.saturating_sub(1) / 2;
    (left, width.saturating_sub(1) - left)
}

// `text` without its first `cells` cells. A wide char cut in the middle is replaced by a space,
// so the rest keeps its place.
fn skip_cells(text: &str, cells: usize) -> String {
    let mut skipped = 0;
    let mut chars = text.chars();
    while skipped < cells {
        match chars.next() {
            Some(c) => skipped += shown_char(c).1,
            None => break,
        }
    }
    let mut out = " ".repeat(skipped.saturating_sub(cells));
    out.push_str(chars.as_str());
    out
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

// Pair the removed and the added lines of the unified rows. A run of removed lines followed by a
// run of added ones is a change: the first of one sits against the first of the other.
fn build_split(lines: &[DiffLine]) -> Vec<SplitRow> {
    fn cell(no: u32, line: &DiffLine) -> SplitCell {
        // the first char is the +, - or space of the unified view
        SplitCell { no, kind: line.kind, text: line.text.get(1..).unwrap_or("").to_owned() }
    }

    fn flush(rows: &mut Vec<SplitRow>, removed: &mut Vec<SplitCell>, added: &mut Vec<SplitCell>) {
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
    let (mut old_no, mut new_no) = (1, 1);
    for line in lines {
        match line.kind {
            DiffKind::Removed => {
                removed.push(cell(old_no, line));
                old_no += 1;
            }
            DiffKind::Added => {
                added.push(cell(new_no, line));
                new_no += 1;
            }
            kind => {
                flush(&mut rows, &mut removed, &mut added);
                match kind {
                    DiffKind::Context => {
                        rows.push(SplitRow::Pair(Some(cell(old_no, line)), Some(cell(new_no, line))));
                        old_no += 1;
                        new_no += 1;
                    }
                    DiffKind::Hunk => {
                        (old_no, new_no) = hunk_start(&line.text);
                        rows.push(SplitRow::Full(kind, line.text.clone()));
                    }
                    _ => rows.push(SplitRow::Full(kind, line.text.clone())),
                }
            }
        }
    }
    flush(&mut rows, &mut removed, &mut added);
    rows
}

// First line numbers of a hunk header "@@ -12,5 +14,6 @@": (old, new).
fn hunk_start(header: &str) -> (u32, u32) {
    let mut fields = header.split_whitespace().skip(1);
    let mut number = || {
        let field = fields.next().unwrap_or("");
        field.trim_start_matches(|c| c == '-' || c == '+').split(',').next().and_then(|n| n.parse().ok()).unwrap_or(1)
    };
    let old = number();
    let new = number();
    (old, new)
}

/// Turn the output of "git show -- <file>" into rows. The file header (diff --git, index, ---, +++)
/// is dropped: the pane title names the file.
pub fn parse_diff(text: &str) -> Patch {
    // Without a hunk there is no code to show (binary file, mode change only). The whole text is
    // kept then, as it says what happened.
    let has_hunk = text.lines().any(|line| line.starts_with("@@"));

    let mut in_header = has_hunk;
    let mut lines = Vec::new();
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
        let text = match kind {
            DiffKind::Added | DiffKind::Removed | DiffKind::Context => expand_tabs(line),
            _ => line.to_owned(),
        };
        lines.push(DiffLine { kind, text });

        if lines.len() >= MAX_LINES {
            lines.push(DiffLine { kind: DiffKind::Note, text: "... diff too long, the rest is not shown".to_owned() });
            break;
        }
    }
    Patch::new(lines)
}

// Replace the tabs of a diff row by spaces up to the next tab stop. The first char of the row
// (+, - or space) is not code, so the stops are counted from the second one.
fn expand_tabs(line: &str) -> String {
    let mut chars = line.chars();
    let mut out = String::with_capacity(line.len());
    if let Some(prefix) = chars.next() {
        out.push(prefix);
    }

    let mut column = 0;
    for c in chars {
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
        assert_eq!(lines[3].text, "+new");
    }

    #[test]
    fn no_hunk_keeps_the_text() {
        let lines = parse_diff("diff --git a/f b/f\nBinary files a/f and b/f differ\n").unified;
        assert_eq!(lines.len(), 2);
        assert!(lines.iter().all(|l| l.kind == DiffKind::Note));
    }

    #[test]
    fn tabs_go_to_the_stops_of_the_code() {
        assert_eq!(expand_tabs("+\tx"), "+    x");
        assert_eq!(expand_tabs("+ab\tx"), "+ab  x");
        assert_eq!(expand_tabs(" \t\ty"), format!(" {}y", " ".repeat(8)));
    }

    #[test]
    fn changes_are_paired_and_numbered() {
        let text = "@@ -5,4 +5,4 @@\n a\n-b\n-c\n+B\n d\n";
        let patch = parse_diff(text);
        let pair = |i: usize| match &patch.split_view().rows[i] {
            SplitRow::Pair(old, new) => {
                (old.as_ref().map(|c| (c.no, c.text.clone())), new.as_ref().map(|c| (c.no, c.text.clone())))
            }
            SplitRow::Full(..) => panic!("full row"),
        };
        assert_eq!(patch.split_view().rows.len(), 5);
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
        assert_eq!(skip_cells("abcdef", 2), "cdef");
        assert_eq!(skip_cells("ab", 5), "");
        // the wide char is cut in half: its second cell becomes a space
        assert_eq!(skip_cells("\u{4e2d}x", 1), " x");

        let patch = parse_diff("@@ -1 +1 @@\n+abcdef\n");
        let row = |line: &Line| line.spans.iter().map(|s| s.text.as_str()).collect::<String>();
        assert_eq!(row(&patch.unified_lines(0, 5, 2, "")[1]), "+cdef");
        assert_eq!(row(&patch.unified_lines(0, 5, 2, "")[0]), " -1 +1 @@");
        let split = patch.split_lines(0, 5, 21, 2, "");
        assert!(split[1].spans.iter().any(|s| s.text.starts_with("cdef")));
        // longest code is 6 cells; 20 wide split leaves 9-2=7 for the code of a side
        // ... and the hunk header "@@ -1 +1 @@" is 11 cells, it limits when the pane is narrower
        assert_eq!(patch.max_hscroll(false, 4), 7);
        assert_eq!(patch.max_hscroll(false, 8), 3);
        assert_eq!(patch.max_hscroll(true, 21), 0);
    }

    #[test]
    fn added_and_removed_rows_have_a_background() {
        let patch = parse_diff(
            "@@ -1,2 +1,2 @@
 ctx
-old
+new
",
        );
        let unified = patch.unified_lines(0, 10, 0, "");
        let bgs: Vec<_> = unified.iter().map(|line| line.bg as u8).collect();
        assert_eq!(bgs, [Color::Black, Color::Black, Color::DeepRed, Color::DeepGreen].map(|c| c as u8));

        // the old side of the pair is red, the new one green, the gutter included
        let split = patch.split_lines(0, 10, 41, 0, "");
        let pair = &split[2];
        assert!(pair.spans.iter().take(2).all(|s| matches!(s.bg, Some(Color::DeepRed))));
        assert!(pair.spans.iter().rev().take(2).all(|s| matches!(s.bg, Some(Color::DeepGreen))));
    }

    #[test]
    fn rows_are_found_ignoring_case_and_wrap_round() {
        let patch = parse_diff(
            "@@ -1,4 +1,4 @@
 a Foo
-bar
+FOO bar
 z
",
        );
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
        let patch = parse_diff(
            "@@ -1 +1 @@
+a Foo b foo
",
        );
        let line = &patch.unified_lines(0, 5, 0, "FOO")[1];
        let marked: Vec<&str> = line.spans.iter().filter(|s| s.bg.is_some()).map(|s| s.text.as_str()).collect();
        assert_eq!(marked, ["Foo", "foo"]);
        let text: String = line.spans.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(text, "+a Foo b foo");
    }

    #[test]
    fn crlf_is_removed() {
        let lines = parse_diff("@@ -1 +1 @@\r\n+a\r\n").unified;
        assert_eq!(lines[1].text, "+a");
    }
}
