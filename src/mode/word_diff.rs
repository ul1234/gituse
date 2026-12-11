// Word level differences between two lines, and the pairing of the removed and the added lines
// of a change, so that the diff can show which words of a line were edited.
//
// The idea, the cost model of the alignment and the greedy pairing of the lines come from the
// delta pager (https://github.com/dandavison/delta, MIT license); the code is written again for
// the needs of this program.

use std::{collections::HashMap, ops::Range};

use crate::ui::text_width;

// Cost of the edit operations. Starting a new group of changed tokens costs a little more, so
// that one change of three words is preferred to three changes of one word.
const DELETION_COST: u32 = 2;
const INSERTION_COST: u32 = 2;
const NEW_GROUP_COST: u32 = 1;

// Two lines are an edit of one another, and not two different lines, when this part of their
// words (0 nothing, 1 everything) is not common.
const MAX_LINE_DISTANCE: f64 = 0.6;

// Longest line that is compared, in bytes. The work grows with the product of the token counts
// of the two lines, a generated or minified line would stall the thread that parses the diff.
const MAX_LINE_LEN: usize = 1000;

// Most cells of the table that aligns two lines. Over that, only the middle part of the lines,
// without the text they have in common at both ends, is looked at, and it counts as one change.
const MAX_TABLE_CELLS: usize = 250_000;

// How many added lines are tried against one removed line, and how many lines of one side a
// change can have to be paired at all.
const PAIR_WINDOW: usize = 64;
const MAX_CHANGE_LINES: usize = 2000;

// Most cells of all the tables that align the lines of one change. The tables of a change of
// many lines that look alike but are not would take minutes to fill; over the budget the lines
// that are left are not aligned, they count as changed from end to end.
const MAX_CHANGE_CELLS: usize = 20_000_000;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Op {
    Keep,
    Delete,
    Insert,
}

/// The parts of two lines that make the difference: byte ranges of the old and of the new line,
/// and how different the lines are, from 0.0 (same words) to 1.0 (nothing in common).
#[derive(Debug, Default)]
pub struct LineEdit {
    pub old: Vec<Range<usize>>,
    pub new: Vec<Range<usize>>,
    pub distance: f64,
}

/// A removed (minus) line and an added (plus) line of a change that are an edit of one another,
/// with the edited parts of each.
#[derive(Debug)]
pub struct LinePair {
    pub minus: usize,
    pub plus: usize,
    pub minus_marks: Vec<Range<usize>>,
    pub plus_marks: Vec<Range<usize>>,
}

// One line cut in tokens: a word is one token, any other char is one token by itself.
struct Tokens<'a> {
    text: &'a str,
    tokens: Vec<&'a str>,
    ids: Vec<u32>,
    // ids of the tokens that are not blank, sorted, to tell fast that two lines have little in common
    bag: Vec<u32>,
    // cells of all the tokens that are not blank
    weight: u32,
}

// The ids of the tokens of all the lines of a change, and the cells each one takes (0 for blank).
#[derive(Default)]
struct Interner<'a> {
    ids: HashMap<&'a str, u32>,
    widths: Vec<u32>,
}
impl<'a> Interner<'a> {
    fn tokenize(&mut self, text: &'a str) -> Tokens<'a> {
        let mut tokens = Vec::new();
        let mut word_start = None;
        for (at, c) in text.char_indices() {
            let in_word = c.is_alphanumeric() || c == '_';
            match (in_word, word_start) {
                (true, None) => word_start = Some(at),
                (false, Some(start)) => {
                    tokens.push(&text[start..at]);
                    tokens.push(&text[at..at + c.len_utf8()]);
                    word_start = None;
                }
                (false, None) => tokens.push(&text[at..at + c.len_utf8()]),
                (true, Some(_)) => (),
            }
        }
        if let Some(start) = word_start {
            tokens.push(&text[start..]);
        }

        let mut ids = Vec::with_capacity(tokens.len());
        let (mut bag, mut weight) = (Vec::new(), 0);
        for &token in &tokens {
            let next = self.widths.len() as u32;
            let id = *self.ids.entry(token).or_insert(next);
            if id == next {
                self.widths.push(if token.trim().is_empty() { 0 } else { text_width(token) as u32 });
            }
            ids.push(id);
            if self.widths[id as usize] > 0 {
                bag.push(id);
                weight += self.widths[id as usize];
            }
        }
        bag.sort_unstable();
        Tokens { text, tokens, ids, bag, weight }
    }
}

/// The edit that turns the old line into the new one, word by word.
#[cfg(test)]
pub fn diff_lines(old: &str, new: &str) -> LineEdit {
    let mut interner = Interner::default();
    let (old, new) = (interner.tokenize(old), interner.tokenize(new));
    let mut budget = MAX_CHANGE_CELLS;
    diff_tokens(&old, &new, &interner.widths, &mut budget)
}

// The bytes and the cells of `count` tokens of a line, from the token `at` on.
fn measure(line: &Tokens, at: usize, count: usize, widths: &[u32]) -> (usize, u32) {
    let bytes = line.tokens[at..at + count].iter().map(|token| token.len()).sum();
    let cells = line.ids[at..at + count].iter().map(|&id| widths[id as usize]).sum();
    (bytes, cells)
}

// The edit that turns `old` into `new`; the table that aligns them is paid from `budget`.
fn diff_tokens(old: &Tokens, new: &Tokens, widths: &[u32], budget: &mut usize) -> LineEdit {
    let (mut old_at, mut new_at) = (0, 0); // token index
    let (mut old_byte, mut new_byte) = (0, 0);
    let (mut changed, mut kept) = (0, 0); // cells
    let mut edit = LineEdit::default();

    for (op, count) in align(&old.ids, &new.ids, budget) {
        match op {
            Op::Keep => {
                let (bytes, cells) = measure(old, old_at, count, widths);
                kept += cells;
                old_at += count;
                new_at += count;
                old_byte += bytes;
                new_byte += bytes;
            }
            Op::Delete => {
                let (bytes, cells) = measure(old, old_at, count, widths);
                changed += cells;
                push_range(&mut edit.old, old_byte..old_byte + bytes);
                old_at += count;
                old_byte += bytes;
            }
            Op::Insert => {
                let (bytes, cells) = measure(new, new_at, count, widths);
                changed += cells;
                push_range(&mut edit.new, new_byte..new_byte + bytes);
                new_at += count;
                new_byte += bytes;
            }
        }
    }

    bridge_blanks(&mut edit.old, old.text);
    bridge_blanks(&mut edit.new, new.text);
    let total = changed + 2 * kept;
    edit.distance = if total > 0 { f64::from(changed) / f64::from(total) } else { 0.0 };
    edit
}

// Add a range to a list, joined with the last one when they touch.
fn push_range(ranges: &mut Vec<Range<usize>>, range: Range<usize>) {
    match ranges.last_mut() {
        Some(last) if last.end == range.start => last.end = range.end,
        _ => ranges.push(range),
    }
}

// Join two changed parts that have nothing but blanks between them: one changed stretch reads
// better than two with a hole.
fn bridge_blanks(ranges: &mut Vec<Range<usize>>, text: &str) {
    let mut joined: Vec<Range<usize>> = Vec::with_capacity(ranges.len());
    for range in ranges.drain(..) {
        match joined.last_mut() {
            Some(last) if text[last.end..range.start].trim().is_empty() => last.end = range.end,
            _ => joined.push(range),
        }
    }
    *ranges = joined;
}

// The edit operations that turn the token ids `x` into `y`, as runs of (operation, count). The
// table that is filled for the tokens that differ takes its cells from `budget`.
fn align(x: &[u32], y: &[u32], budget: &mut usize) -> Vec<(Op, usize)> {
    let prefix = x.iter().zip(y).take_while(|(a, b)| a == b).count();
    let suffix = x[prefix..].iter().rev().zip(y[prefix..].iter().rev()).take_while(|(a, b)| a == b).count();
    let (x_mid, y_mid) = (&x[prefix..x.len() - suffix], &y[prefix..y.len() - suffix]);

    let mut runs = Vec::new();
    push_run(&mut runs, Op::Keep, prefix);
    let cells = (x_mid.len() + 1).saturating_mul(y_mid.len() + 1);
    if cells > MAX_TABLE_CELLS || cells > *budget {
        push_run(&mut runs, Op::Delete, x_mid.len());
        push_run(&mut runs, Op::Insert, y_mid.len());
    } else {
        *budget -= cells;
        for op in align_table(x_mid, y_mid) {
            push_run(&mut runs, op, 1);
        }
    }
    push_run(&mut runs, Op::Keep, suffix);
    runs
}

fn push_run(runs: &mut Vec<(Op, usize)>, op: Op, count: usize) {
    match runs.last_mut() {
        _ if count == 0 => (),
        Some(last) if last.0 == op => last.1 += count,
        _ => runs.push((op, count)),
    }
}

// The cheapest edit operations, one for each token, with the cost model of the constants above.
// The table has a row for each token of `y` and a column for each token of `x`; a cell holds the
// last operation of the cheapest way to get there, and the way back is read from it.
fn align_table(x: &[u32], y: &[u32]) -> Vec<Op> {
    let cols = x.len() + 1;
    let mut ops = vec![Op::Keep; cols * (y.len() + 1)];

    // the first row: the first i tokens of x deleted
    let mut prev_cost: Vec<u32> = (0..cols as u32).map(|i| i * DELETION_COST + NEW_GROUP_COST).collect();
    prev_cost[0] = 0;
    ops[1..cols].fill(Op::Delete);
    let mut cost = vec![0; cols];

    for (j, y_token) in y.iter().enumerate() {
        let row = (j + 1) * cols;
        // the first column: the first j+1 tokens of y inserted
        cost[0] = (j as u32 + 1) * INSERTION_COST + NEW_GROUP_COST;
        ops[row] = Op::Insert;
        let (mut left_cost, mut left_op) = (cost[0], Op::Insert);

        for (i, x_token) in x.iter().enumerate() {
            let col = i + 1;
            let up_op = ops[row - cols + col];
            let insert = prev_cost[col] + INSERTION_COST + u32::from(up_op == Op::Keep);
            let delete = left_cost + DELETION_COST + u32::from(left_op == Op::Keep);

            let (mut best, mut op) = (insert, Op::Insert);
            if delete < best {
                (best, op) = (delete, Op::Delete);
            }
            if x_token == y_token && prev_cost[i] < best {
                (best, op) = (prev_cost[i], Op::Keep);
            }
            cost[col] = best;
            ops[row + col] = op;
            (left_cost, left_op) = (best, op);
        }
        std::mem::swap(&mut prev_cost, &mut cost);
    }

    // back from the last cell to the first one
    let (mut col, mut row) = (x.len(), y.len());
    let mut path = Vec::with_capacity(x.len().max(y.len()) + 1);
    while col > 0 || row > 0 {
        let op = ops[row * cols + col];
        path.push(op);
        match op {
            Op::Insert => row -= 1,
            Op::Delete => col -= 1,
            Op::Keep => {
                col -= 1;
                row -= 1;
            }
        }
    }
    path.reverse();
    path
}

// True when the lines cannot be as close as `MAX_LINE_DISTANCE`: the words they do not share
// already make them too different. This is much cheaper than the alignment.
fn too_different(a: &Tokens, b: &Tokens, widths: &[u32]) -> bool {
    let total = a.weight + b.weight;
    if total == 0 {
        return false;
    }

    let mut shared = 0;
    let (mut i, mut j) = (0, 0);
    while i < a.bag.len() && j < b.bag.len() {
        match a.bag[i].cmp(&b.bag[j]) {
            std::cmp::Ordering::Equal => {
                shared += widths[a.bag[i] as usize];
                i += 1;
                j += 1;
            }
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
        }
    }
    let not_shared = (a.weight - shared) + (b.weight - shared);
    f64::from(not_shared) > MAX_LINE_DISTANCE * f64::from(total) + 1e-9
}

/// Find the lines of a change that are an edit of one another: the removed lines `minus` and the
/// added lines `plus`, in the order of the diff. Each removed line is paired with the first of the
/// added lines after the last pair that is close enough to it, the lines passed over stay alone.
/// The pairs come in the order of both sides. A change that is too big, or has a very long line,
/// is not paired.
pub fn pair_lines(minus: &[&str], plus: &[&str]) -> Vec<LinePair> {
    let mut pairs = Vec::new();
    let too_big = minus.len() > MAX_CHANGE_LINES || plus.len() > MAX_CHANGE_LINES;
    if too_big || minus.iter().chain(plus).any(|line| line.len() > MAX_LINE_LEN) {
        return pairs;
    }

    let mut interner = Interner::default();
    let minus_tokens: Vec<Tokens> = minus.iter().map(|line| interner.tokenize(line)).collect();
    let plus_tokens: Vec<Tokens> = plus.iter().map(|line| interner.tokenize(line)).collect();

    let mut budget = MAX_CHANGE_CELLS;
    let mut next_plus = 0;
    for (minus_at, minus_line) in minus_tokens.iter().enumerate() {
        let window = next_plus..plus_tokens.len().min(next_plus + PAIR_WINDOW);
        for plus_at in window {
            let plus_line = &plus_tokens[plus_at];
            if too_different(minus_line, plus_line, &interner.widths) {
                continue;
            }
            let edit = diff_tokens(minus_line, plus_line, &interner.widths, &mut budget);
            if edit.distance <= MAX_LINE_DISTANCE {
                pairs.push(LinePair { minus: minus_at, plus: plus_at, minus_marks: edit.old, plus_marks: edit.new });
                next_plus = plus_at + 1;
                break;
            }
        }
    }
    pairs
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parts<'a>(text: &'a str, ranges: &[Range<usize>]) -> Vec<&'a str> {
        ranges.iter().map(|range| &text[range.clone()]).collect()
    }

    #[test]
    fn changed_words_are_found() {
        let (old, new) = ("int count = get_total(a, b);", "int count = get_sum(a, b, c);");
        let edit = diff_lines(old, new);
        assert_eq!(parts(old, &edit.old), ["get_total"]);
        assert_eq!(parts(new, &edit.new), ["get_sum", ", c"]);
        assert!(edit.distance > 0.0 && edit.distance < MAX_LINE_DISTANCE);
    }

    #[test]
    fn same_lines_have_no_edit() {
        let edit = diff_lines("a = b;", "a = b;");
        assert!(edit.old.is_empty() && edit.new.is_empty());
        assert_eq!(edit.distance, 0.0);
    }

    #[test]
    fn blanks_between_changes_are_part_of_them() {
        let (old, new) = ("x one two y", "x uno dos y");
        let edit = diff_lines(old, new);
        assert_eq!(parts(old, &edit.old), ["one two"]);
        assert_eq!(parts(new, &edit.new), ["uno dos"]);
    }

    #[test]
    fn different_lines_are_far_apart() {
        assert!(diff_lines("return value;", "static void other(int x)").distance > MAX_LINE_DISTANCE);
    }

    #[test]
    fn a_new_line_in_the_middle_does_not_shift_the_pairs() {
        let minus = ["first line here", "second line here", "third line here"];
        let plus = ["first line there", "a brand new unrelated statement", "second line there", "third line there"];
        let pairs = pair_lines(&minus, &plus);
        let found: Vec<_> = pairs.iter().map(|pair| (pair.minus, pair.plus)).collect();
        assert_eq!(found, [(0, 0), (1, 2), (2, 3)]);
        assert_eq!(parts(minus[1], &pairs[1].minus_marks), ["here"]);
        assert_eq!(parts(plus[2], &pairs[1].plus_marks), ["there"]);
    }

    #[test]
    fn lines_with_nothing_in_common_are_not_paired() {
        assert!(pair_lines(&["alpha beta gamma"], &["one two three four"]).is_empty());
    }

    #[test]
    fn long_lines_are_not_paired() {
        let long = "word ".repeat(MAX_LINE_LEN);
        assert!(pair_lines(&[long.as_str()], &[long.as_str()]).is_empty());
    }

    #[test]
    fn huge_tables_are_one_change() {
        let x: Vec<u32> = (0..800).collect();
        let y: Vec<u32> = (1000..1800).collect();
        let mut budget = MAX_CHANGE_CELLS;
        assert_eq!(align(&x, &y, &mut budget), [(Op::Delete, 800), (Op::Insert, 800)]);
    }

    #[test]
    fn a_spent_budget_leaves_the_tokens_unaligned() {
        let (x, y) = ([1, 2, 3], [1, 9, 3]);
        let mut plenty = MAX_CHANGE_CELLS;
        assert_eq!(align(&x, &y, &mut plenty), [(Op::Keep, 1), (Op::Delete, 1), (Op::Insert, 1), (Op::Keep, 1)]);
        // the middle is 1 x 1 tokens: a 2 x 2 table, and the budget has 3 cells
        let mut budget = 3;
        assert_eq!(align(&x, &y, &mut budget), [(Op::Keep, 1), (Op::Delete, 1), (Op::Insert, 1), (Op::Keep, 1)]);
        assert_eq!(budget, 3);
        let mut enough = 4;
        align(&x, &y, &mut enough);
        assert_eq!(enough, 0);
    }

    #[test]
    fn wide_chars_are_whole_tokens_in_ranges() {
        let (old, new) = ("a \u{4e2d}\u{6587} b", "a \u{4e2d}\u{5b57} b");
        let edit = diff_lines(old, new);
        // the two chars are one word, so the whole word is the change
        assert_eq!(parts(old, &edit.old), ["\u{4e2d}\u{6587}"]);
        assert_eq!(parts(new, &edit.new), ["\u{4e2d}\u{5b57}"]);
    }
}
