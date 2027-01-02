// SPDX-License-Identifier: AGPL-3.0-only
//! Text that the mouse marked. It is held by where it stands in an entry of the
//! conversation and never by a row of the screen, so nothing that arrives, scrolls
//! or wraps anew moves it to other words.
use crate::{editor::width, style::Line};
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;

/// What the rows of an entry say without the breaks and the margins that only the
/// layout added.
pub fn plain(rows: &[Line]) -> String {
    let mut text = String::new();
    for (n, row) in rows.iter().enumerate() {
        text.push_str(row.words());
        if n + 1 < rows.len() {
            match row.soft {
                Some(spaces) => text.extend(std::iter::repeat_n(' ', spaces)),
                None => text.push('\n'),
            }
        }
    }
    text
}

/// Where the words of row `at` start in [`plain`].
pub fn start(rows: &[Line], at: usize) -> usize {
    rows[..at]
        .iter()
        .map(|row| row.words().len() + row.soft.unwrap_or(1))
        .sum()
}

/// The letters of a text, with digits, emoji and every other sign that Markdown
/// gives no meaning. Its layout keeps them all, while the marks, spaces and breaks
/// come and go.
fn letters(text: &str) -> impl Iterator<Item = (usize, char)> {
    text.char_indices()
        .filter(|(_, c)| !c.is_whitespace() && !c.is_ascii_punctuation())
}

/// The row of `after` that starts with the same words as row `at` of `before`. Blank
/// rows in front of it count as far as `after` has them too.
pub fn same_row(before: &[Line], after: &[Line], at: usize) -> usize {
    let sums = |rows: &[Line]| {
        let mut sum = 0;
        let mut counts = vec![0];
        counts.extend(rows.iter().map(|row| {
            sum += letters(row.words()).count();
            sum
        }));
        counts
    };
    let (old, new) = (sums(before), sums(after));
    let count = old[at];
    let blank = at - old.partition_point(|n| *n < count);
    let first = new.partition_point(|n| *n < count);
    let counted = match new.get(first) {
        Some(here) => (first + blank).min(new.partition_point(|n| n <= here) - 1),
        None => new.len() - 1,
    };
    // A link that is its own label loses one of the two, so the count can be off.
    // The same words close to that place are the better witness.
    let words = |row: &Line| letters(row.words()).map(|(_, c)| c).collect::<String>();
    let Some(row) = (0..at).rev().find(|n| !words(&before[*n]).is_empty()) else {
        return counted;
    };
    let wanted = words(&before[row]);
    let same = (0..after.len()).filter(|n| words(&after[*n]) == wanted);
    let Some(found) = same.min_by_key(|n| (n + 1).abs_diff(counted)) else {
        return counted;
    };
    let blanks = after[found + 1..]
        .iter()
        .take_while(|row| words(row).is_empty());
    found + 1 + blanks.count().min(at - row - 1)
}

/// One character of an entry, or the end of one of its rows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    pub block: u64,
    /// Its bytes in [`plain`].
    pub at: Range<usize>,
    /// How many letters stand before it, and whether it is one.
    before: usize,
    letter: bool,
}

impl Place {
    fn new(block: u64, text: &str, at: Range<usize>) -> Self {
        Self {
            block,
            before: letters(&text[..at.start]).count(),
            letter: letters(&text[at.clone()]).next().is_some(),
            at,
        }
    }

    /// The character in cell `x` of row `row`, or the end of the row past its text.
    pub fn hit(block: u64, rows: &[Line], row: usize, x: usize) -> Self {
        let line = &rows[row];
        let first = start(rows, row);
        let mut cell = width(line.lead());
        let mut at = first..first;
        for g in line.words().graphemes(true) {
            cell += width(g);
            at = at.end..at.end + g.len();
            if x < cell {
                return Self::new(block, &plain(rows), at);
            }
        }
        Self::new(block, &plain(rows), at.end..at.end)
    }

    /// Find the same character again after the text around it changed its form.
    fn settle(&mut self, text: &str) {
        let same = text
            .get(..self.at.start)
            .is_some_and(|head| letters(head).count() == self.before)
            && text
                .get(self.at.clone())
                .is_some_and(|own| letters(own).next().is_some() == self.letter);
        if same {
            return;
        }
        let found = letters(text).nth(self.before).map(|(at, _)| at);
        let start = found.unwrap_or(text.len());
        let whole = text[start..].graphemes(true).next().map_or(0, str::len);
        self.at = start..start + if self.letter { whole } else { 0 };
    }
}

#[derive(Debug)]
pub struct Selection {
    anchor: Place,
    /// `None` until the pointer has left the character it pressed.
    head: Option<Place>,
    /// The letters between both, to notice when the text became another one.
    marked: String,
}

/// An entry of the conversation, by its identity and rows.
pub type Entry<'a> = (u64, &'a [Line]);

impl Selection {
    pub fn at(anchor: Place) -> Self {
        Self {
            anchor,
            head: None,
            marked: String::new(),
        }
    }

    pub fn is_open(&self) -> bool {
        self.head.is_some()
    }

    /// The entries that hold its two ends.
    pub fn ends(&self) -> Option<(u64, u64)> {
        Some((self.anchor.block, self.head.as_ref()?.block))
    }

    pub fn extend(&mut self, head: Place, entries: &[Entry]) {
        if self.head.is_none() && head == self.anchor {
            return;
        }
        self.head = Some(head);
        self.marked = self.letters(entries);
    }

    /// The selected part of each entry, in reading order.
    pub fn parts(&self, entries: &[Entry]) -> Vec<(u64, Range<usize>)> {
        let Some(head) = &self.head else {
            return vec![];
        };
        let index = |place: &Place| entries.iter().position(|(id, _)| *id == place.block);
        let (Some(a), Some(b)) = (index(&self.anchor), index(head)) else {
            return vec![];
        };
        let (first, last) = if (a, self.anchor.at.start) <= (b, head.at.start) {
            ((a, &self.anchor), (b, head))
        } else {
            ((b, head), (a, &self.anchor))
        };
        let part = |n: usize| {
            let (id, rows) = entries[n];
            let from = if n == first.0 { first.1.at.start } else { 0 };
            let to = if n == last.0 {
                last.1.at.end
            } else {
                plain(rows).len()
            };
            (id, from..to)
        };
        (first.0..=last.0).map(part).collect()
    }

    pub fn text(&self, entries: &[Entry]) -> String {
        let of = |(id, range): (u64, Range<usize>)| {
            let rows = entries.iter().find(|(own, _)| *own == id)?.1;
            plain(rows).get(range).map(str::to_owned)
        };
        let parts = self.parts(entries).into_iter().filter_map(of);
        parts.collect::<Vec<_>>().join("\n")
    }

    fn letters(&self, entries: &[Entry]) -> String {
        letters(&self.text(entries)).map(|(_, c)| c).collect()
    }

    /// Keep hold of the same words, for example once an answer that was streamed as
    /// it came is laid out. `false` if they are gone.
    pub fn settle(&mut self, entries: &[Entry]) -> bool {
        for place in std::iter::once(&mut self.anchor).chain(&mut self.head) {
            let Some((_, rows)) = entries.iter().find(|(id, _)| *id == place.block) else {
                return false;
            };
            place.settle(&plain(rows));
        }
        self.letters(entries) == self.marked
    }
}
