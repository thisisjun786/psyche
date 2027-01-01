// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::output::{gaps, lines, without};

#[test]
fn what_follows_a_page_can_be_read_back() {
    let text = "one\ntwo\n";
    for rest in [
        Rest::default(),
        Rest {
            next: Some(7),
            cut: false,
        },
        Rest {
            next: None,
            cut: true,
        },
    ] {
        let whole = text.to_owned() + &ending(rest);
        assert_eq!(ended(&whole), (text, rest));
    }
    // Words of a page that only look like it.
    for text in [
        "x [More text. Next offset: 7]\n",
        "[More text. Next offset: x]\n",
    ] {
        assert_eq!(ended(text), (text, Rest::default()));
    }
}

#[test]
fn any_text_and_any_scores_leave_whole_lines_and_both_ends() {
    let mut seed = 0x2545_f491_4f6c_dd1d_u64;
    let mut roll = |sides: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % sides as u64) as usize
    };
    let pieces = [
        "한글 ",
        "👩‍👩‍👧‍👦",
        "e\u{301}",
        "words ",
        "\n",
        "\n\n",
        "# ",
        "\u{2028}",
        "\r",
        "日本",
    ];
    for _ in 0..150 {
        let mut text = String::new();
        for _ in 0..roll(3000) {
            text += &pieces[roll(pieces.len())].repeat(1 + roll(3));
        }
        let lines = lines(&text);
        let asked: Vec<_> = (0..lines.len())
            .filter(|at| !text[lines[*at].clone()].trim_end().is_empty())
            .collect();
        let scores: Vec<_> = asked.iter().map(|_| roll(100) as f32 / 100.0).collect();
        let (room, more) = (roll(8000), roll(8000));
        let shown = choose(&text, &lines, &asked, &scores, room..=room + more);
        let must = ends(lines.len());
        assert!(must.iter().zip(&shown).all(|(must, shown)| !must || *shown));
        let extra: usize = (shown.iter().zip(&must).zip(&lines))
            .filter(|((shown, must), _)| **shown && !**must)
            .map(|(_, line)| line.len())
            .sum();
        // One line, the best, can be longer than the room.
        let longest = lines.iter().map(|line| line.len()).max().unwrap_or(0);
        assert!(extra <= room + more + if longest > room { longest } else { 0 });
        let gaps = gaps(&text, &lines, shown);
        let short = without(&text, &gaps, |_| "…".into());
        let whole: std::collections::BTreeSet<_> = text.split_inclusive('\n').collect();
        assert!(
            short
                .split_inclusive('\n')
                .all(|l| l == "…\n" || whole.contains(l))
        );
    }
}

#[test]
fn the_best_line_is_shown_even_if_it_is_longer_than_the_room() {
    let long = format!("{}the answer\n", "words ".repeat(1200));
    let text = "short line\n".repeat(400) + &long + &"short line\n".repeat(400);
    let lines = lines(&text);
    let asked: Vec<_> = (0..lines.len()).collect();
    let mut scores = vec![0.1; lines.len()];
    scores[400] = 1.0;
    let shown = choose(&text, &lines, &asked, &scores, ROOM..=ROOM);
    assert!(long.len() > ROOM && shown[400]);
    assert!(shown.iter().filter(|shown| **shown).count() > 400);
    // A long line that is not the best gets no such room.
    scores[10] = 3.0;
    assert!(!choose(&text, &lines, &asked, &scores, ROOM..=ROOM)[400]);
}

#[test]
fn the_answer_wins_over_shorter_lines_and_many_answers_get_more_room() {
    // Lines that are a little worse and much shorter than a paragraph.
    let paragraph = format!("{}the answer\n", "words ".repeat(120));
    let text = "short line\n".repeat(400) + &paragraph + &"short line\n".repeat(400);
    let lines = lines(&text);
    let asked: Vec<_> = (0..lines.len()).collect();
    let mut scores: Vec<_> = asked.iter().map(|at| 0.1 + *at as f32 / 1e5).collect();
    scores[400] = 1.0;
    let chosen = |scores: &[f32]| {
        let shown = choose(&text, &lines, &asked, scores, 1000..=4000);
        let size = |(line, _): (&Range<usize>, bool)| line.len();
        let shown_bytes: usize = lines
            .iter()
            .zip(shown.clone())
            .filter(|l| l.1)
            .map(size)
            .sum();
        (shown, shown_bytes)
    };
    let (shown, bytes) = chosen(&scores);
    assert!(shown[400] && bytes < 1100, "{bytes}");
    scores.fill(0.6);
    assert!((3900..4100).contains(&chosen(&scores).1));
}
