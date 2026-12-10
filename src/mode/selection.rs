use crate::ui::{char_width, Color, Line, Span};

// Background of the selected cells.
const SELECTED_BG: Color = Color::DarkBlue;

/// Text selected with the mouse inside one pane, as for a terminal: from the first cell to the
/// last one, whole rows in between. Cells are (row, column) counted from the top left cell inside
/// the border of the pane.
#[derive(Clone, Copy, Debug)]
pub struct Selection {
    pub anchor: (usize, usize),
    pub end: (usize, usize),
}

// Cells a char takes. A control char is drawn as a space.
fn cells(c: char) -> usize {
    if c.is_control() {
        1
    } else {
        char_width(c)
    }
}

impl Selection {
    pub fn new(pos: (usize, usize)) -> Self {
        Self { anchor: pos, end: pos }
    }

    /// True when nothing is selected: the mouse did not move from the cell it went down on.
    pub fn is_empty(&self) -> bool {
        self.anchor == self.end
    }

    // Cells of row `row` that are selected, as from..to, None when the row is outside.
    fn row_range(&self, row: usize, width: usize) -> Option<(usize, usize)> {
        let (first, last) = if self.anchor <= self.end { (self.anchor, self.end) } else { (self.end, self.anchor) };
        if row < first.0 || row > last.0 {
            return None;
        }
        let from = if row == first.0 { first.1 } else { 0 };
        // the cell the mouse is on is selected too
        let to = if row == last.0 { last.1 + 1 } else { width };
        Some((from.min(width), to.min(width)))
    }

    /// The selected text of the rows `lines` of a pane `width` cells wide, rows joined by a line
    /// feed, the spaces at the end of a row dropped.
    pub fn text(&self, lines: &[Line], width: usize) -> String {
        let (first, last) = if self.anchor <= self.end { (self.anchor.0, self.end.0) } else { (self.end.0, self.anchor.0) };

        let rows: Vec<String> = (first..=last)
            .map(|row| {
                let (from, to) = self.row_range(row, width).unwrap_or((0, 0));
                let text = lines.get(row).map(|line| line_text(line, from, to)).unwrap_or_default();
                text.trim_end().to_owned()
            })
            .collect();
        rows.join("\n").trim_end().to_owned()
    }

    /// Paint the selection on the rows of a pane `width` cells wide and `height` rows high.
    pub fn apply(&self, lines: &mut Vec<Line>, width: usize, height: usize) {
        for row in 0..height {
            let (from, to) = match self.row_range(row, width) {
                Some(range) => range,
                None => continue,
            };
            // the rows under the last line of text can be selected too
            while lines.len() <= row {
                lines.push(Line::plain(Color::White, ""));
            }
            highlight(&mut lines[row], from, to);
        }
    }
}

// The text of the cells from..to of a row. A wide char belongs to the cell it starts in.
fn line_text(line: &Line, from: usize, to: usize) -> String {
    let mut text = String::new();
    let mut pos = 0;
    for span in &line.spans {
        for c in span.text.chars() {
            if pos >= from && pos < to {
                text.push(if c.is_control() { ' ' } else { c });
            }
            pos += cells(c);
        }
    }
    text
}

// Give the cells from..to of a row the color of the selection, also where the row has no text.
fn highlight(line: &mut Line, from: usize, to: usize) {
    let mut spans = Vec::new();
    let mut pos = 0;
    for span in line.spans.drain(..) {
        let (mut before, mut inside, mut after) = (String::new(), String::new(), String::new());
        for c in span.text.chars() {
            let part = if pos < from {
                &mut before
            } else if pos < to {
                &mut inside
            } else {
                &mut after
            };
            part.push(c);
            pos += cells(c);
        }

        if !before.is_empty() {
            spans.push(Span { fg: span.fg, bg: span.bg, text: before });
        }
        if !inside.is_empty() {
            spans.push(Span { fg: Color::White, bg: Some(SELECTED_BG), text: inside });
        }
        if !after.is_empty() {
            spans.push(Span { fg: span.fg, bg: span.bg, text: after });
        }
    }

    // The row ends before the selection does: show the empty cells too.
    if pos < from {
        spans.push(Span::new(Color::White, " ".repeat(from - pos)));
        pos = from;
    }
    if pos < to {
        spans.push(Span { fg: Color::White, bg: Some(SELECTED_BG), text: " ".repeat(to - pos) });
    }
    line.spans = spans;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(texts: &[&str]) -> Vec<Line> {
        texts.iter().map(|text| Line::plain(Color::White, *text)).collect()
    }

    #[test]
    fn text_runs_from_the_first_cell_to_the_last() {
        let lines = rows(&["first row", "second", "third row"]);
        // from "rst row" of the first row to "thi" of the third
        let selection = Selection { anchor: (0, 2), end: (2, 2) };
        assert_eq!(selection.text(&lines, 20), "rst row\nsecond\nthi");

        // the other way round gives the same
        let selection = Selection { anchor: (2, 2), end: (0, 2) };
        assert_eq!(selection.text(&lines, 20), "rst row\nsecond\nthi");

        // one row: both end cells are in
        let selection = Selection { anchor: (1, 1), end: (1, 3) };
        assert_eq!(selection.text(&lines, 20), "eco");
    }

    #[test]
    fn wide_chars_count_two_cells() {
        let lines = rows(&["a\u{4e2d}b"]);
        let selection = Selection { anchor: (0, 1), end: (0, 2) };
        assert_eq!(selection.text(&lines, 10), "\u{4e2d}");
    }

    #[test]
    fn rows_without_text_and_trailing_spaces_are_trimmed() {
        let lines = rows(&["ab   ", "cd"]);
        let selection = Selection { anchor: (0, 0), end: (4, 3) };
        assert_eq!(selection.text(&lines, 10), "ab\ncd");
    }

    #[test]
    fn painted_row_keeps_its_width_and_marks_only_the_selection() {
        let mut lines = rows(&["abcdef"]);
        Selection { anchor: (0, 1), end: (0, 8) }.apply(&mut lines, 10, 3);

        let total: usize = lines[0].spans.iter().map(|s| s.text.chars().count()).sum();
        assert_eq!(total, 9);
        let marked: String = lines[0].spans.iter().filter(|s| s.bg.is_some()).map(|s| s.text.as_str()).collect();
        // "bcdef" and the four empty cells to the end of the selection... up to cell 8 included
        assert_eq!(marked, "bcdef   ");
        // the rows under the text exist now but are not part of the selection
        assert_eq!(lines.len(), 1);
    }
}
