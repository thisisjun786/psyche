// SPDX-License-Identifier: AGPL-3.0-only

use std::ops::Range;

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

pub(crate) fn width(s: &str) -> usize {
    static CJK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *CJK.get_or_init(|| std::env::var("PSYCHE_AMBIGUOUS_WIDTH").as_deref() == Ok("2")) {
        s.width_cjk()
    } else {
        s.width()
    }
}

/// Keep line feeds for layout. Show terminal controls, Unicode line separators
/// and bidirectional formatting marks as visible escapes.
pub(crate) fn printable(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        let formatting = matches!(
            c,
            '\u{ad}' | '\u{61c}' | '\u{115f}' | '\u{1160}' | '\u{180e}'
                | '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}' | '\u{3164}' | '\u{feff}' | '\u{ffa0}'
        );
        if (c.is_control() && c != '\n') || formatting {
            out.extend(c.escape_default());
        } else {
            out.push(c);
        }
    }
    out
}

// A terminal control is never part of a printable row, even after Markdown decoding.
pub(crate) fn clip(text: &str, cols: usize) -> String {
    let text = printable(text).replace('\n', "\\n");
    let mut used = 0;
    text.graphemes(true)
        .take_while(|g| {
            used += width(g);
            used <= cols
        })
        .collect()
}

pub(crate) fn wrap(s: &str, columns: usize) -> Vec<String> {
    wrap_at(s, columns, 0, width).0
}

/// The rows of one line broken at spaces, which are left out where a row ends.
/// Only a word wider than a whole row is broken inside.
pub(crate) fn wrap_words(s: &str, columns: usize) -> Vec<Range<usize>> {
    // A row that fits keeps the spaces around it, as code may have.
    if width(s) <= columns {
        return std::iter::once(0..s.len()).collect();
    }
    let mut rows = Vec::new();
    let mut row = 0..0;
    let mut next = 0;
    for word in s.split(' ') {
        let at = next;
        next += word.len() + 1;
        if word.is_empty() {
            continue;
        }
        let end = at + word.len();
        if !row.is_empty() && width(&s[row.start..end]) > columns {
            rows.push(row.clone());
            row = at..at;
        }
        if row.is_empty() {
            row.start = at;
        }
        row.end = end;
        if width(word) > columns {
            let pieces = wrap(word, columns);
            // More words may still fit after the last piece.
            for piece in &pieces[..pieces.len() - 1] {
                rows.push(row.start..row.start + piece.len());
                row.start += piece.len();
            }
        }
    }
    rows.push(row);
    rows
}

/// Some terminals give even Greek and accented letters two cells. Reserve
/// two per non-ASCII scalar when clipping could hide part of an action.
pub(crate) fn review_lines(s: &str, columns: usize) -> Vec<String> {
    wrap_at(s, columns, 0, |g| {
        g.chars().map(|c| if c.is_ascii() { 1 } else { 2 }).sum()
    })
    .0
}

/// Track the last row start at or before the cursor, including soft wraps
/// where a wide grapheme moves to the next row with a cell left over.
fn wrap_at(
    s: &str,
    columns: usize,
    cursor: usize,
    measure: fn(&str) -> usize,
) -> (Vec<String>, usize, usize) {
    let columns = columns.max(1);
    let mut rows = Vec::new();
    let (mut start, mut used) = (0, 0);
    let (mut row, mut cursor_start) = (0, 0);
    for (at, g) in s.grapheme_indices(true) {
        let newline = g.ends_with('\n');
        let cells = measure(g);
        if newline || (at > start && used + cells > columns) {
            rows.push(s[start..at].to_owned());
            start = if newline { at + g.len() } else { at };
            used = 0;
            if start <= cursor {
                row = rows.len();
                cursor_start = start;
            }
        }
        if !newline {
            used += cells;
        }
    }
    rows.push(s[start..].to_owned());
    let column = width(&s[cursor_start..cursor]);
    if column >= columns {
        row += 1;
        if row == rows.len() {
            rows.push(String::new());
        }
        return (rows, row, 0);
    }
    (rows, row, column)
}

#[derive(Default)]
pub(crate) struct Editor {
    text: String,
    /// Byte offset at a grapheme boundary in the original input.
    at: usize,
}

impl Editor {
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.at = 0;
    }

    pub fn set(&mut self, s: &str) {
        self.clear();
        self.insert(s);
    }

    pub fn insert(&mut self, s: &str) {
        self.replace(self.at..self.at, s);
    }

    fn replace(&mut self, range: Range<usize>, s: &str) {
        self.at = range.start + s.len();
        self.text.replace_range(range, s);
        // An edit can join neighbors. Re-read the last grapheme with its new suffix.
        if self.at > 0 && self.at < self.text.len() {
            self.left();
            self.right();
        }
    }

    pub fn left(&mut self) {
        self.at = self.text[..self.at]
            .grapheme_indices(true)
            .next_back()
            .map_or(0, |(i, _)| i);
    }

    pub fn right(&mut self) {
        self.at += self.text[self.at..]
            .graphemes(true)
            .next()
            .map_or(0, str::len);
    }

    pub fn home(&mut self) {
        self.at = self.text[..self.at].rfind('\n').map_or(0, |i| i + 1);
    }

    pub fn end(&mut self) {
        self.at += self.text[self.at..]
            .grapheme_indices(true)
            .find(|(_, g)| g.ends_with('\n'))
            .map_or(self.text.len() - self.at, |(i, _)| i);
    }

    pub fn backspace(&mut self) {
        let end = self.at;
        self.left();
        self.replace(self.at..end, "");
    }

    pub fn delete(&mut self) {
        let start = self.at;
        self.right();
        self.replace(start..self.at, "");
    }

    pub fn layout(&self, width: usize) -> (Vec<String>, usize, usize) {
        let mut shown = printable(&self.text[..self.at]);
        let cursor = shown.len();
        shown.push_str(&printable(&self.text[self.at..]));
        wrap_at(&shown, width, cursor, self::width)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wraps_by_cells_without_losing_spaces_blank_lines_or_graphemes() {
        assert_eq!(width("\u{d55c}e\u{301}👩🏽‍💻"), 5);
        assert_eq!(
            wrap(" \u{d55c}\u{ae00} \n\ne\u{301}👩🏽‍💻\n", 3),
            [" \u{d55c}", "\u{ae00} ", "", "e\u{301}👩🏽‍💻", ""]
        );
        assert_eq!(wrap("a👩🏽‍💻\u{d55c}b", 1), ["a", "👩🏽‍💻", "\u{d55c}", "b"]);
        assert_eq!(wrap("", 0), [""]);
    }

    #[test]
    fn escapes_terminal_and_direction_controls_but_keeps_line_feeds() {
        assert_eq!(
            printable("a\r\t\x1b[2K\x07\u{9b}\n👩‍💻"),
            "a\\r\\t\\u{1b}[2K\\u{7}\\u{9b}\n👩‍💻"
        );
        for mark in [
            '\u{61c}', '\u{200e}', '\u{200f}', '\u{2028}', '\u{2029}', '\u{202a}', '\u{202e}',
            '\u{2066}', '\u{2069}', '\u{206f}',
        ] {
            assert_eq!(
                printable(&mark.to_string()),
                mark.escape_unicode().to_string()
            );
        }
    }

    #[test]
    fn editing_moves_and_deletes_whole_graphemes() {
        let mut editor = Editor::default();
        editor.insert("\u{d55c}e\u{301}👩🏽‍💻!");
        editor.left();
        editor.backspace();
        assert_eq!(editor.text(), "\u{d55c}e\u{301}!");
        editor.home();
        editor.right();
        editor.delete();
        assert_eq!(editor.text(), "\u{d55c}!");
        editor.clear();
        editor.backspace();
        editor.delete();
        assert_eq!(editor.layout(2), (vec![String::new()], 0, 0));
    }

    #[test]
    fn edits_that_join_neighbors_leave_the_cursor_after_the_grapheme() {
        let mut editor = Editor::default();
        editor.insert("👩💻");
        editor.left();
        editor.insert("\u{200d}");
        editor.backspace();
        assert_eq!(editor.text(), "");
        editor.insert("e\n\u{301}!");
        editor.home();
        editor.backspace();
        editor.insert("?");
        assert_eq!(editor.text(), "e\u{301}?!");
    }

    #[test]
    fn home_and_end_use_pasted_lines_even_when_wrapped() {
        let mut editor = Editor::default();
        editor.insert("a\n\u{d55c}\u{ae00}\nb");
        editor.home();
        editor.left();
        editor.home();
        editor.insert(">");
        editor.end();
        assert_eq!(
            editor.layout(3),
            (
                vec![
                    "a".into(),
                    ">\u{d55c}".into(),
                    "\u{ae00}".into(),
                    "b".into()
                ],
                2,
                2
            )
        );
        editor.delete();
        assert_eq!(editor.text(), "a\n>\u{d55c}\u{ae00}b");
    }

    #[test]
    fn cursor_tracks_soft_wraps_full_rows_and_narrow_screens() {
        let mut editor = Editor::default();
        editor.insert("ab\u{d55c}");
        assert_eq!(
            editor.layout(2),
            (vec!["ab".into(), "\u{d55c}".into(), "".into()], 2, 0)
        );
        editor.left();
        assert_eq!(
            editor.layout(3),
            (vec!["ab".into(), "\u{d55c}".into()], 1, 0)
        );
        editor.right();
        for columns in 1..=5 {
            let (rows, row, column) = editor.layout(columns);
            assert!(row < rows.len() && column < columns);
        }
    }

    #[test]
    fn cursor_counts_visible_escapes_while_input_stays_intact() {
        let mut editor = Editor::default();
        editor.insert("\x1b\u{d55c}\n");
        editor.left();
        editor.left();
        assert_eq!(
            editor.layout(4),
            (vec!["\\u{1".into(), "b}\u{d55c}".into(), "".into()], 1, 2)
        );
        assert_eq!(editor.text(), "\x1b\u{d55c}\n");
    }

    #[test]
    fn hangul_in_every_form_moves_and_deletes_by_whole_syllable() {
        // Composed, decomposed as macOS file names are, and unfinished jamo.
        for syllable in ["\u{d55c}", "\u{1112}\u{1161}\u{11ab}", "\u{314e}"] {
            assert_eq!(width(syllable), 2, "{syllable:?}");
            let mut editor = Editor::default();
            editor.insert(&format!("a{syllable}{syllable}b"));
            assert_eq!(editor.layout(80).2, 6);
            assert_eq!(
                editor.layout(4),
                (vec![format!("a{syllable}"), format!("{syllable}b")], 1, 3)
            );
            editor.left();
            assert_eq!(editor.layout(80).2, 5);
            editor.left();
            assert_eq!(editor.layout(80).2, 3);
            editor.delete();
            editor.backspace();
            assert_eq!(editor.text(), "ab");
        }
    }
}
