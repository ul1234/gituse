use std::fmt;

use crate::mode::diff::{DIFF_FORMAT_FILE_HEADER_CONTENT, DIFF_FORMAT_FILE_HEADER_LINE, DIFF_FORMAT_LINE_HEADER};
use crate::mode::{Filter, Output, ReadLine, SelectMenu};

pub const HEADER_LINE_COUNT: usize = 2;
pub const RESERVED_LINES_COUNT: usize = HEADER_LINE_COUNT + 1;

pub static ENTER_ALTERNATE_BUFFER_CODE: &[u8] = b"\x1b[?1049h";
pub static EXIT_ALTERNATE_BUFFER_CODE: &[u8] = b"\x1b[?1049l";
// Ask the terminal to send mouse presses and the wheel (1000) with the numbers as text (1006).
// The console would also ask for them when its mouse input flag is set, but not every terminal
// that hosts it passes that on. Written by the platform code that reads the mouse input.
// 1002 adds the moves while a button is down, for the selection of text.
pub static ENABLE_MOUSE_CODE: &[u8] = b"\x1b[?1000h\x1b[?1002h\x1b[?1006h";
pub static DISABLE_MOUSE_CODE: &[u8] = b"\x1b[?1006l\x1b[?1002l\x1b[?1000l";
pub static HIDE_CURSOR_CODE: &[u8] = b"\x1b[?25l";
pub static SHOW_CURSOR_CODE: &[u8] = b"\x1b[?25h";
pub static RESET_STYLE_CODE: &[u8] = b"\x1b[0;49m";
pub static BEGIN_TITLE_CODE: &[u8] = b"\x1b]0;";
pub static END_TITLE_CODE: &[u8] = b"\x07";

pub fn clear_until_new_line(buf: &mut Vec<u8>) {
    buf.extend_from_slice(b"\x1b[0K");
}

pub fn clear_to_end(buf: &mut Vec<u8>) {
    buf.extend_from_slice(b"\x1b[0J");
}

pub fn move_cursor_to_zero(buf: &mut Vec<u8>) {
    buf.extend_from_slice(b"\x1b[0;0H");
}

pub fn move_cursor_to_next_line(buf: &mut Vec<u8>) {
    buf.extend_from_slice(b"\x1b[1E");
}

pub fn set_background_color(buf: &mut Vec<u8>, color: Color) {
    buf.extend_from_slice(b"\x1b[48;");
    buf.extend_from_slice(color.code().as_bytes());
    buf.push(b'm');
}

static BEGIN_FOREGROUND_COLOR_CODE: &str = "\x1b[38;";
pub fn set_foreground_color(buf: &mut Vec<u8>, color: Color) {
    buf.extend_from_slice(BEGIN_FOREGROUND_COLOR_CODE.as_bytes());
    buf.extend_from_slice(color.code().as_bytes());
    buf.push(b'm');
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Color {
    Black,
    DarkRed,
    DarkGreen,
    DarkYellow,
    DarkBlue,
    DarkMagenta,
    DarkGray,
    White,
    // dim backgrounds for rows that were added or removed, readable under white text. They are
    // given by red, green and blue, as the dimmest green and red of the palette are not dim enough.
    DeepGreen,
    DeepRed,
    // the same, stronger: the words that were edited in a line that was added or removed
    StrongGreen,
    StrongRed,
    // the colors of the pieces of code (see `mode::syntax`), light enough for the dim backgrounds
    SyntaxKeyword,
    SyntaxType,
    SyntaxString,
    SyntaxComment,
    SyntaxNumber,
    SyntaxPreproc,
    SyntaxFunction,
    // a dim band, behind the rows that tell where a hunk starts
    Band,
    // the line that sets a hunk apart, a color no piece of code has
    Rule,
}
impl Color {
    // The color in the form the escape sequences take it after the 38 (text) or the 48 (background):
    // 5 and the number of the color of the 256 color palette, or 2 and red, green and blue.
    fn code(&self) -> &str {
        match self {
            Self::Black => "5;0",
            Self::DarkRed => "5;1",
            Self::DarkGreen => "5;2",
            Self::DarkYellow => "5;3",
            Self::DarkBlue => "5;4",
            Self::DarkMagenta => "5;5",
            Self::DarkGray => "5;8",
            Self::White => "5;15",
            Self::DeepGreen => "2;0;64;0",
            Self::DeepRed => "2;64;0;0",
            Self::StrongGreen => "2;0;108;0",
            Self::StrongRed => "2;108;0;0",
            Self::SyntaxKeyword => "5;177",
            Self::SyntaxType => "5;80",
            Self::SyntaxString => "5;180",
            Self::SyntaxComment => "5;246",
            Self::SyntaxNumber => "5;215",
            Self::SyntaxPreproc => "5;111",
            Self::SyntaxFunction => "5;229",
            Self::Band => "5;236",
            Self::Rule => "5;39",
        }
    }
}
impl fmt::Display for Color {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(BEGIN_FOREGROUND_COLOR_CODE)?;
        f.write_str(self.code())?;
        f.write_str("m")?;
        Ok(())
    }
}

/// A rectangle of the screen, in cells. (x, y) is the top left cell, counted from 0.
#[derive(Clone, Copy, Debug)]
pub struct Rect {
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
}
impl Rect {
    /// Width of the area inside the border.
    pub fn inner_width(&self) -> usize {
        (self.w as usize).saturating_sub(2)
    }

    /// Height of the area inside the border.
    pub fn inner_height(&self) -> usize {
        (self.h as usize).saturating_sub(2)
    }

    /// True when the cell is in the rectangle, the border included.
    pub fn contains(&self, x: u16, y: u16) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }

    /// Row inside the border (0 is the first one) of a cell, None on the border.
    pub fn inner_row(&self, x: u16, y: u16) -> Option<usize> {
        let inside = x > self.x && x + 1 < self.x + self.w && y > self.y && y + 1 < self.y + self.h;
        if inside {
            Some((y - self.y - 1) as usize)
        } else {
            None
        }
    }
}

/// How the body of the screen is split: the files and the commits share the narrow left column
/// (files on top), the diff takes the wide right column.
pub struct Layout {
    pub files: Rect,
    pub commits: Rect,
    pub diff: Rect,
}
impl Layout {
    pub fn new(viewport_size: (u16, u16)) -> Self {
        let (width, height) = viewport_size;
        let body_y = HEADER_LINE_COUNT as u16;
        // The last screen row is kept free: writing in its last cell could scroll the screen.
        let body_h = height.saturating_sub(RESERVED_LINES_COUNT as u16);

        // The left column is about a quarter of the screen, so most of the room is for code.
        let left_w = (width / 4).max(24).min(width / 2);
        let right_w = width - left_w;
        let top_h = body_h / 2;
        let bottom_h = body_h - top_h;

        Self {
            files: Rect { x: 0, y: body_y, w: left_w, h: top_h },
            commits: Rect { x: 0, y: body_y + top_h, w: left_w, h: bottom_h },
            diff: Rect { x: left_w, y: body_y, w: right_w, h: body_h },
        }
    }

    /// Only the diff, as large as the body of the screen. The other panes have no cell, nothing
    /// is drawn in them and no click is in them.
    pub fn zoomed(viewport_size: (u16, u16)) -> Self {
        let layout = Self::new(viewport_size);
        let none = Rect { x: 0, y: layout.files.y, w: 0, h: 0 };
        let diff = Rect { x: 0, y: layout.files.y, w: viewport_size.0, h: layout.files.h + layout.commits.h };
        Self { files: none, commits: none, diff }
    }
}

/// A piece of text of one color, part of a pane row.
pub struct Span {
    pub fg: Color,
    // background of this piece only, the one of the row when None
    pub bg: Option<Color>,
    pub text: String,
}
impl Span {
    pub fn new<S: Into<String>>(fg: Color, text: S) -> Self {
        Self { fg, bg: None, text: text.into() }
    }

    pub fn with_bg<S: Into<String>>(fg: Color, bg: Option<Color>, text: S) -> Self {
        Self { fg, bg, text: text.into() }
    }
}

/// One row inside a pane. `bg` fills the whole row, also the part after the last span.
pub struct Line {
    pub bg: Color,
    pub spans: Vec<Span>,
}
impl Line {
    pub fn new(bg: Color, spans: Vec<Span>) -> Self {
        Self { bg, spans }
    }

    pub fn plain<S: Into<String>>(fg: Color, text: S) -> Self {
        Self { bg: Color::Black, spans: vec![Span::new(fg, text)] }
    }

    /// A line across a pane `width` cells wide.
    pub fn rule(fg: Color, width: usize) -> Self {
        Self::plain(fg, "\u{2500}".repeat(width))
    }
}

/// Number of terminal cells a character takes: 2 for the wide (CJK, full width) ones.
pub fn char_width(c: char) -> usize {
    match c as u32 {
        0..=0x1F | 0x7F => 0,
        0x1100..=0x115F
        | 0x2E80..=0xA4CF
        | 0xAC00..=0xD7A3
        | 0xF900..=0xFAFF
        | 0xFE30..=0xFE6F
        | 0xFF00..=0xFF60
        | 0xFFE0..=0xFFE6
        | 0x20000..=0x3FFFD => 2,
        _ => 1,
    }
}

/// The char as the drawer shows it, and the cells it takes. A tab or other control char would
/// break the cell count, so it is shown as a space. Whatever counts cells, scrolls or copies text
/// of a pane has to use this, to agree with what is on the screen.
pub fn shown_char(c: char) -> (char, usize) {
    if c.is_control() {
        (' ', 1)
    } else {
        (c, char_width(c))
    }
}

/// Number of terminal cells a text takes, as the drawer shows it.
pub fn text_width(text: &str) -> usize {
    text.chars().map(|c| shown_char(c).1).sum()
}

pub trait SelectEntryDraw {
    fn draw(&self, drawer: &mut Drawer, hovered: bool, full: bool) -> usize;
}

pub struct Drawer {
    buf: Vec<u8>,
    pub viewport_size: (u16, u16),
    // true when a pane was drawn: panes are placed with absolute cursor moves, so the cursor is
    // left wherever the last one ended (see `clear_to_bottom`)
    pane_drawn: bool,
}

impl Drawer {
    pub fn new(mut buf: Vec<u8>, viewport_size: (u16, u16)) -> Self {
        buf.clear();
        Self { buf, viewport_size, pane_drawn: false }
    }

    pub fn take_buf(self) -> Vec<u8> {
        self.buf
    }

    pub fn clear_to_bottom(&mut self) {
        // The clear below starts at the cursor. After panes it must start on the free last row,
        // else it would wipe the panes that are drawn below the cursor.
        if self.pane_drawn {
            self.move_to(0, self.viewport_size.1.saturating_sub(1));
        }
        set_background_color(&mut self.buf, Color::Black);
        clear_to_end(&mut self.buf);
    }

    pub fn header(&mut self, current_mode_name: &str, left_help: &str, right_help: &str, spinner: u8) {
        let background_color = Color::Black;
        let foreground_color = Color::DarkYellow;

        let set_color = |buf: &mut Vec<u8>| {
            set_background_color(buf, background_color);
            set_foreground_color(buf, foreground_color);
        };

        let toggle_color = |buf: &mut Vec<u8>| {
            set_background_color(buf, foreground_color);
            set_foreground_color(buf, background_color);
        };

        move_cursor_to_zero(&mut self.buf);

        set_color(&mut self.buf);
        self.buf.push(b' ');
        self.buf.push(spinner);
        self.buf.push(b' ');

        toggle_color(&mut self.buf);
        self.buf.push(b' ');
        self.buf.extend_from_slice(current_mode_name.as_bytes());
        self.buf.push(b' ');

        let version = env!("CARGO_PKG_VERSION");
        let header_help = format!("[w]workspace [s]status [l]log [b]branches [t]tags [S]stash Ver:{}", version);
        let mut header_help = header_help.as_bytes();
        let current_mode_len = 3 + 1 + current_mode_name.len() + 1;
        let available_width = self.viewport_size.0.saturating_sub(1) as usize;

        if current_mode_len + header_help.len() > available_width {
            let overflow_len = current_mode_len + header_help.len() - available_width;
            header_help = &header_help[..header_help.len() - overflow_len];
        }

        let spacer_len = available_width - current_mode_len - header_help.len();

        set_color(&mut self.buf);
        self.buf.extend(std::iter::repeat(b' ').take(spacer_len));
        self.buf.extend_from_slice(header_help);

        self.next_line();

        toggle_color(&mut self.buf);

        let mut left_help = left_help.as_bytes();
        let mut right_help = right_help.as_bytes();

        if left_help.len() > available_width {
            left_help = &left_help[..available_width];
            right_help = &[];
        } else if left_help.len() + right_help.len() > available_width {
            let overflow_len = left_help.len() + right_help.len() - available_width;
            right_help = &right_help[..right_help.len() - overflow_len];
        }

        let spacer_len = 1 + available_width - left_help.len() - right_help.len();
        self.buf.extend_from_slice(left_help);
        self.buf.extend(std::iter::repeat(b' ').take(spacer_len));
        self.buf.extend_from_slice(right_help);

        move_cursor_to_next_line(&mut self.buf);

        set_background_color(&mut self.buf, Color::Black);
        set_foreground_color(&mut self.buf, Color::White);
    }

    pub fn str(&mut self, line: &str) {
        self.buf.extend_from_slice(line.as_bytes());
    }

    pub fn fmt(&mut self, args: fmt::Arguments) {
        use std::io::Write;
        self.buf.write_fmt(args).unwrap();
    }

    pub fn next_line(&mut self) {
        clear_until_new_line(&mut self.buf);
        move_cursor_to_next_line(&mut self.buf);
    }

    /// Put the cursor on a cell. x and y are counted from 0.
    pub fn move_to(&mut self, x: u16, y: u16) {
        use std::io::Write;
        write!(self.buf, "\x1b[{};{}H", y as u32 + 1, x as u32 + 1).unwrap();
    }

    fn set_colors(&mut self, fg: Color, bg: Color) {
        set_background_color(&mut self.buf, bg);
        set_foreground_color(&mut self.buf, fg);
    }

    /// Write `text` in at most `max_width` cells, return the number of cells used.
    fn push_clipped(&mut self, text: &str, max_width: usize) -> usize {
        let mut used = 0;
        let mut utf8_buf = [0; 4];
        for c in text.chars() {
            let (c, width) = shown_char(c);
            if used + width > max_width {
                break;
            }
            self.buf.extend_from_slice(c.encode_utf8(&mut utf8_buf).as_bytes());
            used += width;
        }
        used
    }

    /// Draw a bordered pane: the title sits in the top border, `lines` fill the inside from the
    /// top. Every cell of `rect` is written, so nothing of the previous screen stays visible.
    /// Each row is placed with an absolute cursor move, the panes can be drawn in any order.
    /// `bar` is the thumb of a sideways scroll bar (first cell, length) that is drawn in the
    /// bottom border, None for no bar.
    pub fn pane(&mut self, rect: Rect, title: &str, focused: bool, lines: &[Line], bar: Option<(usize, usize)>) {
        if rect.w < 4 || rect.h < 3 {
            return;
        }

        self.pane_drawn = true;
        let border_color = if focused { Color::DarkGreen } else { Color::DarkGray };
        let inner_w = rect.inner_width();

        // top border with the title: "+ title ---+"
        self.move_to(rect.x, rect.y);
        self.set_colors(border_color, Color::Black);
        self.str("\u{250c}");
        let mut used = 0;
        if inner_w > 2 {
            self.str(" ");
            set_foreground_color(&mut self.buf, if focused { Color::White } else { Color::DarkGray });
            used = 1 + self.push_clipped(title, inner_w - 2);
            set_foreground_color(&mut self.buf, border_color);
            self.str(" ");
            used += 1;
        }
        for _ in used..inner_w {
            self.str("\u{2500}");
        }
        self.str("\u{2510}");

        // inside rows
        for row in 0..rect.inner_height() {
            self.move_to(rect.x, rect.y + 1 + row as u16);
            self.set_colors(border_color, Color::Black);
            self.str("\u{2502}");

            let line = lines.get(row);
            set_background_color(&mut self.buf, line.map(|l| l.bg).unwrap_or(Color::Black));
            let mut used = 0;
            if let Some(line) = line {
                for span in &line.spans {
                    if used >= inner_w {
                        break;
                    }
                    set_background_color(&mut self.buf, span.bg.unwrap_or(line.bg));
                    set_foreground_color(&mut self.buf, span.fg);
                    used += self.push_clipped(&span.text, inner_w - used);
                }
            }
            // the rest of the row has the color of the row, not of the last piece
            set_background_color(&mut self.buf, line.map(|l| l.bg).unwrap_or(Color::Black));
            self.buf.extend(std::iter::repeat(b' ').take(inner_w - used));

            self.set_colors(border_color, Color::Black);
            self.str("\u{2502}");
        }

        // bottom border
        self.move_to(rect.x, rect.y + rect.h - 1);
        self.set_colors(border_color, Color::Black);
        self.str("\u{2514}");
        for cell in 0..inner_w {
            match bar {
                // the thumb is a heavy line in white
                Some((start, len)) if cell >= start && cell < start + len => {
                    set_foreground_color(&mut self.buf, Color::White);
                    self.str("\u{2501}");
                    set_foreground_color(&mut self.buf, border_color);
                }
                _ => self.str("\u{2500}"),
            }
        }
        self.str("\u{2518}");

        set_foreground_color(&mut self.buf, Color::White);
    }

    pub fn stash_details(&mut self, output: &Output) -> usize {
        let tab_bytes = [b' '; 4];
        let mut utf8_buf = [0; 4];

        set_background_color(&mut self.buf, Color::Black);

        let mut foreground_color = Color::White;
        let mut line_count = 0;
        for line in output.lines_from_scroll() {
            let mut x = 0;

            for c in line.chars() {
                let new_foreground_color = match c {
                    '+' => Color::DarkGreen,
                    '-' => Color::DarkRed,
                    _ => Color::White,
                };
                if std::mem::discriminant(&new_foreground_color) != std::mem::discriminant(&foreground_color) {
                    foreground_color = new_foreground_color;
                    set_foreground_color(&mut self.buf, foreground_color);
                }

                match c {
                    '\t' => {
                        self.buf.extend_from_slice(&tab_bytes);
                        x += tab_bytes.len();
                    }
                    _ => {
                        let bytes = c.encode_utf8(&mut utf8_buf).as_bytes();
                        self.buf.extend_from_slice(bytes);
                        x += 1;
                    }
                }

                if x >= self.viewport_size.0 as _ {
                    x -= self.viewport_size.0 as usize;
                    line_count += 1;
                }
            }

            self.next_line();

            line_count += 1;
            if line_count + 1 >= self.viewport_size.1 as _ {
                break;
            }
        }

        set_foreground_color(&mut self.buf, Color::White);

        line_count
    }

    pub fn _diff(&mut self, output: &Output) -> usize {
        let tab_bytes = [b' '; 4];
        let mut utf8_buf = [0; 4];

        set_background_color(&mut self.buf, Color::Black);

        let mut line_count = 0;
        for line in output.lines_from_scroll() {
            let mut x = 0;

            match line.chars().next() {
                Some('+') => set_foreground_color(&mut self.buf, Color::DarkGreen),
                Some('-') => set_foreground_color(&mut self.buf, Color::DarkRed),
                _ => set_foreground_color(&mut self.buf, Color::White),
            }

            for c in line.chars() {
                match c {
                    '\t' => {
                        self.buf.extend_from_slice(&tab_bytes);
                        x += tab_bytes.len();
                    }
                    _ => {
                        let bytes = c.encode_utf8(&mut utf8_buf).as_bytes();
                        self.buf.extend_from_slice(bytes);
                        x += 1;
                    }
                }

                if x >= self.viewport_size.0 as _ {
                    x -= self.viewport_size.0 as usize;
                    line_count += 1;
                }
            }

            self.next_line();

            line_count += 1;
            if line_count + 1 >= self.viewport_size.1 as _ {
                break;
            }
        }

        set_foreground_color(&mut self.buf, Color::White);

        line_count
    }

    pub fn diff_format(&mut self, output: &Output) -> usize {
        let tab_bytes = [b' '; 4];
        let mut utf8_buf = [0; 4];

        set_background_color(&mut self.buf, Color::Black);

        let mut line_count = 0;
        for line in output.lines_from_scroll() {
            let mut x = 0;
            let mut num_headers = 0;

            if line.starts_with(DIFF_FORMAT_FILE_HEADER_LINE) {
                set_foreground_color(&mut self.buf, Color::DarkYellow);
                let bytes = '-'.encode_utf8(&mut utf8_buf).as_bytes();
                for _ in 0..self.viewport_size.0 {
                    self.buf.extend_from_slice(bytes);
                }
                num_headers = DIFF_FORMAT_FILE_HEADER_LINE.len();
            } else if line.starts_with(DIFF_FORMAT_FILE_HEADER_CONTENT) {
                set_foreground_color(&mut self.buf, Color::DarkYellow);
                num_headers = DIFF_FORMAT_FILE_HEADER_CONTENT.len();
            } else if line.starts_with(DIFF_FORMAT_LINE_HEADER) {
                set_foreground_color(&mut self.buf, Color::DarkMagenta);
                num_headers = DIFF_FORMAT_FILE_HEADER_CONTENT.len();
            } else {
                match line.chars().next() {
                    Some('+') => set_foreground_color(&mut self.buf, Color::DarkGreen),
                    Some('-') => set_foreground_color(&mut self.buf, Color::DarkRed),
                    _ => set_foreground_color(&mut self.buf, Color::White),
                }
            }

            for c in line.chars().skip(num_headers) {
                match c {
                    '\t' => {
                        self.buf.extend_from_slice(&tab_bytes);
                        x += tab_bytes.len();
                    }
                    _ => {
                        let bytes = c.encode_utf8(&mut utf8_buf).as_bytes();
                        self.buf.extend_from_slice(bytes);
                        x += 1;
                    }
                }

                if x >= self.viewport_size.0 as _ {
                    x -= self.viewport_size.0 as usize;
                    line_count += 1;
                }
            }

            self.next_line();

            line_count += 1;
            if line_count + 1 >= self.viewport_size.1 as _ {
                break;
            }
        }

        set_foreground_color(&mut self.buf, Color::White);

        line_count
    }

    pub fn output(&mut self, output: &Output) -> usize {
        let tab_bytes = [b' '; 4];
        let mut utf8_buf = [0; 4];

        let mut line_count = 0;
        for line in output.lines_from_scroll() {
            let mut x = 0;
            for c in line.chars() {
                match c {
                    '\t' => {
                        self.buf.extend_from_slice(&tab_bytes);
                        x += tab_bytes.len();
                    }
                    _ => {
                        let bytes = c.encode_utf8(&mut utf8_buf).as_bytes();
                        self.buf.extend_from_slice(bytes);
                        x += 1;
                    }
                }

                if x >= self.viewport_size.0 as _ {
                    x -= self.viewport_size.0 as usize;
                    line_count += 1;
                }
            }

            self.next_line();

            line_count += 1;
            if line_count + 1 >= self.viewport_size.1 as _ {
                break;
            }
        }

        line_count
    }

    pub fn readline(&mut self, readline: &ReadLine, placeholder: &str) {
        let input = readline.input();

        set_background_color(&mut self.buf, Color::Black);
        set_foreground_color(&mut self.buf, Color::White);
        self.buf.extend_from_slice(input.as_bytes());

        set_background_color(&mut self.buf, Color::DarkRed);
        self.buf.push(b' ');
        set_background_color(&mut self.buf, Color::Black);

        if input.is_empty() {
            set_foreground_color(&mut self.buf, Color::DarkGray);
            self.buf.extend_from_slice(placeholder.as_bytes());
        }
    }

    pub fn filter(&mut self, filter: &Filter) -> usize {
        let text = filter.as_str();
        if !filter.is_filtering() {
            return 0;
        }

        const PREFIX: &str = "filter:";
        set_background_color(&mut self.buf, Color::DarkRed);
        set_foreground_color(&mut self.buf, Color::White);
        self.buf.extend_from_slice(PREFIX.as_bytes());

        let available_width = (self.viewport_size.0 as usize).saturating_sub(PREFIX.len() + 2);
        let (trimmed, text) = match text.char_indices().nth_back(available_width) {
            Some((i, _)) => (true, &text[i..]),
            None => (false, text),
        };
        self.buf.extend_from_slice(text.as_bytes());

        if filter.has_focus() {
            set_background_color(&mut self.buf, Color::White);
            self.buf.push(b' ');
            if !trimmed {
                set_background_color(&mut self.buf, Color::DarkRed);
            }
        }

        self.next_line();
        set_background_color(&mut self.buf, Color::Black);
        set_foreground_color(&mut self.buf, Color::White);

        1
    }

    pub fn select_menu<'entries, I, E>(
        &mut self,
        select: &SelectMenu,
        header_height: usize,
        show_full_hovered_entry: bool,
        entries: I,
    ) where
        I: 'entries + Iterator<Item = &'entries E>,
        E: 'entries + SelectEntryDraw,
    {
        let cursor_index = select.cursor;

        set_background_color(&mut self.buf, Color::Black);
        set_foreground_color(&mut self.buf, Color::White);

        let mut line_count = 0;
        let max_line_count = (self.viewport_size.1 as usize).saturating_sub(RESERVED_LINES_COUNT + header_height);

        for (i, entry) in entries.enumerate().skip(select.scroll) {
            let hovered = i == cursor_index;
            if hovered {
                set_background_color(&mut self.buf, Color::DarkMagenta);
            }

            line_count += entry.draw(self, hovered, hovered && show_full_hovered_entry);

            clear_until_new_line(&mut self.buf);
            move_cursor_to_next_line(&mut self.buf);

            if hovered {
                set_background_color(&mut self.buf, Color::Black);
            }

            if line_count >= max_line_count {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colors_are_written_from_the_palette_or_by_their_parts() {
        let background = |color| {
            let mut buf = Vec::new();
            set_background_color(&mut buf, color);
            String::from_utf8(buf).unwrap()
        };
        assert_eq!(background(Color::Black), "\x1b[48;5;0m");
        assert_eq!(background(Color::DeepGreen), "\x1b[48;2;0;64;0m");
        assert_eq!(Color::DeepRed.to_string(), "\x1b[38;2;64;0;0m");
        assert_eq!(Color::White.to_string(), "\x1b[38;5;15m");
    }

    #[test]
    fn mouse_cells_map_to_rows_inside_the_border() {
        let rect = Rect { x: 10, y: 2, w: 20, h: 6 };
        assert!(rect.contains(10, 2) && rect.contains(29, 7));
        assert!(!rect.contains(30, 2) && !rect.contains(10, 8) && !rect.contains(9, 2));

        // the border has no row, the first cell inside is row 0
        assert_eq!(rect.inner_row(10, 3), None);
        assert_eq!(rect.inner_row(11, 2), None);
        assert_eq!(rect.inner_row(11, 3), Some(0));
        assert_eq!(rect.inner_row(28, 6), Some(3));
        assert_eq!(rect.inner_row(29, 6), None);
        assert_eq!(rect.inner_row(28, 7), None);
    }
}
