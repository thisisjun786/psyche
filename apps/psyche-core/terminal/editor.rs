// SPDX-License-Identifier: AGPL-3.0-only

use crate::{
    keys::{Edit, Step},
    style::{Ink, Line},
};
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// What a tab looks like. It stays a tab in the text, so that a copy still has it,
/// and only [`Line::draw`] puts these cells in its place.
pub(crate) const TAB: &str = "    ";

pub(crate) fn width(s: &str) -> usize {
    let tabs = s.matches('\t').count();
    if tabs > 0 {
        return tabs * TAB.len() + s.split('\t').map(width).sum::<usize>();
    }
    static CJK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *CJK.get_or_init(|| std::env::var("PSYCHE_AMBIGUOUS_WIDTH").as_deref() == Ok("2")) {
        s.width_cjk()
    } else {
        s.width()
    }
}

/// Keep line feeds for layout and tabs, which have a width of their own. Show terminal controls, Unicode line separators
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
        if (c.is_control() && !matches!(c, '\n' | '\t')) || formatting {
            out.extend(c.escape_default());
        } else {
            out.push(c);
        }
    }
    out
}

// Apart from a tab, a terminal control is never part of a printable row, even after
// Markdown decoding.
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
    strings(s, wrap_rows(s, columns, width))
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
    let rows = wrap_rows(s, columns, |g| {
        g.chars().map(|c| if c.is_ascii() { 1 } else { 2 }).sum()
    });
    strings(s, rows)
}

fn strings(s: &str, rows: Vec<Range<usize>>) -> Vec<String> {
    rows.into_iter().map(|row| s[row].to_owned()).collect()
}

/// The rows of `s`, without the line feeds that end them.
fn wrap_rows(s: &str, columns: usize, measure: fn(&str) -> usize) -> Vec<Range<usize>> {
    let columns = columns.max(1);
    let mut rows = Vec::new();
    let (mut start, mut used) = (0, 0);
    for (at, g) in s.grapheme_indices(true) {
        let newline = g.ends_with('\n');
        let cells = measure(g);
        if newline || (at > start && used + cells > columns) {
            rows.push(start..at);
            start = if newline { at + g.len() } else { at };
            used = 0;
        }
        if !newline {
            used += cells;
        }
    }
    rows.push(start..s.len());
    rows
}

/// A paste with more lines or characters than this is shown as one short mark.
const FOLD_LINES: usize = 10;
const FOLD_CHARS: usize = 1000;

/// Text with the pastes in it that show only as a mark.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Draft {
    /// All of it, also what is folded.
    pub text: String,
    /// Byte ranges in order. None is empty and no cursor stands inside one.
    folds: Vec<Range<usize>>,
}

impl From<&str> for Draft {
    fn from(text: &str) -> Self {
        Self {
            text: text.into(),
            folds: Vec::new(),
        }
    }
}

impl Draft {
    /// Whether it opens with a folded paste. Nobody sees what that starts with,
    /// so it is never read as a command.
    pub fn opens_folded(&self) -> bool {
        self.folds.first().is_some_and(|fold| fold.start == 0)
    }

    /// This text above another one.
    pub fn above(mut self, below: Self) -> Self {
        if !below.text.is_empty() {
            self.text.push('\n');
            let by = self.text.len();
            let folds = below.folds.into_iter();
            self.folds
                .extend(folds.map(|fold| fold.start + by..fold.end + by));
            self.text.push_str(&below.text);
        }
        self
    }

    fn mark(&self, fold: &Range<usize>) -> String {
        match self.text[fold.clone()].lines().count() {
            1 => "[Pasted 1 line]".into(),
            n => format!("[Pasted {n} lines]"),
        }
    }

    /// Where the unit before `at` starts: a whole fold or one grapheme.
    fn before(&self, at: usize) -> usize {
        let fold = self.folds.iter().rev().find(|fold| fold.end <= at);
        if let Some(fold) = fold.filter(|fold| fold.end == at) {
            return fold.start;
        }
        let from = fold.map_or(0, |fold| fold.end);
        let last = self.text[from..at].grapheme_indices(true).next_back();
        last.map_or(from, |(i, _)| from + i)
    }

    /// Where the unit after `at` ends.
    fn after(&self, at: usize) -> usize {
        let fold = self.folds.iter().find(|fold| fold.start >= at);
        if let Some(fold) = fold.filter(|fold| fold.start == at) {
            return fold.end;
        }
        let to = fold.map_or(self.text.len(), |fold| fold.start);
        let next = self.text[at..to].graphemes(true).next();
        at + next.map_or(0, str::len)
    }

    /// What a word is made of. A fold is a word of its own.
    fn kind(&self, unit: Range<usize>) -> Unit {
        if self.folds.contains(&unit) {
            return Unit::Fold;
        }
        match self.text[unit].chars().next() {
            None => Unit::Space,
            Some(c) if c.is_whitespace() => Unit::Space,
            Some(c) if c.is_alphanumeric() || c == '_' => Unit::Word,
            Some(_) => Unit::Mark,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Unit {
    Space,
    Word,
    Mark,
    Fold,
}

/// One change, with what takes it back.
struct Change {
    start: usize,
    /// The bytes that it put in and the text that it took out.
    added: usize,
    removed: String,
    folds: Vec<Range<usize>>,
    at: usize,
    anchor: Option<usize>,
}

#[derive(Default)]
pub(crate) struct Editor {
    draft: Draft,
    /// Byte offset at a grapheme boundary in the original input.
    at: usize,
    /// The other end of the selection.
    anchor: Option<usize>,
    changes: Vec<Change>,
    /// The last change was typing that the next letter can join.
    typing: bool,
    /// The column that Up and Down keep to past shorter rows.
    column: Option<usize>,
}

/// The rows of an editor as they are shown.
pub(crate) struct Layout {
    pub rows: Vec<String>,
    /// The bytes of each row that are selected, and whether its line feed is.
    selected: Vec<(Range<usize>, bool)>,
    /// The place of the cursor.
    pub row: usize,
    pub column: usize,
}

impl Layout {
    /// One row in at most `columns` cells, with the selection in it.
    pub fn line(&self, row: usize, columns: usize) -> Line {
        let text = &self.rows[row];
        let Some((range, feed)) = self.selected.get(row).cloned() else {
            return Line::new(Ink::Text, text);
        };
        let line = Line::new(Ink::Text, &text[..range.start])
            .with(Ink::Selected, &text[range.clone()])
            .with(Ink::Text, &text[range.end..]);
        if feed && line.width() < columns {
            return line.with(Ink::Selected, " ");
        }
        line
    }
}

impl Editor {
    pub fn text(&self) -> &str {
        &self.draft.text
    }

    pub fn draft(&self) -> Draft {
        self.draft.clone()
    }

    /// The text up to the cursor that no paste hides.
    pub fn typed_before(&self) -> &str {
        let folds = self.draft.folds.iter().rev();
        let fold = folds.map(|fold| fold.end).find(|end| *end <= self.at);
        &self.text()[fold.unwrap_or(0)..self.at]
    }

    pub fn before(&self) -> &str {
        &self.text()[..self.at]
    }

    pub fn after(&self) -> &str {
        &self.text()[self.at..]
    }

    pub fn opens_folded(&self) -> bool {
        self.draft.opens_folded()
    }

    /// Start over. Nothing brings the old text back.
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// Start over with other text, the cursor at its end.
    pub fn set(&mut self, draft: impl Into<Draft>) {
        let draft = draft.into();
        *self = Self {
            at: draft.text.len(),
            draft,
            ..Self::default()
        };
    }

    /// Empty the field in a way that can be undone.
    pub fn erase(&mut self) {
        self.replace(0..self.text().len(), "");
    }

    /// Put text where the cursor or the selection is.
    pub fn insert(&mut self, s: &str) {
        let range = self.selection().unwrap_or(self.at..self.at);
        self.replace(range, s);
    }

    /// Like `insert`, but a long text shows only as a mark.
    pub fn paste(&mut self, s: &str) {
        if s.is_empty() {
            return;
        }
        let long = s.lines().count() > FOLD_LINES || s.chars().count() > FOLD_CHARS;
        let start = self.selection().map_or(self.at, |range| range.start);
        self.insert(s);
        if long {
            let fold = start..start + s.len();
            let folds = &mut self.draft.folds;
            let place = folds.partition_point(|other| other.start < start);
            folds.insert(place, fold.clone());
            self.at = fold.end;
        }
    }

    /// Delete what ends at the cursor, `bytes` long.
    pub fn take_back(&mut self, bytes: usize) {
        self.replace(self.at - bytes..self.at, "");
    }

    pub fn selection(&self) -> Option<Range<usize>> {
        let anchor = self.anchor.filter(|anchor| *anchor != self.at)?;
        Some(anchor.min(self.at)..anchor.max(self.at))
    }

    /// Keep the cursor and let go of the selection.
    pub fn deselect(&mut self) {
        self.anchor = None;
    }

    fn replace(&mut self, range: Range<usize>, s: &str) {
        self.typing = false;
        self.column = None;
        if range.is_empty() && s.is_empty() {
            self.anchor = None;
            return;
        }
        let end = range.start + s.len();
        let folds = self.draft.folds.iter();
        // A change covers a fold whole or not at all.
        let folds = folds.filter(|fold| fold.end <= range.start || fold.start >= range.end);
        let folds = folds.map(|fold| match fold.start >= range.end {
            true => fold.start - range.end + end..fold.end - range.end + end,
            false => fold.clone(),
        });
        let folds = folds.collect();
        self.changes.push(Change {
            start: range.start,
            added: s.len(),
            removed: self.draft.text[range.clone()].into(),
            folds: std::mem::replace(&mut self.draft.folds, folds),
            at: self.at,
            anchor: self.anchor.take(),
        });
        self.draft.text.replace_range(range, s);
        self.at = end;
        // An edit can join neighbors. Re-read the last grapheme with its new suffix.
        if self.at > 0 && self.at < self.text().len() {
            self.at = self.draft.after(self.draft.before(self.at));
        }
    }

    fn type_text(&mut self, c: char) {
        let joins = self.typing && self.selection().is_none();
        let before = self.text()[..self.at].chars().next_back();
        let word = c.is_whitespace() || !before.is_some_and(char::is_whitespace);
        self.insert(c.encode_utf8(&mut [0; 4]));
        // A word is undone as a whole.
        if joins
            && word
            && let [.., last, new] = &mut self.changes[..]
            && last.start + last.added == new.start
            && new.removed.is_empty()
        {
            last.added += new.added;
            self.changes.pop();
        }
        self.typing = true;
    }

    fn undo(&mut self) {
        let Some(change) = self.changes.pop() else {
            return;
        };
        let range = change.start..change.start + change.added;
        self.draft.text.replace_range(range, &change.removed);
        self.draft.folds = change.folds;
        (self.at, self.anchor) = (change.at, change.anchor);
        self.typing = false;
        self.column = None;
    }

    /// The place one step away. Up and Down need the width of the field.
    fn target(&self, step: Step, columns: usize) -> usize {
        let (draft, at) = (&self.draft, self.at);
        match step {
            Step::Left => draft.before(at),
            Step::Right => draft.after(at),
            Step::Up | Step::Down => {
                self.vertical(step == Step::Down, columns)
                    .unwrap_or(if step == Step::Up {
                        0
                    } else {
                        draft.text.len()
                    })
            }
            Step::WordLeft | Step::WordRight => {
                let back = step == Step::WordLeft;
                let (mut at, mut word) = (at, None);
                loop {
                    let next = if back {
                        draft.before(at)
                    } else {
                        draft.after(at)
                    };
                    if next == at {
                        return at;
                    }
                    let kind = draft.kind(at.min(next)..at.max(next));
                    match word {
                        None if kind == Unit::Space => (),
                        None => word = Some(kind),
                        Some(word) if word == kind && kind != Unit::Fold => (),
                        Some(_) => return at,
                    }
                    at = next;
                }
            }
            Step::LineStart => {
                let mut at = at;
                while at > 0 {
                    let before = draft.before(at);
                    if self.feeds(before..at) {
                        break;
                    }
                    at = before;
                }
                at
            }
            Step::LineEnd => {
                let mut at = at;
                while at < draft.text.len() {
                    let after = draft.after(at);
                    if self.feeds(at..after) {
                        break;
                    }
                    at = after;
                }
                at
            }
        }
    }

    /// Whether a unit ends the line.
    fn feeds(&self, unit: Range<usize>) -> bool {
        self.draft.kind(unit.clone()) != Unit::Fold && self.text()[unit].ends_with('\n')
    }

    pub fn apply(&mut self, edit: Edit, columns: usize) {
        match edit {
            Edit::Type(c) => self.type_text(c),
            Edit::NewLine => self.insert("\n"),
            Edit::Undo => self.undo(),
            Edit::SelectAll => {
                self.anchor = Some(0);
                self.at = self.text().len();
                self.typing = false;
            }
            Edit::Delete(step) => {
                let range = self.selection().unwrap_or_else(|| {
                    let mut to = self.target(step, columns);
                    // At the edge of a line, the line feed goes.
                    if to == self.at && step == Step::LineStart {
                        to = self.draft.before(to);
                    } else if to == self.at && step == Step::LineEnd {
                        to = self.draft.after(to);
                    }
                    self.at.min(to)..self.at.max(to)
                });
                self.replace(range, "");
            }
            Edit::Move { to, select } => {
                let selection = self.selection().filter(|_| !select);
                let at = match (selection, to) {
                    (Some(range), Step::Left) => range.start,
                    (Some(range), Step::Right) => range.end,
                    _ => self.target(to, columns),
                };
                self.column = match to {
                    Step::Up | Step::Down => self
                        .column
                        .or_else(|| Some(self.place(&self.shown(), columns).1)),
                    _ => None,
                };
                self.anchor = select.then(|| self.anchor.unwrap_or(self.at));
                self.at = at;
                self.typing = false;
            }
        }
    }

    /// Whether the cursor has a row above or below it to go to.
    pub fn moves(&self, down: bool, columns: usize) -> bool {
        self.vertical(down, columns).is_some()
    }

    /// The printable form, and where each unit starts in it and in the text.
    fn shown(&self) -> (String, Vec<(usize, usize)>) {
        let mut text = String::with_capacity(self.text().len());
        let mut units = Vec::new();
        let mut at = 0;
        while at < self.text().len() {
            units.push((text.len(), at));
            let end = self.draft.after(at);
            let unit = at..end;
            if self.draft.folds.contains(&unit) {
                text.push_str(&self.draft.mark(&unit));
            } else {
                text.push_str(&printable(&self.text()[unit]));
            }
            at = end;
        }
        units.push((text.len(), at));
        (text, units)
    }

    /// The shown place of a place in the text.
    fn seen(units: &[(usize, usize)], at: usize) -> usize {
        units[units.partition_point(|(_, raw)| *raw < at)].0
    }

    /// Where the cursor stands on the screen. Past a full row it goes on below it,
    /// on a row that may have no text.
    fn place(
        &self,
        (text, units): &(String, Vec<(usize, usize)>),
        columns: usize,
    ) -> (usize, usize) {
        let cursor = Self::seen(units, self.at);
        let rows = wrap_rows(text, columns, width);
        let row = rows.partition_point(|row| row.start <= cursor) - 1;
        let column = width(&text[rows[row].start..cursor]);
        if column >= columns.max(1) {
            (row + 1, 0)
        } else {
            (row, column)
        }
    }

    fn vertical(&self, down: bool, columns: usize) -> Option<usize> {
        let shown = self.shown();
        let (row, column) = self.place(&shown, columns);
        let (text, units) = shown;
        let rows = wrap_rows(&text, columns, width);
        let to = if down { row + 1 } else { row.checked_sub(1)? };
        let target = rows.get(to)?;
        // The end of a row that only wraps is the start of the next one.
        let wraps = rows
            .get(to + 1)
            .is_some_and(|next| next.start == target.end);
        let wanted = self.column.unwrap_or(column);
        let inside = units
            .iter()
            .filter(|(at, _)| target.contains(at) || (*at == target.end && !wraps));
        let near = inside.take_while(|(at, _)| width(&text[target.start..*at]) <= wanted);
        // A fold can start on an earlier row and go on over this one.
        near.last().map(|(_, raw)| *raw).or_else(|| {
            let (_, raw) = if down {
                units.iter().find(|(at, _)| *at >= target.start)?
            } else {
                units.iter().rfind(|(at, _)| *at <= target.start)?
            };
            Some(*raw)
        })
    }

    pub fn layout(&self, columns: usize) -> Layout {
        let columns = columns.max(1);
        let shown = self.shown();
        let (row, column) = self.place(&shown, columns);
        let (text, units) = shown;
        let ranges = wrap_rows(&text, columns, width);
        let selected = self.selection().map_or_else(Vec::new, |range| {
            let (from, to) = (
                Self::seen(&units, range.start),
                Self::seen(&units, range.end),
            );
            let rows = ranges.iter().map(|row| {
                let (start, end) = (from.clamp(row.start, row.end), to.clamp(row.start, row.end));
                let feed = from <= row.end && to > row.end && text[row.end..].starts_with('\n');
                (start - row.start..end - row.start, feed)
            });
            rows.collect()
        });
        let mut rows: Vec<_> = ranges.into_iter().map(|row| text[row].to_owned()).collect();
        if row == rows.len() {
            rows.push(String::new());
        }
        Layout {
            rows,
            selected,
            row,
            column,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The rows with the place of the cursor.
    fn layout(editor: &Editor, columns: usize) -> (Vec<String>, usize, usize) {
        let layout = editor.layout(columns);
        (layout.rows, layout.row, layout.column)
    }

    fn go(editor: &mut Editor, to: Step) {
        editor.apply(Edit::Move { to, select: false }, 80);
    }

    fn mark(editor: &mut Editor, to: Step) {
        editor.apply(Edit::Move { to, select: true }, 80);
    }

    fn cut(editor: &mut Editor, step: Step) {
        editor.apply(Edit::Delete(step), 80);
    }

    fn types(editor: &mut Editor, text: &str) {
        for c in text.chars() {
            editor.apply(Edit::Type(c), 80);
        }
    }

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
    fn a_tab_has_a_width_and_wraps_like_any_other_character() {
        assert_eq!(width("\ta\t"), 9);
        assert_eq!(wrap("\t\tab", 9), ["\t\ta", "b"]);
        assert_eq!(clip("\tab", 5), "\ta");
        let mut editor = Editor::default();
        editor.insert("\tab");
        assert_eq!(layout(&editor, 20), (vec!["\tab".into()], 0, 6));
    }

    #[test]
    fn escapes_terminal_and_direction_controls_but_keeps_line_feeds_and_tabs() {
        assert_eq!(
            printable("a\r\t\x1b[2K\x07\u{9b}\n👩‍💻"),
            "a\\r\t\\u{1b}[2K\\u{7}\\u{9b}\n👩‍💻"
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
        go(&mut editor, Step::Left);
        cut(&mut editor, Step::Left);
        assert_eq!(editor.text(), "\u{d55c}e\u{301}!");
        go(&mut editor, Step::LineStart);
        go(&mut editor, Step::Right);
        cut(&mut editor, Step::Right);
        assert_eq!(editor.text(), "\u{d55c}!");
        editor.clear();
        cut(&mut editor, Step::Left);
        cut(&mut editor, Step::Right);
        assert_eq!(layout(&editor, 2), (vec![String::new()], 0, 0));
    }

    #[test]
    fn edits_that_join_neighbors_leave_the_cursor_after_the_grapheme() {
        let mut editor = Editor::default();
        editor.insert("👩💻");
        go(&mut editor, Step::Left);
        editor.insert("\u{200d}");
        cut(&mut editor, Step::Left);
        assert_eq!(editor.text(), "");
        editor.insert("e\n\u{301}!");
        go(&mut editor, Step::LineStart);
        cut(&mut editor, Step::Left);
        editor.insert("?");
        assert_eq!(editor.text(), "e\u{301}?!");
    }

    #[test]
    fn home_and_end_use_pasted_lines_even_when_wrapped() {
        let mut editor = Editor::default();
        editor.insert("a\n\u{d55c}\u{ae00}\nb");
        go(&mut editor, Step::LineStart);
        go(&mut editor, Step::Left);
        go(&mut editor, Step::LineStart);
        editor.insert(">");
        go(&mut editor, Step::LineEnd);
        assert_eq!(
            layout(&editor, 3),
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
        cut(&mut editor, Step::Right);
        assert_eq!(editor.text(), "a\n>\u{d55c}\u{ae00}b");
    }

    #[test]
    fn cursor_tracks_soft_wraps_full_rows_and_narrow_screens() {
        let mut editor = Editor::default();
        editor.insert("ab\u{d55c}");
        assert_eq!(
            layout(&editor, 2),
            (vec!["ab".into(), "\u{d55c}".into(), "".into()], 2, 0)
        );
        go(&mut editor, Step::Left);
        assert_eq!(
            layout(&editor, 3),
            (vec!["ab".into(), "\u{d55c}".into()], 1, 0)
        );
        go(&mut editor, Step::Right);
        for columns in 1..=5 {
            let (rows, row, column) = layout(&editor, columns);
            assert!(row < rows.len() && column < columns);
        }
    }

    #[test]
    fn cursor_counts_visible_escapes_while_input_stays_intact() {
        let mut editor = Editor::default();
        editor.insert("\x1b\u{d55c}\n");
        go(&mut editor, Step::Left);
        go(&mut editor, Step::Left);
        assert_eq!(
            layout(&editor, 4),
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
            assert_eq!(layout(&editor, 80).2, 6);
            assert_eq!(
                layout(&editor, 4),
                (vec![format!("a{syllable}"), format!("{syllable}b")], 1, 3)
            );
            go(&mut editor, Step::Left);
            assert_eq!(layout(&editor, 80).2, 5);
            go(&mut editor, Step::Left);
            assert_eq!(layout(&editor, 80).2, 3);
            cut(&mut editor, Step::Right);
            cut(&mut editor, Step::Left);
            assert_eq!(editor.text(), "ab");
        }
    }

    #[test]
    fn words_of_hangul_emoji_and_marks_move_and_delete_whole() {
        let mut editor = Editor::default();
        let text = "\u{1112}\u{1161}\u{11ab}\u{ae00} 👩🏽‍💻 foo.bar_1  \n끝";
        editor.set(text);
        for left in ["foo.bar_1  \n", "foo.", "foo", "", "👩🏽‍💻 foo", "x"] {
            go(&mut editor, Step::WordLeft);
            let before = &text[..editor.at];
            match left {
                "foo.bar_1  \n" => assert!(before.ends_with(left)),
                "foo." | "foo" => assert!(before.ends_with(left)),
                "" => assert!(before.ends_with("💻 ")),
                "👩🏽‍💻 foo" => assert!(before.ends_with("\u{ae00} ")),
                _ => assert_eq!(before, ""),
            }
        }
        go(&mut editor, Step::WordRight);
        assert_eq!(&text[editor.at..editor.at + 1], " ");
        cut(&mut editor, Step::WordRight);
        assert!(editor.text().contains("\u{ae00} foo.bar_1"));
        cut(&mut editor, Step::WordLeft);
        assert!(editor.text().starts_with(" foo"));
        editor.set("가나 다라");
        cut(&mut editor, Step::WordLeft);
        assert_eq!(editor.text(), "가나 ");
        cut(&mut editor, Step::WordLeft);
        assert_eq!(editor.text(), "");
    }

    #[test]
    fn a_line_goes_up_to_its_edge_and_then_its_line_feed() {
        let mut editor = Editor::default();
        editor.set("하나\n둘 셋\n넷");
        go(&mut editor, Step::LineStart);
        go(&mut editor, Step::Left);
        cut(&mut editor, Step::LineStart);
        assert_eq!(editor.text(), "하나\n\n넷");
        cut(&mut editor, Step::LineStart);
        assert_eq!(editor.text(), "하나\n넷");
        go(&mut editor, Step::LineStart);
        cut(&mut editor, Step::LineEnd);
        assert_eq!(editor.text(), "\n넷");
        cut(&mut editor, Step::LineEnd);
        assert_eq!(editor.text(), "넷");
        cut(&mut editor, Step::LineStart);
        assert_eq!(editor.text(), "넷");
    }

    #[test]
    fn a_selection_is_replaced_deleted_and_shown_by_whole_cells() {
        let mut editor = Editor::default();
        editor.set("가 나👩🏽‍💻\n\n다");
        mark(&mut editor, Step::Up);
        mark(&mut editor, Step::Up);
        mark(&mut editor, Step::WordRight);
        assert_eq!(&editor.text()[editor.selection().unwrap()], "👩🏽‍💻\n\n다");
        let layout = editor.layout(20);
        let selected = |row: usize| {
            let line = layout.line(row, 20);
            (line.text().to_owned(), line.selected())
        };
        assert_eq!(selected(0), ("가 나👩🏽‍💻 ".into(), "👩🏽‍💻 ".into()));
        assert_eq!(selected(1), (" ".into(), " ".into()));
        assert_eq!(selected(2), ("다".into(), "다".into()));
        types(&mut editor, "라");
        assert_eq!(editor.text(), "가 나라");
        mark(&mut editor, Step::LineStart);
        // Without Shift an arrow goes to that end of the selection.
        go(&mut editor, Step::Right);
        assert_eq!((editor.at, editor.selection()), (editor.text().len(), None));
        mark(&mut editor, Step::WordLeft);
        cut(&mut editor, Step::Right);
        assert_eq!(editor.text(), "가 ");
        editor.apply(Edit::SelectAll, 80);
        editor.paste("다");
        assert_eq!(editor.text(), "다");
        editor.apply(Edit::SelectAll, 80);
        editor.paste("");
        cut(&mut editor, Step::Left);
        assert_eq!(editor.text(), "");
    }

    #[test]
    fn undo_goes_back_word_by_word_with_the_cursor_and_the_selection() {
        let mut editor = Editor::default();
        types(&mut editor, "가나 다라 e\u{301}");
        let undone = |editor: &mut Editor| {
            editor.apply(Edit::Undo, 80);
            editor.text().to_owned()
        };
        assert_eq!(undone(&mut editor), "가나 다라 ");
        assert_eq!(undone(&mut editor), "가나 ");
        types(&mut editor, "x");
        go(&mut editor, Step::Left);
        types(&mut editor, "y");
        editor.apply(Edit::SelectAll, 80);
        types(&mut editor, "z");
        assert_eq!(editor.text(), "z");
        assert_eq!(undone(&mut editor), "가나 yx");
        assert_eq!(editor.selection(), Some(0..editor.text().len()));
        assert_eq!(undone(&mut editor), "가나 x");
        for _ in 0..3 {
            undone(&mut editor);
        }
        assert_eq!(editor.text(), "");
        types(&mut editor, "back");
        editor.erase();
        assert_eq!(undone(&mut editor), "back");
    }

    #[test]
    fn up_and_down_keep_their_column_over_wide_and_short_rows() {
        let mut editor = Editor::default();
        editor.set("가나다라\nab\n\nabcdefgh");
        go(&mut editor, Step::Left);
        let mut places = Vec::new();
        for to in [
            Step::Up,
            Step::Up,
            Step::Up,
            Step::Down,
            Step::Down,
            Step::Down,
        ] {
            go(&mut editor, to);
            let (_, row, column) = layout(&editor, 80);
            places.push((row, column));
        }
        assert_eq!(places, [(2, 0), (1, 2), (0, 6), (1, 2), (2, 0), (3, 7)]);
        assert!(editor.moves(false, 80) && !editor.moves(true, 80));
        // So does the empty row that the cursor takes after a full one.
        editor.set("abcd");
        assert_eq!(layout(&editor, 4).1, 1);
        assert!(editor.moves(false, 4) && !editor.moves(true, 4));
        editor.set("ab\n가나");
        for row in [1, 0] {
            editor.apply(
                Edit::Move {
                    to: Step::Up,
                    select: false,
                },
                4,
            );
            assert_eq!((layout(&editor, 4).1, layout(&editor, 4).2), (row, 0));
        }
        // Rows that only wrap count as rows.
        editor.set("abcdef");
        assert!(editor.moves(false, 4) && !editor.moves(false, 80));
        editor.apply(
            Edit::Move {
                to: Step::Up,
                select: false,
            },
            4,
        );
        assert_eq!(layout(&editor, 4).1, 0);
        editor.apply(
            Edit::Move {
                to: Step::Down,
                select: false,
            },
            4,
        );
        assert_eq!(layout(&editor, 4).1, 1);
    }

    #[test]
    fn a_long_paste_is_one_mark_that_stands_for_all_of_its_text() {
        let lines = |n: usize| "줄\n".repeat(n);
        let mut editor = Editor::default();
        for (text, folds) in [
            (lines(10), false),
            (lines(11), true),
            ("가".repeat(1000), false),
            ("가".repeat(1001), true),
        ] {
            editor.clear();
            editor.paste(&text);
            assert_eq!(editor.text(), text);
            assert_eq!(
                editor.draft.folds.len(),
                usize::from(folds),
                "{}",
                text.len()
            );
        }
        assert_eq!(layout(&editor, 80).0, ["[Pasted 1 line]"]);
        editor.clear();
        types(&mut editor, "See  now");
        for _ in 0..4 {
            go(&mut editor, Step::Left);
        }
        let log = lines(12);
        editor.paste(&log);
        assert_eq!(
            layout(&editor, 80),
            (vec!["See [Pasted 12 lines] now".into()], 0, 21)
        );
        assert_eq!(editor.text(), format!("See {log} now"));
        assert!(editor.typed_before().is_empty() && !editor.draft().opens_folded());
        // It moves, is selected and deleted in one piece, and comes back whole.
        go(&mut editor, Step::Left);
        assert_eq!(layout(&editor, 80).2, 4);
        go(&mut editor, Step::WordRight);
        assert_eq!(layout(&editor, 80).2, 21);
        types(&mut editor, "!");
        cut(&mut editor, Step::Left);
        cut(&mut editor, Step::Left);
        assert_eq!(editor.text(), "See  now");
        for _ in 0..3 {
            editor.apply(Edit::Undo, 80);
        }
        assert_eq!(editor.text(), format!("See {log} now"));
        go(&mut editor, Step::LineStart);
        cut(&mut editor, Step::WordRight);
        cut(&mut editor, Step::Right);
        assert!(editor.draft().opens_folded());
        assert_eq!(layout(&editor, 80).0, ["[Pasted 12 lines] now"]);
        // A mark wider than the field wraps, and the arrows still get past it.
        for columns in 1..30 {
            for to in [Step::Down, Step::Up] {
                for _ in 0..40 {
                    editor.apply(Edit::Move { to, select: false }, columns);
                }
                let end = if to == Step::Up {
                    0
                } else {
                    editor.text().len()
                };
                assert_eq!(editor.at, end, "{columns}");
            }
        }
    }
}
