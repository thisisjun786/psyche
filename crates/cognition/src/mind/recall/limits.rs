// SPDX-License-Identifier: AGPL-3.0-only
//! How one note divides its space, and how a long original is shortened.
use super::wording;
use crate::mind::{claim::Quote, idle::chat};
use std::{collections::BTreeSet, ops::Range};

/// Shares of one note, in Unicode scalars. [`super::Query::chars`] bounds the
/// whole note, including everything counted here. A host with little context
/// can lower any of these. Zero in a zoom field switches the zoom off.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Long originals that may use `full_chars`, best match first. Later ones
    /// get a preview, so an essay cannot take the space of short statements.
    pub full_items: usize,
    pub full_chars: usize,
    /// For lines that the host confirmed as the person's own words.
    pub person_chars: usize,
    pub preview_chars: usize,
    /// Conversations of the best matches that are shown with the turns around them.
    pub zoom_sessions: usize,
    /// Turns before and after each match.
    pub zoom_around: usize,
    /// Never more than three eighths of the note.
    pub zoom_chars: usize,
    /// Entries of the whole note. `None` leaves only its size as the limit,
    /// except that a live note follows the breadth of the question.
    pub items: Option<usize>,
    /// For each of the agent's replies, except the one a question asks about.
    /// `None` gives them the shares above, except in a live note.
    pub reply_chars: Option<usize>,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            full_items: 3,
            full_chars: 3_000,
            person_chars: 1_500,
            preview_chars: 600,
            zoom_sessions: 5,
            zoom_around: 2,
            zoom_chars: 12_000,
            items: None,
            reply_chars: None,
        }
    }
}

/// Entries of a live note for a question about many things or a period.
const WIDE: usize = 24;
/// Entries of a live note for the shortest question, and for each of its parts.
const NARROW: usize = 8;
const EACH: usize = 2;
/// Entries of a live note for small talk, and how long each may be.
const LIGHT: usize = 3;
const LIGHT_CHARS: usize = 300;
/// What one of the agent's own replies may take of a live note.
const REPLY: usize = 400;

impl Limits {
    /// The limits of a note that a message brings along unasked. A short message
    /// matches dozens of lines by one word, and each long reply among them would
    /// cost more than all the rest. What the host set stays. `names` are those of the
    /// participants, the agent first.
    pub(in crate::mind) fn live(mut self, question: &str, names: &[&str], period: bool) -> Self {
        if chat(question, names) {
            self.items.get_or_insert(LIGHT);
            self.reply_chars.get_or_insert(LIGHT_CHARS);
            self.full_chars = self.full_chars.min(LIGHT_CHARS);
            self.person_chars = self.person_chars.min(LIGHT_CHARS);
            self.preview_chars = self.preview_chars.min(LIGHT_CHARS);
            self.zoom_sessions = 0;
            return self;
        }
        let agent = names.first().copied().unwrap_or_default();
        let wide = period || wording::gathers(question, agent);
        let parts = wording::subjects(question).len();
        self.items.get_or_insert(if wide {
            WIDE
        } else {
            WIDE.min(NARROW + EACH * parts)
        });
        self.reply_chars.get_or_insert(REPLY);
        self
    }

    pub(super) fn zooms(&self) -> bool {
        self.zoom_sessions > 0 && self.zoom_around > 0 && self.zoom_chars > 0
    }

    /// The context's part of a note of this size.
    pub(super) fn zoom_share(&self, chars: usize) -> usize {
        self.zoom_chars.min(chars / 8 * 3)
    }
}

/// Stands for words left out of an original.
pub(super) const CUT: &str = "[…]";
/// Joins what is left of an original after its visible ranges are removed.
pub(super) const GAP: &str = " … ";

/// Keep the sentence in `focus`, the one closest to the question and the one
/// after it, those that cover the rest of the question, and then the opening,
/// in their original order. A word that few sentences share counts for more,
/// and what is left widens the window around the closest sentence. The ranges
/// fall on character boundaries and, with their marks, stay within `cap`. `None` means that the text fits as it is.
pub(super) fn excerpt(
    text: &str,
    question: &str,
    focus: Option<&str>,
    cap: usize,
) -> Option<Vec<Range<usize>>> {
    text.chars().nth(cap)?;
    let mark = CUT.chars().count() + 1;
    // A sentence longer than this is divided, so that a match inside an
    // unbroken block can still be reached beside the opening.
    let pieces = pieces(text, (cap / 3).max(1));
    let asked = wording::subjects(question);
    let words: Vec<_> = pieces
        .iter()
        .map(|piece| wording::words(&text[piece.clone()]))
        .collect();
    // The sentences that mention each part of the question.
    let found: Vec<BTreeSet<_>> = asked
        .iter()
        .map(|forms| {
            (0..words.len())
                .filter(|&i| shares(forms, &words[i]))
                .collect()
        })
        .collect();
    let mut scores = vec![0.0_f64; pieces.len()];
    for places in &found {
        for &i in places {
            scores[i] += (1.0 + pieces.len() as f64 / places.len() as f64).ln();
        }
    }
    let focus = focus
        .and_then(|part| text.find(part).map(|at| at..at + part.len()))
        .unwrap_or(0..0);
    let focused = |i: usize| pieces[i].start < focus.end && focus.start < pieces[i].end;
    // The first of equals. Without any match the opening is the best guess.
    let closest = (0..pieces.len())
        .rev()
        .max_by(|&a, &b| {
            let key = |i: usize| (focused(i), scores[i]);
            let (a, b) = (key(a), key(b));
            a.0.cmp(&b.0).then_with(|| a.1.total_cmp(&b.1))
        })
        .unwrap_or(0);
    // What was found, then what follows it, since an answer or a correction
    // often stands there. Then whatever covers another part of the question.
    let mut order: Vec<_> = (0..pieces.len()).filter(|&i| focused(i)).collect();
    order.extend([closest, closest + 1]);
    let covers = |i: usize| -> Vec<usize> {
        (0..found.len())
            .filter(|&n| found[n].contains(&i))
            .collect()
    };
    let mut covered: BTreeSet<_> = order.iter().flat_map(|&i| covers(i)).collect();
    let mut rest: Vec<_> = (0..pieces.len()).collect();
    rest.sort_by(|&a, &b| scores[b].total_cmp(&scores[a]).then_with(|| a.cmp(&b)));
    for &i in &rest {
        if covers(i).iter().any(|n| !covered.contains(n)) {
            covered.extend(covers(i));
            order.push(i);
        }
    }
    // The opening says what the text is, and the rest widens the window.
    order.push(0);
    rest.sort_by_key(|&i| (i.abs_diff(closest), i < closest));
    order.extend(rest);
    order.retain(|&i| i < pieces.len());
    let mut kept = BTreeSet::new();
    let mut left = cap.saturating_sub(mark);
    for i in order {
        if kept.contains(&i) {
            continue;
        }
        let joined = kept.contains(&(i + 1)) || i > 0 && kept.contains(&(i - 1));
        let cost = text[pieces[i].clone()].chars().count() + if joined { 0 } else { mark };
        if cost <= left {
            left -= cost;
            kept.insert(i);
        }
    }
    let mut ranges: Vec<Range<usize>> = Vec::new();
    for i in kept {
        let piece = pieces[i].clone();
        match ranges.last_mut() {
            Some(last) if last.end == piece.start => last.end = piece.end,
            _ => ranges.push(piece),
        }
    }
    for range in &mut ranges {
        let part = &text[range.clone()];
        let start = range.start + (part.len() - part.trim_start().len());
        *range = start..start + part.trim().len();
    }
    ranges.retain(|range| !range.is_empty());
    Some(ranges)
}

/// The shortened text with a mark wherever words are missing.
pub(super) fn shortened(text: &str, ranges: &[Range<usize>]) -> String {
    let mut parts = Vec::new();
    let mut end = 0;
    for range in ranges {
        if !text[end..range.start].trim().is_empty() {
            parts.push(CUT);
        }
        parts.push(&text[range.clone()]);
        end = range.end;
    }
    if !text[end..].trim().is_empty() {
        parts.push(CUT);
    }
    parts.join(" ")
}

/// Translate ranges of a displayed line, which may already lack its visible
/// parts, to the original. What was cut stays eligible for a later note.
pub(super) fn original(spans: &[Quote], ranges: &[Range<usize>]) -> Vec<Quote> {
    let mut found = Vec::new();
    let mut offset = 0;
    for span in spans {
        let size = (span.end - span.start) as usize;
        for range in ranges {
            let start = range.start.max(offset);
            let end = range.end.min(offset + size);
            if start < end {
                // Both offsets are at most `size`, which came from a u32.
                let at = |place: usize| span.start + (place - offset) as u32;
                found.push(Quote {
                    line: span.line.clone(),
                    start: at(start),
                    end: at(end),
                });
            }
        }
        offset += size + GAP.len();
    }
    found
}

/// Whole words, except that a Korean particle must not hide a match.
pub(super) fn shares(forms: &BTreeSet<String>, words: &BTreeSet<String>) -> bool {
    fn stem(word: &str) -> Option<&str> {
        let (end, _) = word.char_indices().nth(2).unwrap_or((word.len(), ' '));
        let hangul = |c| matches!(c, '가'..='힣');
        (word.chars().take(2).filter(|&c| hangul(c)).count() == 2).then(|| &word[..end])
    }
    !forms.is_disjoint(words)
        || forms
            .iter()
            .filter_map(|form| stem(form))
            .any(|form| words.iter().any(|word| stem(word) == Some(form)))
}

/// Consecutive ranges that cover the text, ending at lines and sentences.
pub(super) fn pieces(text: &str, longest: usize) -> Vec<Range<usize>> {
    let mut found = Vec::new();
    let (mut start, mut size) = (0, 0);
    let mut space = None;
    let mut closed = false;
    for (at, c) in text.char_indices() {
        if closed && !c.is_whitespace() {
            found.push(start..at);
            (start, size, space) = (at, 0, None);
        } else if size == longest {
            // Prefer to divide between words.
            let end = space.filter(|&s| s > start).unwrap_or(at);
            found.push(start..end);
            (start, space) = (end, None);
            size = text[end..at].chars().count();
        }
        closed = match c {
            '\n' | '。' | '！' | '？' => true,
            c if c.is_whitespace() => closed || text[..at].ends_with(['.', '!', '?']),
            _ => false,
        };
        size += 1;
        if c.is_whitespace() {
            space = Some(at + c.len_utf8());
        }
    }
    found.push(start..text.len());
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_short_text_is_never_changed() {
        assert_eq!(excerpt("한 문장.", "문장", None, 5), None);
        assert!(excerpt("한 문장.", "문장", None, 4).is_some());
    }

    #[test]
    fn an_excerpt_keeps_the_opening_and_the_answer_and_marks_the_rest() {
        let filler = "Many other things can be said about gardens. ".repeat(60);
        let text = format!("Here is a guide. {filler}Prune the quince in March. {filler}");
        let ranges = excerpt(&text, "When should I prune the quince?", None, 300).unwrap();
        let shown = shortened(&text, &ranges);
        assert!(shown.starts_with("Here is a guide."), "{shown}");
        assert!(shown.contains("Prune the quince in March."), "{shown}");
        assert!(shown.contains(CUT) && shown.ends_with(CUT), "{shown}");
        assert!(shown.chars().count() <= 300);
    }

    #[test]
    fn the_answer_and_what_follows_it_come_before_the_opening() {
        let opening = "The household rose late and spoke of the weather at great length, \
            as it did on most mornings of that grey and endless winter in the valley. ";
        let filler = "Someone went to look at the garden and came back again. ".repeat(20);
        let text = format!(
            "{opening}{filler}The quince was pruned by Mr Hale. \
             No, I am mistaken, it was his brother who did it. {filler}"
        );
        let ranges = excerpt(&text, "Who pruned the quince?", None, 150).unwrap();
        let shown = shortened(&text, &ranges);
        assert!(shown.contains("pruned by Mr Hale."), "{shown}");
        assert!(shown.contains("it was his brother who did it."), "{shown}");
        assert!(shown.chars().count() <= 150);
    }

    #[test]
    fn every_cap_keeps_whole_characters_and_its_bound() {
        let texts = [
            "가".repeat(400),
            "🔹水 ".repeat(150),
            "사과를 샀다。배는 없다。".repeat(40),
            format!("{}\n\n\n{}", "x".repeat(300), " y".repeat(200)),
            " ".repeat(500),
        ];
        for text in &texts {
            for cap in 0..420 {
                let Some(ranges) = excerpt(text, "배가 있어?", None, cap) else {
                    assert!(text.chars().count() <= cap);
                    continue;
                };
                // Slicing panics inside a character.
                let shown = shortened(text, &ranges);
                assert!(
                    shown.chars().count() <= cap.max(CUT.chars().count()),
                    "{cap}: {shown}"
                );
                assert!(ranges.windows(2).all(|r| r[0].end <= r[1].start));
            }
        }
    }

    #[test]
    fn a_particle_does_not_hide_the_matching_sentence() {
        let text = format!(
            "안녕하세요. {}냉장고는 부엌 옆에 있다. {}",
            "다른 이야기. ".repeat(50),
            "끝맺는 말. ".repeat(50)
        );
        let ranges = excerpt(&text, "냉장고가 어디 있지?", None, 120).unwrap();
        assert!(shortened(&text, &ranges).contains("냉장고는 부엌"));
    }

    #[test]
    fn a_cut_after_visible_parts_were_removed_maps_to_the_original_bytes() {
        let line = crate::mind::claim::Ref {
            id: "line".into(),
            revision: 1,
        };
        let quote = |start, end| Quote {
            line: line.clone(),
            start,
            end,
        };
        // Original "abc水defg", of which "水" was already visible.
        let spans = [quote(0, 3), quote(6, 10)];
        let shown = format!("abc{GAP}defg");
        let from = shown.find("ef").unwrap();
        assert_eq!(
            original(&spans, &[1..2, from..from + 2]),
            [quote(1, 2), quote(7, 9)]
        );
        assert_eq!(
            original(&spans, std::slice::from_ref(&(0..shown.len()))),
            spans
        );
    }
}
