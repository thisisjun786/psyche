// SPDX-License-Identifier: AGPL-3.0-only
//! The fast search against the plain one, and a result with several gaps
//! against its original text before and after a withdrawal.
#[path = "../../../record/tests/support/cases.rs"]
mod cases;

use super::tests::{answer_of, open, ran, say, shorten};
use super::*;
use crate::fixture::key;
use cases::{Source, check};
use psys_session_journal::{cover, quotes};
use psys_types::{Stop, output::parts};

/// Compare at every character, one after another.
fn plain(phrase: &[char], text: &str, from: usize) -> Option<Range<usize>> {
    let first = *phrase.first()?;
    text.get(from..)?.char_indices().find_map(|(at, c)| {
        if fold(c).next() != Some(first) {
            return None;
        }
        let start = from + at;
        let mut wanted = phrase.iter().copied().peekable();
        for (at, c) in text[start..].char_indices() {
            for lower in fold(c) {
                if let Some(next) = wanted.peek() {
                    if *next != lower {
                        return None;
                    }
                    wanted.next();
                }
            }
            if wanted.peek().is_none() {
                return Some(start..start + at + c.len_utf8());
            }
        }
        None
    })
}

const PIECES: [&str; 37] = [
    "a",
    "A",
    "s",
    "S",
    "ss",
    "k",
    "K",
    "\u{212a}",
    "\u{17f}",
    "\u{df}",
    "\u{1e9e}",
    "\u{fb01}",
    "fi",
    "\u{130}",
    "i",
    "I",
    "\u{131}",
    "\u{307}",
    "\u{1f0}",
    "j",
    "\u{1e96}",
    "\u{3c3}",
    "\u{3c2}",
    "\u{3a3}",
    "\u{e9}",
    "\u{c9}",
    "\u{436}",
    "\u{416}",
    "\u{ac00}",
    "\u{b098}",
    "\u{3002}",
    "\u{1f34a}",
    "@",
    "`",
    " ",
    "\u{0}",
    "\u{1df95}",
];

#[test]
fn a_search_finds_exactly_what_comparing_every_character_finds() {
    check(40_000, |from| {
        let phrase = from.text(&PIECES, 4);
        let mut text = String::new();
        for _ in 0..from.pick(12) {
            match from.pick(4) {
                // Longer than a block, so that a match falls on every place in one.
                0 => text.push_str(&from.one(&["x", "\u{ac00}", "a"]).repeat(from.pick(80))),
                1 => text.push_str(&phrase),
                2 => text.push_str(&phrase.to_uppercase()),
                _ => text.push_str(from.one(&PIECES)),
            }
        }
        let start = text.floor_char_boundary(from.pick(text.len() + 1));
        let fast = Phrase::new(&phrase);
        assert_eq!(
            fast.find(&text, start),
            plain(&fast.folded, &text, start),
            "{phrase:?} from {start} in {text:?}"
        );
    });
}

/// The blocks are skipped by their bytes. No character may be missing there.
#[test]
fn the_bytes_that_can_begin_a_match_cover_every_character() {
    for c in '\0'..=char::MAX {
        let mut bytes = [0; 4];
        let bytes = c.encode_utf8(&mut bytes).as_bytes();
        let folded: Vec<_> = fold(c).collect();
        let first = folded[0];
        if c.is_ascii() {
            assert_eq!(folded, [c.to_ascii_lowercase()]);
        } else if first.is_ascii() {
            assert!(folds_to_ascii(bytes[0], bytes[1]), "{c:?}");
        }
        if caseless(c) {
            assert_eq!((folded.as_slice(), bytes.len()), (&[c][..], 3), "{c:?}");
        } else {
            assert!(!caseless(first), "{c:?}");
        }
    }
}

/// Every page of an item, put together again.
fn whole(record: &Record<'_>, seq: u64, limit: usize) -> String {
    let (mut text, mut offset) = (String::new(), Some(0));
    while let Some(at) = offset {
        let Ok(ActResult::Quoted { text: page, .. }) = record.read(seq, at, Some(limit)) else {
            panic!("no page at {at}")
        };
        let (head, part) = page.split_once("]\n").unwrap();
        text.push_str(part);
        offset = head
            .split_once("next_offset: ")
            .map(|(_, next)| next.parse().unwrap());
    }
    text
}

fn range(from: &mut Source, len: usize) -> Range<usize> {
    let (a, b) = (from.pick(len + 1), from.pick(len + 1));
    a.min(b)..a.max(b)
}

#[test]
fn gaps_split_a_result_exactly_and_a_withdrawal_leaves_none_of_its_words_in_any_part() {
    let run = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    check(150, |from| {
        let said = from.one(&[
            "beat beat",
            "Use 12345-12345 now",
            "\u{ac00}\u{b098} \u{ac00}\u{b098}",
            "\u{1f34a}-\u{1f34a}",
        ]);
        let pieces = [
            said,
            " ",
            "\n",
            "beat",
            "-\u{1f34a}",
            "\u{ac00}\u{b098}",
            "x",
            "log line",
        ];
        let text = format!("{}.", from.text(&pieces, 12));
        let gaps: Vec<_> = (0..from.pick(5)).map(|_| range(from, text.len())).collect();
        let limit = 1 + from.pick(40);
        run.block_on(async {
            let dir = tempfile::tempdir().unwrap();
            let db = Sessions::at(dir.path());
            let mut s = open(&db, "work").await;
            let line = say(&mut s, 1, said).await;
            let call = Block::Call {
                id: "build".into(),
                item_id: None,
                tool: "shell".into(),
                args: Json("{}".into()),
            };
            s.record(answer_of(vec![call], Stop::Calls)).await.unwrap();
            let item = s
                .record(Entry::ToolResult {
                    id: "build".into(),
                    view: 0..usize::MAX,
                    text: text.clone(),
                    how: How::Done,
                    from: vec![],
                    gaps,
                    repeats: vec![],
                    files: vec![],
                })
                .await
                .unwrap();
            shorten(&mut s).await;
            let key = key("work");
            let stored = |items: &[Item]| match &items[item.seq as usize - 1].event {
                Entry::ToolResult {
                    text, view, gaps, ..
                } => (text.clone(), view.clone(), gaps.clone()),
                other => panic!("{other:?}"),
            };

            // What is shown and each gap, read alone, make up the original.
            let (before, view, gaps) = stored(s.items().unwrap());
            assert_eq!((before.as_str(), &view), (text.as_str(), &(0..text.len())));
            let found = View::new(db.current(&key).unwrap(), &key);
            let mut all: Vec<_> = parts(&view, &gaps);
            all.extend(gaps);
            all.sort_by_key(|part| part.start);
            let mut joined = String::new();
            for part in all {
                let read = found.record().read(item.seq, part.start, Some(part.len()));
                let Ok(ActResult::Quoted { text: read, .. }) = read else {
                    panic!("{read:?}")
                };
                assert!(read.ends_with(&format!("]\n{}", &text[part.clone()])));
                joined.push_str(&text[part]);
            }
            assert_eq!(joined, text);
            assert_eq!(whole(&found.record(), item.seq, limit), text);

            // A slice that the model has read goes as well.
            let slice = found
                .record()
                .read(line, from.pick(said.len()), Some(4))
                .unwrap();
            let slice = ran(&mut s, "slice", LOOK_BACK, How::Done, slice).await;
            let source = s.line_source(&s.items().unwrap()[line as usize - 1], 0);
            s.record(Entry::Withdrawn {
                source: source.clone(),
            })
            .await
            .unwrap();
            s.purge_withdrawals(&[source]).await.unwrap();
            shorten(&mut s).await;
            let mut clean = text.clone();
            // The number in it is a code, which goes on its own as well.
            let code = said.split(' ').find(|word| word.contains("12345"));
            cover(&mut clean, &quotes(&text, [said].into_iter().chain(code)));
            let (after, view, gaps) = stored(s.items().unwrap());
            assert_eq!(after, clean);
            assert!(psys_types::output::valid_gaps(&after, &view, &gaps));
            let slice = &s.items().unwrap()[slice as usize - 1].event;
            assert!(matches!(slice, Entry::ToolResult { text, .. } if text == WITHDRAWN));
            let found = View::new(db.current(&key).unwrap(), &key);
            let record = found.record();
            assert!(record.read(line, 0, None).is_err());
            if after != WITHDRAWN {
                assert_eq!(whole(&record, item.seq, limit), after);
            }
        });
    });
}
