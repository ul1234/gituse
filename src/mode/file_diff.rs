use crate::ui::{char_width, Color};

// Longest diff that is kept. A generated or minified file can have a diff of millions of lines,
// the pane needs only the top of it and the rest would just eat memory.
const MAX_LINES: usize = 20_000;

const TAB_WIDTH: usize = 4;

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
            Self::Added => Color::DarkGreen,
            Self::Removed => Color::DarkRed,
            Self::Context => Color::White,
            Self::Hunk => Color::DarkMagenta,
            Self::Note => Color::DarkGray,
        }
    }
}

/// One row of the diff of a file. `text` is ready to draw: tabs are expanded, no line end.
#[derive(Clone, Debug)]
pub struct DiffLine {
    pub kind: DiffKind,
    pub text: String,
}

/// Turn the output of "git show -- <file>" into rows. The file header (diff --git, index, ---, +++)
/// is dropped: the pane title names the file.
pub fn parse_diff(text: &str) -> Vec<DiffLine> {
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
    lines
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
        let lines = parse_diff(text);
        let kinds: Vec<_> = lines.iter().map(|l| l.kind).collect();
        assert_eq!(kinds, [DiffKind::Hunk, DiffKind::Context, DiffKind::Removed, DiffKind::Added, DiffKind::Note]);
        assert_eq!(lines[3].text, "+new");
    }

    #[test]
    fn no_hunk_keeps_the_text() {
        let lines = parse_diff("diff --git a/f b/f\nBinary files a/f and b/f differ\n");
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
    fn crlf_is_removed() {
        let lines = parse_diff("@@ -1 +1 @@\r\n+a\r\n");
        assert_eq!(lines[1].text, "+a");
    }
}
