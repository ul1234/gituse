// A small syntax highlighter for the code of a diff. It knows the C and C++ family only, which is
// what the code of this repository is: a line is cut in comments, strings, numbers, keywords,
// types, preprocessor directives and function calls. It keeps no more state than a block comment
// that goes on over the lines, so it is no parser and it takes a few shortcuts: it does not know
// raw strings or macros that hide a keyword.

use std::ops::Range;

use crate::ui::Color;

/// What a piece of code is. The plain code has no class.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Class {
    Keyword,
    Type,
    Str,
    Comment,
    Number,
    Preproc,
    Function,
}
impl Class {
    pub fn color(self) -> Color {
        match self {
            Self::Keyword => Color::SyntaxKeyword,
            Self::Type => Color::SyntaxType,
            Self::Str => Color::SyntaxString,
            Self::Comment => Color::SyntaxComment,
            Self::Number => Color::SyntaxNumber,
            Self::Preproc => Color::SyntaxPreproc,
            Self::Function => Color::SyntaxFunction,
        }
    }
}

/// A piece of a line of code (byte range) and what it is.
pub type Token = (Range<usize>, Class);

const C_KEYWORDS: &[&str] = &[
    "alignas",
    "alignof",
    "and",
    "asm",
    "auto",
    "break",
    "case",
    "catch",
    "class",
    "concept",
    "const",
    "const_cast",
    "consteval",
    "constexpr",
    "constinit",
    "continue",
    "co_await",
    "co_return",
    "co_yield",
    "decltype",
    "default",
    "delete",
    "do",
    "dynamic_cast",
    "else",
    "enum",
    "explicit",
    "export",
    "extern",
    "false",
    "final",
    "for",
    "friend",
    "goto",
    "if",
    "inline",
    "mutable",
    "namespace",
    "new",
    "noexcept",
    "not",
    "nullptr",
    "NULL",
    "operator",
    "or",
    "override",
    "private",
    "protected",
    "public",
    "register",
    "reinterpret_cast",
    "requires",
    "restrict",
    "return",
    "sizeof",
    "static",
    "static_assert",
    "static_cast",
    "struct",
    "switch",
    "template",
    "this",
    "thread_local",
    "throw",
    "true",
    "try",
    "typedef",
    "typeid",
    "typename",
    "union",
    "using",
    "virtual",
    "volatile",
    "while",
    "_Alignas",
    "_Alignof",
    "_Atomic",
    "_Static_assert",
    "_Thread_local",
];

const C_TYPES: &[&str] = &[
    "bool", "char", "char16_t", "char32_t", "double", "float", "int", "long", "short", "signed", "unsigned", "void",
    "wchar_t", "_Bool", "_Complex", "FILE",
];

/// The languages that have a highlighter.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Language {
    C,
}

/// The language of the code in a file, from the end of its name. None when it is not known.
pub fn language_of(path: &str) -> Option<Language> {
    let extension = path.rsplit('.').next()?.to_ascii_lowercase();
    match extension.as_str() {
        "c" | "h" | "cc" | "cpp" | "cxx" | "hh" | "hpp" | "hxx" | "inl" | "ipp" | "ispc" => Some(Language::C),
        _ => None,
    }
}

/// Highlights the lines of a piece of code one after the other. The state it carries from a line
/// to the next is only that a block comment is open.
#[derive(Clone, Debug, Default)]
pub struct Highlighter {
    in_comment: bool,
}
impl Highlighter {
    /// A highlighter that starts in the middle of a block comment.
    pub fn in_comment() -> Self {
        Self { in_comment: true }
    }

    /// The pieces of the next line of code that are more than plain code, in order.
    pub fn line(&mut self, text: &str) -> Vec<Token> {
        let bytes = text.as_bytes();
        let mut tokens = Vec::new();
        let mut at = 0;

        // the end of a comment that was opened on an earlier line
        if self.in_comment {
            match text.find("*/") {
                Some(end) => {
                    tokens.push((0..end + 2, Class::Comment));
                    self.in_comment = false;
                    at = end + 2;
                }
                None => {
                    if !text.is_empty() {
                        tokens.push((0..text.len(), Class::Comment));
                    }
                    return tokens;
                }
            }
        }

        // a directive is the first thing of the line: "#include", "#  define"
        let mut first = true;
        while at < bytes.len() {
            let c = bytes[at];
            let is_first = first && !c.is_ascii_whitespace();
            first = first && c.is_ascii_whitespace();

            match c {
                b'/' if bytes.get(at + 1) == Some(&b'*') => {
                    let end = text[at + 2..].find("*/").map(|end| at + 2 + end + 2);
                    self.in_comment = end.is_none();
                    let end = end.unwrap_or(text.len());
                    tokens.push((at..end, Class::Comment));
                    at = end;
                }
                b'/' if bytes.get(at + 1) == Some(&b'/') => {
                    tokens.push((at..text.len(), Class::Comment));
                    at = text.len();
                }
                b'"' | b'\'' => {
                    let end = quoted_end(bytes, at);
                    tokens.push((at..end, Class::Str));
                    at = end;
                }
                b'#' if is_first => {
                    // the # and the name of the directive, with the blanks between them
                    let name_start = at + 1 + bytes[at + 1..].iter().take_while(|b| b.is_ascii_whitespace()).count();
                    let end = name_start + bytes[name_start..].iter().take_while(|b| is_word(**b)).count();
                    tokens.push((at..end, Class::Preproc));
                    at = end;
                    // the header of an include in angle brackets is like a string
                    if &text[name_start..end] == "include" {
                        let blanks = bytes[at..].iter().take_while(|b| b.is_ascii_whitespace()).count();
                        if bytes.get(at + blanks) == Some(&b'<') {
                            let start = at + blanks;
                            let close = bytes[start..].iter().position(|&b| b == b'>');
                            let end = close.map_or(text.len(), |close| start + close + 1);
                            tokens.push((start..end, Class::Str));
                            at = end;
                        }
                    }
                }
                b'0'..=b'9' => {
                    let end = number_end(bytes, at);
                    tokens.push((at..end, Class::Number));
                    at = end;
                }
                b'.' if bytes.get(at + 1).map_or(false, u8::is_ascii_digit) => {
                    let end = number_end(bytes, at + 1);
                    tokens.push((at..end, Class::Number));
                    at = end;
                }
                c if is_word_start(c) => {
                    let end = at + bytes[at..].iter().take_while(|b| is_word(**b)).count();
                    let word = &text[at..end];
                    let class = if C_KEYWORDS.contains(&word) {
                        Some(Class::Keyword)
                    } else if is_type(word) {
                        Some(Class::Type)
                    } else if next_is_call(bytes, end) {
                        Some(Class::Function)
                    } else {
                        None
                    };
                    if let Some(class) = class {
                        tokens.push((at..end, class));
                    }
                    at = end;
                }
                // any other char, one whole char when it is not ASCII
                _ => at += text[at..].chars().next().map_or(1, char::len_utf8),
            }
        }
        tokens
    }
}

fn is_word_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

fn is_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

// A type: a keyword of the language, a name that ends in _t (size_t, uint32_t) or one in the
// style of this code base, a t and a capital (tBOOL, tL0Msg_Generic).
fn is_type(word: &str) -> bool {
    let bytes = word.as_bytes();
    C_TYPES.contains(&word)
        || (word.len() > 2 && word.ends_with("_t"))
        || (bytes.len() > 1 && bytes[0] == b't' && bytes[1].is_ascii_uppercase())
}

// True when the next thing after the blanks that follow `end` is an opening parenthesis.
fn next_is_call(bytes: &[u8], end: usize) -> bool {
    let blanks = bytes[end..].iter().take_while(|b| **b == b' ' || **b == b'\t').count();
    bytes.get(end + blanks) == Some(&b'(')
}

// The end of the string or char literal that starts at `start` with its quote: after the same
// quote that is not escaped, or the end of the line when the literal is not closed.
fn quoted_end(bytes: &[u8], start: usize) -> usize {
    let quote = bytes[start];
    let mut at = start + 1;
    while at < bytes.len() {
        match bytes[at] {
            b'\\' => at += 2,
            b if b == quote => return at + 1,
            _ => at += 1,
        }
    }
    bytes.len()
}

// The end of the number that starts at `start`: digits, letters of the base and the suffix, dots,
// the quotes C++ allows between digits, and the sign of an exponent.
fn number_end(bytes: &[u8], start: usize) -> usize {
    let mut at = start;
    while at < bytes.len() {
        let b = bytes[at];
        let after_exponent = matches!(b, b'+' | b'-') && at > start && matches!(bytes[at - 1], b'e' | b'E' | b'p' | b'P');
        if is_word(b)
            || b == b'.'
            || (b == b'\'' && bytes.get(at + 1).map_or(false, u8::is_ascii_alphanumeric))
            || after_exponent
        {
            at += 1;
        } else {
            break;
        }
    }
    at
}

/// True when the first line of a piece of code is in a block comment that was opened before it:
/// it starts with the * that the lines of such a comment have, as in " * text" or " */".
pub fn starts_in_comment(first_line: &str) -> bool {
    let rest = first_line.trim_start();
    match rest.strip_prefix('*') {
        Some(after) => after.is_empty() || after.starts_with(' ') || after.starts_with('/'),
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn classes(text: &str) -> Vec<(&str, Class)> {
        let tokens = Highlighter::default().line(text);
        tokens.into_iter().map(|(range, class)| (&text[range], class)).collect()
    }

    #[test]
    fn keywords_types_numbers_and_calls() {
        assert_eq!(
            classes("static int x = foo(0x1F, 2.5e-3f);"),
            [
                ("static", Class::Keyword),
                ("int", Class::Type),
                ("foo", Class::Function),
                ("0x1F", Class::Number),
                ("2.5e-3f", Class::Number),
            ]
        );
    }

    #[test]
    fn project_and_standard_type_names() {
        let found = classes("tBOOL b; size_t n; tL0Msg_Generic* m; tabs t; uint32_t u;");
        let types: Vec<&str> = found.iter().filter(|(_, class)| *class == Class::Type).map(|(text, _)| *text).collect();
        assert_eq!(types, ["tBOOL", "size_t", "tL0Msg_Generic", "uint32_t"]);
    }

    #[test]
    fn strings_have_escapes_and_chars_have_quotes() {
        let found = classes(r#"x = "a \" b" + '\'' + y;"#);
        assert_eq!(found, [(r#""a \" b""#, Class::Str), (r#"'\''"#, Class::Str)]);
        // a string that is not closed goes to the end of the line
        assert_eq!(classes("p = \"open"), [("\"open", Class::Str)]);
    }

    #[test]
    fn comments_end_at_the_end_of_the_line_or_go_on() {
        assert_eq!(classes("a(); // done"), [("a", Class::Function), ("// done", Class::Comment)]);
        let mut highlighter = Highlighter::default();
        let first = "x /* open";
        let second = "still comment";
        let third = "end */ y();";
        assert_eq!(highlighter.line(first), [(2..first.len(), Class::Comment)]);
        assert_eq!(highlighter.line(second), [(0..second.len(), Class::Comment)]);
        let tokens = highlighter.line(third);
        assert_eq!(tokens[0], (0..6, Class::Comment));
        assert_eq!(&third[tokens[1].0.clone()], "y");
        // the comment is closed now
        assert!(highlighter.line("plain").is_empty());
    }

    #[test]
    fn comment_markers_inside_a_string_are_text() {
        assert_eq!(classes(r#"s = "/* not */";"#), [(r#""/* not */""#, Class::Str)]);
    }

    #[test]
    fn directives_and_includes() {
        assert_eq!(classes("#include <stdio.h>"), [("#include", Class::Preproc), ("<stdio.h>", Class::Str)]);
        assert_eq!(classes("  #  define MAX 10"), [("#  define", Class::Preproc), ("10", Class::Number)]);
        assert_eq!(classes("#include \"a.h\""), [("#include", Class::Preproc), ("\"a.h\"", Class::Str)]);
        // a # that is not the first thing is an operator of the preprocessor
        assert!(classes("a ## b").is_empty());
    }

    #[test]
    fn non_ascii_text_does_not_break_the_scan() {
        let found = classes("s = \"\u{4e2d}\u{6587}\"; // \u{6ce8}\u{91ca} x");
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].1, Class::Str);
        assert_eq!(found[1].1, Class::Comment);
    }

    #[test]
    fn files_are_told_by_their_ending() {
        assert_eq!(language_of("a/b/code.CPP"), Some(Language::C));
        assert_eq!(language_of("x.h"), Some(Language::C));
        assert_eq!(language_of("notes.txt"), None);
        assert_eq!(language_of("Makefile"), None);
    }

    #[test]
    fn a_hunk_can_start_inside_a_comment() {
        assert!(starts_in_comment(" * more text"));
        assert!(starts_in_comment("   */"));
        assert!(!starts_in_comment("*p = 1;"));
        assert!(!starts_in_comment("int x;"));
    }
}
