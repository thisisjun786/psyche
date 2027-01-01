// SPDX-License-Identifier: AGPL-3.0-only
//! Bounds on the part of a tool result that a model sees. The journal keeps
//! the whole masked text, so a boundary here never loses or splits a secret.
use crate::{Entry, How, Item, Opening, Repeat, Shortened};
use alloc::{borrow::Cow, collections::BTreeMap, format, string::String, vec::Vec};
use core::ops::Range;

/// The most bytes of one result that a request carries.
pub const VIEW: usize = 48 * 1024;

/// The tool that reads the current session's own record. Its results repeat
/// recorded lines, so neither memory nor another search may take them as new.
pub const LOOK_BACK: &str = "look_back";

/// Stands where withdrawn text was.
pub const WITHDRAWN: &str = "[withdrawn by the user]";

/// Room a shortened view needs for the lines that say what it leaves out.
/// Cutting less than this would make the request longer.
pub const MARK: usize = 256;

/// The end of shell output holds its diagnostics, and an interrupted result
/// ends with its status. Anything else is read from the start.
pub fn keeps_end(tool: Option<&str>, how: How) -> bool {
    tool == Some("shell") || matches!(how, How::Cut | How::Unknown)
}

/// Choose the default view of a masked result.
pub fn view(tool: Option<&str>, how: How, text: &str) -> Range<usize> {
    if text.len() <= VIEW {
        return 0..text.len();
    }
    if keeps_end(tool, how) {
        text.ceil_char_boundary(text.len() - VIEW)..text.len()
    } else {
        0..text.floor_char_boundary(VIEW)
    }
}

/// Narrow `view` until `gaps` leave at most `cap` bytes of it. `recorded` is the view saved with the
/// result. With `end` the last part of it stays, even if an earlier version had
/// kept the start. A view that already fits does not move.
pub fn narrow(
    text: &str,
    recorded: &Range<usize>,
    view: &Range<usize>,
    gaps: &[Range<usize>],
    end: bool,
    cap: usize,
) -> Option<Range<usize>> {
    text.get(view.clone())?;
    if kept(view, gaps) <= cap {
        return Some(view.clone());
    }
    let mut left = cap;
    if end {
        text.get(recorded.clone())?;
        let mut start = recorded.end;
        for part in parts(recorded, gaps).iter().rev() {
            if part.len() > left {
                let at = text.ceil_char_boundary(part.end - left).min(part.end);
                if at < part.end {
                    start = at;
                }
                break;
            }
            left -= part.len();
            start = part.start;
        }
        Some(start..recorded.end)
    } else {
        let mut end = view.start;
        for part in parts(view, gaps) {
            if part.len() > left {
                let at = text.floor_char_boundary(part.start + left);
                if at > part.start {
                    end = at;
                }
                break;
            }
            left -= part.len();
            end = part.end;
        }
        Some(view.start..end)
    }
}

/// Bring `gaps` into the form a journal holds: whole characters inside `view`,
/// in order, none empty and none touching the next. A boundary inside a
/// character moves outward, so nothing that was left out comes back.
pub fn fit_gaps(text: &str, view: &Range<usize>, gaps: &mut Vec<Range<usize>>) {
    for gap in gaps.iter_mut() {
        gap.start = text.floor_char_boundary(gap.start).max(view.start);
        gap.end = text.ceil_char_boundary(gap.end).min(view.end);
    }
    gaps.retain(|gap| gap.start < gap.end);
    gaps.sort_by_key(|gap| gap.start);
    gaps.dedup_by(|next, gap| {
        let joined = next.start <= gap.end;
        if joined {
            gap.end = gap.end.max(next.end);
        }
        joined
    });
}

/// Whether [`fit_gaps`] would leave `gaps` as they are.
pub fn valid_gaps(text: &str, view: &Range<usize>, gaps: &[Range<usize>]) -> bool {
    let apart = |pair: &[Range<usize>]| pair[0].end < pair[1].start;
    gaps.windows(2).all(apart)
        && gaps.iter().all(|gap| {
            view.start <= gap.start
                && gap.start < gap.end
                && gap.end <= view.end
                && text.get(gap.clone()).is_some()
        })
}

/// The parts of `range` that `gaps` leave, in order.
pub fn parts(range: &Range<usize>, gaps: &[Range<usize>]) -> Vec<Range<usize>> {
    let mut parts = Vec::new();
    let mut from = range.start;
    for gap in gaps {
        if from < gap.start.min(range.end) {
            parts.push(from..gap.start.min(range.end));
        }
        from = from.max(gap.end);
    }
    if from < range.end {
        parts.push(from..range.end);
    }
    parts
}

/// How many bytes of `range` remain without `gaps`.
pub fn kept(range: &Range<usize>, gaps: &[Range<usize>]) -> usize {
    parts(range, gaps).iter().map(Range::len).sum()
}

/// The same for a result with lines that an earlier one shows. Such a gap
/// stays only if its boundaries hold, because what it hides must be found
/// again once the earlier result is gone.
pub fn fit_repeats(
    text: &str,
    view: &Range<usize>,
    gaps: &mut Vec<Range<usize>>,
    repeats: &mut Vec<Repeat>,
) {
    let holds = |range: &Range<usize>| {
        view.start <= range.start
            && range.start < range.end
            && range.end <= view.end
            && text.get(range.clone()).is_some()
    };
    gaps.retain(|gap| holds(gap) || repeats.iter().all(|repeat| repeat.range != *gap));
    fit_gaps(text, view, gaps);
    repeats.retain(|repeat| holds(&repeat.range) && gaps.contains(&repeat.range));
}

/// The gaps that stay whatever a request carries.
pub fn lasting(gaps: &[Range<usize>], repeats: &[Repeat]) -> Vec<Range<usize>> {
    let lasts = |gap: &&Range<usize>| repeats.iter().all(|repeat| repeat.range != **gap);
    gaps.iter().filter(lasts).cloned().collect()
}

/// How the requests of one session show its tool results.
#[derive(Default)]
pub struct Display<'a> {
    /// What a request can carry, to look for the source of a repetition.
    items: &'a [Item],
    /// A summary stands for everything up to this line.
    cut: u64,
    views: BTreeMap<u64, &'a Range<usize>>,
    marked: bool,
    look_back: bool,
}

/// Whether this session opened with [`LOOK_BACK`]. A saved session keeps the
/// tools it has, and nothing may promise it one that it lacks.
pub fn looks_back(opening: &Opening) -> bool {
    opening.tools.iter().any(|tool| tool.name == LOOK_BACK)
        && opening.grant.tools.iter().any(|tool| tool == LOOK_BACK)
}

impl<'a> Display<'a> {
    /// `summary` is the handoff in effect.
    pub fn new(opening: Option<&Opening>, summary: Option<&'a Shortened>) -> Self {
        Self {
            views: summary
                .into_iter()
                .flat_map(|s| s.views.iter().map(|(seq, range)| (*seq, range)))
                .collect(),
            marked: summary.is_some_and(|s| s.marked),
            look_back: opening.is_some_and(looks_back),
            items: &[],
            cut: summary.map_or(0, |s| s.cut),
        }
    }

    /// Leave out what a result repeats of an earlier one among `items`, the
    /// whole session in order. Without this every repetition is shown.
    #[must_use]
    pub fn over(mut self, items: &'a [Item]) -> Self {
        self.items = items;
        self
    }

    /// The parts of this result's text that a later one need not show again:
    /// what a request carries of it whatever else it holds. Empty for a
    /// result that a summary or a withdrawal has replaced.
    pub fn standing(&self, item: &Item) -> Vec<Range<usize>> {
        let (Entry::ToolResult {
            text,
            view,
            from,
            gaps,
            ..
        }
        | Entry::LateTool {
            text,
            view,
            from,
            gaps,
            ..
        }) = &item.event
        else {
            return Vec::new();
        };
        if item.seq <= self.cut || !from.is_empty() {
            return Vec::new();
        }
        let range = self.views.get(&item.seq).copied().unwrap_or(view);
        parts(&(range.start..range.end.min(text.len())), gaps)
    }

    /// Whether the request still carries the text that this repeats.
    fn repeated(&self, item: &Item, text: &str, repeat: &Repeat) -> bool {
        let Ok(at) = self.items.binary_search_by_key(&repeat.of, |item| item.seq) else {
            return false;
        };
        let source = &self.items[at];
        let (Entry::ToolResult { text: other, .. } | Entry::LateTool { text: other, .. }) =
            &source.event
        else {
            return false;
        };
        let there = repeat.at..repeat.at.saturating_add(repeat.range.len());
        let stands = |part: &Range<usize>| part.start <= there.start && there.end <= part.end;
        source.seq < item.seq
            && other.get(there.clone()).is_some()
            && other.get(there.clone()) == text.get(repeat.range.clone())
            && self.standing(source).iter().any(stands)
    }

    /// The exact text that a request carries for this result. `None` without
    /// a result or with a view outside its text.
    pub fn result(&self, item: &'a Item) -> Option<Cow<'a, str>> {
        let (Entry::ToolResult {
            text,
            view,
            from,
            gaps,
            repeats,
            ..
        }
        | Entry::LateTool {
            text,
            view,
            from,
            gaps,
            repeats,
            ..
        }) = &item.event
        else {
            return None;
        };
        let source = |gap: &Range<usize>| repeats.iter().find(|repeat| repeat.range == *gap);
        let hides = |gap: &&Range<usize>| {
            source(gap).is_none_or(|repeat| self.repeated(item, text, repeat))
        };
        let gaps = &gaps.iter().filter(hides).cloned().collect::<Vec<_>>();
        let narrowed = self.views.get(&item.seq).copied();
        let range = narrowed.unwrap_or(view);
        let part = text.get(range.clone())?;
        let mut parts = parts(range, gaps);
        let gapped = !range.is_empty() && parts != [range.clone()];
        if !gapped {
            // Sessions of earlier versions repeat the exact bytes they have sent.
            // A caller's own view of a small result is sent as chosen.
            if !(self.marked && narrowed.is_some() || self.look_back && text.len() > VIEW) {
                return shown(text, view, range);
            }
            if part.len() == text.len() {
                return Some(Cow::Borrowed(part));
            }
            parts = [range.clone()].into();
        }
        // A repeated line is read again at its source.
        let read = |offset| match (self.look_back, from.is_empty()) {
            (true, true) => format!(
                " Use {LOOK_BACK} with seq {} and offset {offset} to read them.",
                item.seq
            ),
            (true, false) => format!(" Call {LOOK_BACK} again to read them."),
            (false, _) => String::new(),
        };
        let (Some(first), Some(last)) = (parts.first(), parts.last()) else {
            let all = text.len();
            return Some(format!("[{all} bytes of output omitted.{}]", read(0)).into());
        };
        // Naming the tool at every gap invites a model to read them all again,
        // which costs more than the gaps save. The first one says it for all.
        let mut told = false;
        let mut left_out = |bytes: usize, what: &str, offset: usize| {
            if !(gapped && self.look_back && from.is_empty()) {
                return format!("[{bytes} {what}.{}]", read(offset));
            }
            if core::mem::replace(&mut told, true) {
                return format!("[{bytes} {what}, from offset {offset}.]");
            }
            format!(
                "[{bytes} {what}. The parts likely to matter are shown. Answer from them. Only if \
                 a needed detail is missing, call {LOOK_BACK} once with a short query or with seq \
                 {} and offset {offset}.]",
                item.seq
            )
        };
        let (before, after) = (first.start, text.len() - last.end);
        let mut out = String::new();
        if before > 0 {
            out = left_out(before, "earlier bytes of output omitted", 0);
            out.push('\n');
        }
        for (index, part) in parts.iter().enumerate() {
            if index > 0 {
                let from = parts[index - 1].end;
                out.push('\n');
                out.push_str(&match source(&(from..part.start)) {
                    Some(repeat) => again(item.seq, from, text, repeat, self.look_back),
                    None => left_out(part.start - from, "bytes of output omitted here", from),
                });
                out.push('\n');
            }
            out.push_str(text.get(part.clone())?);
        }
        if after > 0 {
            out.push('\n');
            out.push_str(&left_out(after, "more bytes of output omitted", last.end));
        }
        Some(Cow::Owned(out))
    }
}

/// Stands where lines are that an earlier result of the same request shows.
fn again(seq: u64, offset: usize, text: &str, repeat: &Repeat, look_back: bool) -> String {
    let lines = text[repeat.range.clone()].lines().count();
    let read = if look_back {
        format!(", or call {LOOK_BACK} with seq {seq} and offset {offset}")
    } else {
        String::new()
    };
    format!(
        "[{lines} lines omitted here. They are word for word as in the earlier output above with \
         seq {}. Read them there{read}.]",
        repeat.of
    )
}

/// Text for the model. `recorded` is the view saved with the result and
/// `range` the one in effect, which a later shortening can narrow further.
///
/// Only a large result recorded in part names its omitted bytes. A result
/// recorded whole keeps the exact text of requests sent by earlier versions,
/// and a caller's own view of a small one is sent as chosen.
fn shown<'a>(text: &'a str, recorded: &Range<usize>, range: &Range<usize>) -> Option<Cow<'a, str>> {
    let part = text.get(range.clone())?;
    let whole = recorded.start == 0 && recorded.end >= text.len();
    if whole || text.len() <= VIEW {
        return Some(Cow::Borrowed(part));
    }
    let mut out = String::new();
    if range.start > 0 {
        out = format!("[{} earlier bytes of output omitted.]\n", range.start);
    }
    out.push_str(part);
    let rest = text.len() - range.end;
    if rest > 0 {
        out.push_str(&format!(
            "\n[{rest} more bytes of output omitted. Request a smaller part to see them.]"
        ));
    }
    Some(Cow::Owned(out))
}

#[cfg(test)]
#[expect(clippy::single_range_in_vec_init, reason = "a list of one gap")]
mod tests {
    use super::*;

    #[test]
    fn a_large_result_keeps_the_useful_end_within_the_limit() {
        let text = format!("first{}last", "🍊".repeat(VIEW));
        for (tool, how, tail) in [
            (Some("shell"), How::Done, true),
            (Some("read"), How::Failed, false),
            (Some("read"), How::Cut, true),
            (None, How::Unknown, true),
            (None, How::Done, false),
        ] {
            let range = view(tool, how, &text);
            let part = &text[range.clone()];
            assert!(part.len() <= VIEW && part.len() > VIEW - 4);
            assert_eq!(part.ends_with("last"), tail);
            assert_eq!(part.starts_with("first"), !tail);
            let shown = shown(&text, &range, &range).unwrap();
            let omitted = text.len() - part.len();
            assert!(shown.contains(part) && shown.contains(&format!("[{omitted} ")));
        }
        let exact = "a".repeat(VIEW);
        assert_eq!(view(Some("shell"), How::Done, &exact), 0..VIEW);
    }

    #[test]
    fn only_a_large_result_recorded_in_part_gets_a_notice() {
        assert_eq!(shown("abcdef", &(1..3), &(1..3)).unwrap(), "bc");
        assert!(shown("abcdef", &(0..6), &(0..9)).is_none());
        let text = "a".repeat(VIEW + 6);
        // Shortened by a handoff of an earlier version.
        assert_eq!(shown(&text, &(0..text.len()), &(0..2)).unwrap(), "aa");
        let middle = shown(&text, &(6..text.len()), &(6..8)).unwrap();
        assert!(middle.starts_with("[6 earlier bytes"));
        assert!(middle.contains(&format!("\naa\n[{} more", VIEW - 2)));
    }

    #[test]
    fn a_narrowed_view_keeps_its_end_only_where_that_says_more() {
        let text = "앞부분 result 끝 error";
        let whole = 0..text.len();
        let cut = |view: &Range<usize>, end, cap| {
            let range = narrow(text, &whole, view, &[], end, cap).unwrap();
            assert!(range.len() <= cap || range == *view);
            String::from(&text[range])
        };
        assert_eq!(cut(&whole, true, 5), "error");
        assert_eq!(cut(&whole, false, 5), "앞");
        // A boundary inside a character moves inward from either side.
        assert_eq!(cut(&whole, true, 8), " error");
        assert_eq!(cut(&whole, false, 2), "");
        assert_eq!(cut(&whole, true, 0), "");
        // A view that fits stays where it is, whichever end it has.
        assert_eq!(cut(&(0..9), true, 9), "앞부분");
        // One that an earlier version cut at the start turns to the end again.
        assert_eq!(cut(&(0..9), true, 5), "error");
        assert!(narrow(text, &whole, &(1..9), &[], true, 5).is_none());
        assert!(narrow(text, &whole, &(0..999), &[], false, 5).is_none());
    }

    #[test]
    fn a_narrowed_view_counts_only_what_the_gaps_leave() {
        let text = "0123456789";
        let cut = |gaps: &[Range<usize>], end, cap| {
            let range = narrow(text, &(0..10), &(0..10), gaps, end, cap).unwrap();
            let left = parts(&range, gaps).into_iter();
            String::from_iter(left.map(|part| &text[part]))
        };
        // A gap at the side that stays does not take its room.
        assert_eq!(cut(&[0..5], false, 3), "567");
        assert_eq!(cut(&[5..10], true, 3), "234");
        assert_eq!(cut(&[1..4, 6..8], false, 4), "0458");
        assert_eq!(cut(&[1..4, 6..8], true, 4), "4589");
        assert_eq!(cut(&[1..4, 6..8], false, 3), "045");
        assert_eq!(cut(&[1..4], true, 0), "");
        assert_eq!(cut(&[0..5], false, 5), "56789");
    }

    fn result(text: &str, view: Range<usize>, from: &[&str]) -> Item {
        Item {
            seq: 7,
            revision: 1,
            at: crate::At(0),
            run: crate::RunId(1),
            event: Entry::ToolResult {
                id: "call".into(),
                text: text.into(),
                how: How::Done,
                view,
                from: from
                    .iter()
                    .map(|id| crate::SourceRef {
                        id: (*id).into(),
                        revision: 1,
                    })
                    .collect(),
                gaps: Vec::new(),
                repeats: Vec::new(),
                files: Vec::new(),
            },
        }
    }

    #[test]
    fn every_result_shown_in_part_says_so_and_names_the_tool_only_where_it_exists() {
        let narrowed = |marked| Shortened {
            cut: 9,
            summary: String::new(),
            from: Default::default(),
            notes: Default::default(),
            anchors: Default::default(),
            reason: String::new(),
            views: [(7, 2..5)].into(),
            marked,
        };
        let shown = |look_back, summary: Option<&Shortened>, item: &Item| {
            let mut display = Display::new(None, summary);
            display.look_back = look_back;
            display.result(item).unwrap().into_owned()
        };
        let item = result("abcdefg", 0..7, &[]);
        // Complete, or chosen by a caller: exactly the text.
        assert_eq!(shown(true, None, &item), "abcdefg");
        assert_eq!(shown(true, None, &result("abcdefg", 1..3, &[])), "bc");
        // What an earlier version recorded keeps its bytes.
        assert_eq!(shown(false, Some(&narrowed(false)), &item), "cde");
        assert_eq!(
            shown(false, Some(&narrowed(true)), &item),
            "[2 earlier bytes of output omitted.]\ncde\n[2 more bytes of output omitted.]"
        );
        assert_eq!(
            shown(true, Some(&narrowed(true)), &item),
            "[2 earlier bytes of output omitted. Use look_back with seq 7 and offset 0 to read \
             them.]\ncde\n[2 more bytes of output omitted. Use look_back with seq 7 and offset 5 \
             to read them.]"
        );
        // A result of the tool itself cannot be read by its number.
        let quoted = shown(
            true,
            Some(&narrowed(true)),
            &result("abcdefg", 0..7, &["line"]),
        );
        assert!(quoted.contains("Call look_back again") && !quoted.contains("seq"));

        let long = "a".repeat(VIEW + 9);
        let item = result(&long, 9..long.len(), &[]);
        assert!(shown(true, None, &item).starts_with(
            "[9 earlier bytes of output omitted. Use look_back with seq 7 and offset 0 to read them.]\na"
        ));
        assert!(shown(false, None, &item).starts_with("[9 earlier bytes of output omitted.]\na"));
        // The longest lines that say so fit in the room kept for them.
        let mut item = result(&long, 9..10, &[]);
        item.seq = u64::MAX;
        assert!(shown(true, None, &item).len() <= 1 + MARK);
    }

    #[test]
    fn gaps_are_clipped_joined_and_rounded_outward() {
        let text = "가나다라마바사";
        let whole = 0..text.len();
        for (view, given, fitted) in [
            (
                whole.clone(),
                alloc::vec![9..12, 3..6],
                alloc::vec![3..6, 9..12],
            ),
            // Touching and overlapping gaps are one.
            (
                whole.clone(),
                alloc::vec![3..6, 6..9, 8..12],
                alloc::vec![3..12],
            ),
            // A boundary inside a character leaves out all of it.
            (whole.clone(), alloc::vec![4..5], alloc::vec![3..6]),
            (3..9, alloc::vec![0..6, 8..99], alloc::vec![3..9]),
            (
                whole.clone(),
                alloc::vec![usize::MAX..usize::MAX, 3..3],
                alloc::vec![],
            ),
        ] {
            let mut gaps = given.clone();
            fit_gaps(text, &view, &mut gaps);
            assert_eq!(gaps, fitted, "{given:?}");
            assert!(valid_gaps(text, &view, &gaps));
        }
        for bad in [
            alloc::vec![4..6],
            alloc::vec![3..3],
            alloc::vec![6..9, 3..6],
            alloc::vec![3..6, 6..9],
            alloc::vec![3..99],
        ] {
            assert!(!valid_gaps(text, &whole, &bad), "{bad:?}");
        }
        assert!(!valid_gaps(text, &(3..9), &[0..6]));
        assert_eq!(parts(&(3..15), &[0..6, 9..12]), [6..9, 12..15]);
        assert_eq!(kept(&(3..15), &[0..6, 9..12]), 6);
        assert_eq!(parts(&(3..9), &[0..12]), []);
    }

    #[test]
    fn a_repetition_is_left_out_only_while_its_source_stands() {
        let lines: String = (0..9).map(|n| format!("line {n}\n")).collect();
        let (first, last) = (&lines[..7], &lines[7..]);
        let mut source = result(&format!("head\n{lines}"), 0..usize::MAX, &[]);
        source.seq = 3;
        if let Entry::ToolResult { view, text, .. } = &mut source.event {
            *view = 0..text.len();
        }
        let mut copy = result(&format!("{lines}new"), 0..lines.len() + 3, &[]);
        let repeat = Repeat {
            range: 7..lines.len(),
            of: 3,
            at: 12,
        };
        if let Entry::ToolResult { gaps, repeats, .. } = &mut copy.event {
            *gaps = alloc::vec![repeat.range.clone()];
            *repeats = alloc::vec![repeat.clone()];
        }
        let whole = format!("{lines}new");
        let items = [source, copy];
        let shown = |items: &[Item], summary: Option<&Shortened>| {
            let mut display = Display::new(None, summary).over(items);
            display.look_back = true;
            display.result(&items[1]).unwrap().into_owned()
        };
        let folded = shown(&items, None);
        assert!(folded.starts_with(&format!("{first}\n[8 lines omitted here.")));
        assert!(folded.contains("with seq 3.") && folded.contains("with seq 7 and offset 7"));
        assert!(folded.ends_with("]\nnew") && !folded.contains(last));
        // Nobody vouches for the source.
        let alone = Display::new(None, None);
        assert_eq!(alone.result(&items[1]).unwrap(), whole);

        let mut cut = Shortened {
            cut: 2,
            summary: String::new(),
            from: Default::default(),
            notes: Default::default(),
            anchors: Default::default(),
            reason: String::new(),
            views: Vec::new(),
            marked: true,
        };
        assert_eq!(shown(&items, Some(&cut)), folded);
        cut.views = [(3, 0..20)].into();
        assert_eq!(shown(&items, Some(&cut)), whole);
        cut.views.clear();
        cut.cut = 3;
        assert_eq!(shown(&items, Some(&cut)), whole);

        // The source changed, lost the part itself, or repeats the record.
        let altered = |change: fn(&mut Entry)| {
            let mut items = items.clone();
            change(&mut items[0].event);
            shown(&items, None)
        };
        for change in [
            (|event| {
                if let Entry::ToolResult { text, view, .. } = event {
                    *text = WITHDRAWN.into();
                    *view = 0..text.len();
                }
            }) as fn(&mut Entry),
            |event| {
                if let Entry::ToolResult { text, .. } = event {
                    *text = text.replace("line 5", "LINE 5");
                }
            },
            |event| {
                if let Entry::ToolResult { gaps, .. } = event {
                    gaps.push(20..26);
                }
            },
            |event| {
                if let Entry::ToolResult { from, .. } = event {
                    from.push(crate::SourceRef {
                        id: "line".into(),
                        revision: 1,
                    });
                }
            },
        ] {
            assert_eq!(altered(change), whole);
        }
        assert_eq!(
            lasting(
                &[1..2, 7..9],
                &[Repeat {
                    range: 7..9,
                    of: 3,
                    at: 0
                }]
            ),
            [1..2]
        );
    }

    #[test]
    fn a_repetition_that_lost_its_boundary_is_shown() {
        let repeat = |range: Range<usize>| Repeat {
            range,
            of: 1,
            at: 0,
        };
        let fit = |view: Range<usize>, ranges: &[Range<usize>], own: &[Range<usize>]| {
            let mut gaps = [ranges, own].concat();
            let mut repeats = ranges.iter().cloned().map(repeat).collect();
            fit_repeats("0123456789", &view, &mut gaps, &mut repeats);
            (
                gaps,
                repeats.into_iter().map(|r| r.range).collect::<Vec<_>>(),
            )
        };
        assert_eq!(
            fit(0..10, &[2..4], &[6..8]),
            (alloc::vec![2..4, 6..8], alloc::vec![2..4])
        );
        assert_eq!(
            fit(3..10, &[2..4], &[6..99]),
            (alloc::vec![6..10], alloc::vec![])
        );
        assert_eq!(fit(0..10, &[3..3], &[]), (alloc::vec![], alloc::vec![]));
    }

    #[test]
    fn every_gap_says_what_it_leaves_out_and_where_to_read_it() {
        let with = |gaps: &[Range<usize>], view| {
            let mut item = result("abcdefghij", view, &[]);
            if let Entry::ToolResult { gaps: own, .. } = &mut item.event {
                *own = gaps.to_vec();
            }
            item
        };
        let shown = |look_back, summary: Option<&Shortened>, item: &Item| {
            let mut display = Display::new(None, summary);
            display.look_back = look_back;
            display.result(item).unwrap().into_owned()
        };
        let item = with(&[2..5, 7..8], 0..10);
        assert_eq!(
            shown(false, None, &item),
            "ab\n[3 bytes of output omitted here.]\nfg\n[1 bytes of output omitted here.]\nij"
        );
        // Only the first gap says what the tool is for. The others give their place.
        assert_eq!(
            shown(true, None, &item),
            "ab\n[3 bytes of output omitted here. The parts likely to matter are shown. Answer \
             from them. Only if a needed detail is missing, call look_back once with a short \
             query or with seq 7 and offset 2.]\nfg\n[1 bytes of output omitted here, from \
             offset 7.]\nij"
        );
        let edges = shown(true, None, &with(&[1..3, 6..8], 1..8));
        assert!(edges.starts_with("[3 earlier bytes of output omitted. The parts"));
        assert!(edges.ends_with("\ndef\n[4 more bytes of output omitted, from offset 6.]"));
        // Gaps at the edges join what the view leaves out.
        assert_eq!(
            shown(false, None, &with(&[1..3, 6..8], 1..8)),
            "[3 earlier bytes of output omitted.]\ndef\n[4 more bytes of output omitted.]"
        );
        assert_eq!(
            shown(true, None, &with(&[0..10], 0..10)),
            "[10 bytes of output omitted. Use look_back with seq 7 and offset 0 to read them.]"
        );
        // A later cut narrows the range. The gaps inside it stay.
        let mut cut = Shortened {
            cut: 9,
            summary: String::new(),
            from: Default::default(),
            notes: Default::default(),
            anchors: Default::default(),
            reason: String::new(),
            views: [(7, 0..6)].into(),
            marked: true,
        };
        let narrowed =
            "ab\n[3 bytes of output omitted here.]\nf\n[4 more bytes of output omitted.]";
        assert_eq!(shown(false, Some(&cut), &item), narrowed);
        // A gap is always marked, whatever the cut recorded.
        cut.marked = false;
        assert_eq!(shown(false, Some(&cut), &item), narrowed);
    }
}
