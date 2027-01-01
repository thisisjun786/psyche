// SPDX-License-Identifier: AGPL-3.0-only
#![expect(
    clippy::single_range_in_vec_init,
    reason = "the visible parts of a text"
)]
use super::*;
use crate::output::without;

fn numbered(from: usize, to: usize) -> String {
    (from..to)
        .map(|n| format!("fn line_{n}() {{}}\n"))
        .collect()
}

fn whole(text: &str) -> [Range<usize>; 1] {
    [0..text.len()]
}

fn folded(text: &str, other: &str, parts: &[Range<usize>]) -> (String, Vec<Repeat>) {
    let seen = [Seen {
        seq: 3,
        text: other,
        parts,
    }];
    let found = find(text, &seen);
    for repeat in &found {
        let there = repeat.at..repeat.at + repeat.range.len();
        assert_eq!(text[repeat.range.clone()], other[there.clone()]);
        assert!(
            parts
                .iter()
                .any(|p| p.start <= there.start && there.end <= p.end)
        );
    }
    let gaps: Vec<_> = found.iter().map(|repeat| repeat.range.clone()).collect();
    (without(text, &gaps, |_| "…".into()), found)
}

#[test]
fn a_file_read_again_shows_its_ends_and_every_changed_line() {
    let old = numbered(0, 200);
    let (short, found) = folded(&old, &old, &whole(&old));
    assert_eq!(found.len(), 1);
    assert_eq!(
        short,
        format!("{}…\n{}", numbered(0, 3), numbered(196, 200))
    );

    // Changed, added and removed lines stand out with their neighbours.
    let new = old
        .replace("fn line_50() {}", "fn line_50() { changed() }")
        .replace("line_90() {}\n", "line_90() {}\nfn added() {}\n")
        .replace("fn line_150() {}\n", "");
    let (short, found) = folded(&new, &old, &whole(&old));
    assert_eq!(found.len(), 4);
    for shown in [
        "fn line_49() {}\nfn line_50() { changed() }\nfn line_51() {}\n",
        "fn line_90() {}\nfn added() {}\nfn line_91() {}\n",
        "fn line_149() {}\nfn line_151() {}\n",
    ] {
        assert!(short.contains(shown), "{short}");
    }
}

#[test]
fn only_lines_that_the_model_still_has_are_left_out() {
    let old = numbered(0, 200);
    let middle = old.find("fn line_40()").unwrap() + 3..old.find("fn line_120()").unwrap();
    let (short, _) = folded(&old, &old, std::slice::from_ref(&middle));
    // The cut line 40 is not there as a whole, so 41 is the first that is.
    for shown in [numbered(0, 43), numbered(118, 200)] {
        assert!(short.contains(&shown));
    }
    assert!(!short.contains("line_43()") && !short.contains("line_117()"));
    assert_eq!(folded(&old, &old, &[]).1, []);
}

#[test]
fn a_reference_that_saves_nothing_is_not_made() {
    let old = numbered(0, 200);
    for text in [numbered(0, 14), numbered(300, 500), "}\n".repeat(40)] {
        let (same, found) = folded(&text, &old, &whole(&old));
        assert_eq!((same, found), (text, vec![]));
    }
}

#[test]
fn the_newest_of_equal_sources_is_named_and_a_longer_one_wins() {
    let text = numbered(0, 100);
    let part = numbered(0, 60);
    let seen = |order: [(u64, &'static str); 2]| {
        let (text, part) = (&text, &part);
        let of = |name| {
            if name == "text" {
                text.as_str()
            } else {
                part.as_str()
            }
        };
        let ranges = order.map(|(_, name)| [0..of(name).len()]);
        let seen: Vec<_> = (order.iter().zip(&ranges))
            .map(|((seq, name), parts)| Seen {
                seq: *seq,
                text: of(name),
                parts,
            })
            .collect();
        find(text, &seen)
            .iter()
            .map(|repeat| repeat.of)
            .collect::<Vec<_>>()
    };
    assert_eq!(seen([(1, "text"), (2, "text")]), [2]);
    assert_eq!(seen([(1, "text"), (2, "part")]), [1]);
}

#[test]
fn many_equal_lines_take_no_time_and_any_text_is_named_exactly() {
    let same = "same line\n".repeat(40_000);
    let started = std::time::Instant::now();
    let (_, found) = folded(&same, &same, &whole(&same));
    assert_eq!(found.len(), 1);
    assert!(started.elapsed().as_secs() < 10);

    let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
    let mut roll = |sides: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % sides as u64) as usize
    };
    const LINES: [&str; 6] = [
        "한 줄\n",
        "\n",
        "}\r\n",
        "a b c d e f g\n",
        "👩‍👩‍👧‍👦 x\n",
        "last",
    ];
    let mut count = 0;
    for _ in 0..300 {
        let block: Vec<String> = (0..60).map(|n| format!("{n} {}", LINES[roll(5)])).collect();
        let mut text = |cuts: usize| {
            let mut all = String::new();
            for _ in 0..cuts {
                let from = roll(40);
                all += &block[from..from + roll(60 - from)].concat();
                all += LINES[roll(6)];
            }
            all
        };
        let (one, other) = (text(4), text(6));
        // The assertions are in `folded`.
        let found = folded(&one, &other, &whole(&other)).1;
        count += found.len();
        let mut gaps: Vec<_> = found.iter().map(|repeat| repeat.range.clone()).collect();
        assert!(psys_types::output::valid_gaps(&one, &(0..one.len()), &gaps));
        // Whatever else is left out never touches them.
        let all = crate::output::lines(&one);
        let more = all.iter().filter(|_| roll(3) > 0).cloned().collect();
        gaps.extend(beside(&one, more, &found));
        gaps.sort_by_key(|gap| gap.start);
        gaps.dedup_by(|next, gap| {
            let joined =
                next.start == gap.end && !found.iter().any(|r| r.range == *next || r.range == *gap);
            if joined {
                gap.end = next.end;
            }
            joined
        });
        assert!(psys_types::output::valid_gaps(&one, &(0..one.len()), &gaps));
    }
    assert!(count > 80, "{count}");
}
