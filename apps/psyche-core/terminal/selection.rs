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
    /// How many letters stand before it.
    before: usize,
    /// What it is, and how often that came since the last letter.
    own: String,
    nth: usize,
}

impl Place {
    fn new(block: u64, text: &str, at: Range<usize>) -> Self {
        let own = text[at.clone()].to_owned();
        let head = &text[..at.start];
        let since = letters(head).last().map_or(0, |(at, c)| at + c.len_utf8());
        Self {
            block,
            before: letters(head).count(),
            nth: head[since..].graphemes(true).filter(|g| *g == own).count(),
            own,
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

    /// Whether it is still where it was.
    fn stands(&self, text: &str) -> bool {
        text.get(self.at.clone()) == Some(&*self.own)
            && letters(&text[..self.at.start]).count() == self.before
    }

    /// Find it again behind as many letters, after the text changed its form.
    fn settle(&mut self, text: &str) {
        let mut all = letters(text);
        let from = match self.before.checked_sub(1) {
            Some(last) => all.nth(last).map(|(at, c)| at + c.len_utf8()),
            None => Some(0),
        };
        let from = from.unwrap_or(text.len());
        let next = all.next().map_or(text.len(), |(at, _)| at);
        let gap = &text[from..next];
        if letters(&self.own).next().is_some() {
            let size = text[next..].graphemes(true).next().map_or(0, str::len);
            self.at = next..next + size;
        } else if self.own.is_empty() {
            // The end of a row, with the signs that close it.
            let row = gap.split('\n').next().unwrap_or(gap).trim_end();
            self.at = from + row.len()..from + row.len();
        } else {
            // Marks of the layout around it may have gone.
            let same = gap.grapheme_indices(true).filter(|(_, g)| *g == self.own);
            let at = same.take(self.nth + 1).last().map(|(at, _)| from + at);
            self.at = at.map_or(next..next, |at| at..at + self.own.len());
        }
    }
}

/// How many letters on each side tell the same words apart.
const AROUND: usize = 32;

/// The letters selected in one entry, and those next to them.
#[derive(Debug)]
struct Words {
    /// How many letters of the entry stand before them.
    index: usize,
    chosen: Vec<char>,
    before: Vec<char>,
    after: Vec<char>,
}

impl Words {
    fn new(text: &str, part: Range<usize>) -> Self {
        let of = |text: &str| letters(text).map(|(_, c)| c).collect::<Vec<_>>();
        let (before, after) = (of(&text[..part.start]), of(&text[part.end..]));
        Self {
            index: before.len(),
            chosen: of(&text[part]),
            before: before[before.len().saturating_sub(AROUND)..].to_vec(),
            after: after[..after.len().min(AROUND)].to_vec(),
        }
    }

    /// How many letters stand before the same words now: where their neighbors
    /// agree best, and closest to the old place among those.
    fn find(&self, text: &str) -> Option<usize> {
        let all: Vec<_> = letters(text).map(|(_, c)| c).collect();
        let size = self.chosen.len();
        let agree = |at: usize| {
            let before = all[..at].iter().rev().zip(self.before.iter().rev());
            let after = all[at + size..].iter().zip(&self.after);
            before.take_while(|(a, b)| a == b).count() + after.take_while(|(a, b)| a == b).count()
        };
        (0..=all.len().checked_sub(size)?)
            .filter(|at| all[*at..at + size] == self.chosen)
            .max_by_key(|at| (agree(*at), std::cmp::Reverse(at.abs_diff(self.index))))
    }
}

#[derive(Debug)]
pub struct Selection {
    anchor: Place,
    /// `None` until the pointer has left the character it pressed.
    head: Option<Place>,
    /// The letters between both, to notice when the text became another one.
    marked: String,
    /// It holds more than blanks.
    solid: bool,
    /// What is selected in the first and the last entry.
    ends: Vec<Words>,
}

/// An entry of the conversation, by its identity and rows.
pub type Entry<'a> = (u64, &'a [Line]);

impl Selection {
    pub fn at(anchor: Place) -> Self {
        Self {
            anchor,
            head: None,
            marked: String::new(),
            solid: false,
            ends: Vec::new(),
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
        self.solid = !self.text(entries).trim().is_empty();
        let parts = self.parts(entries);
        let ends = [parts.first(), parts.last()].into_iter().flatten();
        let words = |(id, part): &(u64, Range<usize>)| {
            let rows = entries.iter().find(|(own, _)| own == id)?.1;
            Some(Words::new(&plain(rows), part.clone()))
        };
        self.ends = ends.filter_map(words).collect();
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
        let text = |id: u64| {
            let rows = entries.iter().find(|(own, _)| *own == id)?.1;
            Some(plain(rows))
        };
        let (Some(top), Some(bottom)) = (
            text(self.anchor.block),
            text(self.head.as_ref().map_or(self.anchor.block, |p| p.block)),
        ) else {
            return false;
        };
        let stand = self.anchor.stands(&top) && self.head.iter().all(|head| head.stands(&bottom));
        if stand && self.letters(entries) == self.marked {
            return true;
        }
        // The layout can drop letters too, as a link that is its own label shows its
        // address once. The words themselves tell how many.
        let index = |id: u64| entries.iter().position(|(own, _)| *own == id);
        let order = |place: &Place| (index(place.block), place.before, place.at.start);
        let forward = (self.head.iter()).all(|head| order(&self.anchor) <= order(head));
        let (first, last) = match &self.ends[..] {
            [first, last] if forward => (Some(first), Some(last)),
            [first, last] => (Some(last), Some(first)),
            _ => (None, None),
        };
        let ends = [
            (Some(&mut self.anchor), first, &top),
            (self.head.as_mut(), last, &bottom),
        ];
        for (place, words, text) in ends {
            let Some(place) = place else { continue };
            if let Some(words) = words {
                let Some(now) = words.find(text) else {
                    return false;
                };
                place.before = (place.before + now).saturating_sub(words.index);
            }
            place.settle(text);
        }
        // From now on they stand here.
        let parts = self.parts(entries);
        let ends = [parts.first(), parts.last()].into_iter().flatten();
        let words = |(id, part): &(u64, Range<usize>)| Some(Words::new(&text(*id)?, part.clone()));
        self.ends = ends.filter_map(words).collect();
        let blank = self.text(entries).trim().is_empty();
        self.letters(entries) == self.marked && !(self.solid && blank)
    }
}
