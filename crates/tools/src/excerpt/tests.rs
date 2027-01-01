// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use psys_outlets::BoxFuture;
use std::sync::Mutex;

type Answer = fn(&[String]) -> Option<Vec<f32>>;

/// Remembers what it was asked.
struct Fixed(Answer, Mutex<Vec<RelevanceRequest>>);

impl Relevance for Fixed {
    fn name(&self) -> &str {
        "fixed"
    }
    fn score<'a>(
        &'a self,
        request: &'a RelevanceRequest,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Option<Vec<f32>>> {
        self.1.lock().unwrap().push(request.clone());
        Box::pin(async move { self.0(&request.items) })
    }
}

fn find(items: &[String]) -> Option<Vec<f32>> {
    let score = |item: &String| if item.contains("needle") { 0.9 } else { 0.1 };
    Some(items.iter().map(score).collect())
}

/// What the model gets for this page, and what the scorer was asked.
fn cut(answer: Answer, text: &str, offset: usize, rest: Rest) -> (String, Vec<RelevanceRequest>) {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .build()
        .unwrap();
    let scorer = Arc::new(Fixed(answer, Mutex::default()));
    let reader = Reader {
        scorer: scorer.clone(),
        runtime: runtime.handle().clone(),
        url: "https://docs.example/guide?token=private#part".into(),
        about: "Where is the needle?".into(),
        offset,
    };
    let mut out = format!("{text}{}", note(rest));
    reader.cut(&mut out, text.len(), &AtomicBool::new(false));
    let asked = scorer.1.lock().unwrap().clone();
    (out, asked)
}

fn guide() -> String {
    let mut text = String::from("Guide\nby someone\n\n");
    for chapter in 0..40 {
        text += &format!("## Chapter {chapter}\n\n");
        for line in 0..30 {
            text += &format!("Ordinary words of chapter {chapter}, line {line}, 그리고 더.\n");
        }
        if chapter == 27 {
            text += "The needle is in the third drawer.\n";
        }
    }
    text + "\nThe end\n"
}

#[test]
fn a_long_page_shrinks_to_what_was_asked_and_names_the_rest() {
    let text = guide();
    let (short, asked) = cut(find, &text, 11, Rest::default());
    assert!(short.len() * 4 < text.len(), "{}", short.len());
    for kept in [
        "Guide\nby someone",
        "## Chapter 27",
        "third drawer",
        "The end",
    ] {
        assert!(short.contains(kept), "{kept}");
    }
    // A named range is what the next call reads.
    let marks = short.split("[… lines ").skip(1);
    for mark in marks {
        let (range, after) = mark.split_once(" …]\n").unwrap();
        let (from, to) = range.split_once('-').unwrap();
        let (from, to): (usize, usize) = (from.parse().unwrap(), to.parse().unwrap());
        assert!(from <= to);
        let next = text.lines().nth(to + 1 - 11);
        assert_eq!(after.lines().next(), next);
    }
    let [request] = &asked[..] else {
        panic!("one request")
    };
    assert_eq!(request.source, "https://docs.example/guide");
    assert!(request.probe.contains("Where is the needle?"));
    assert!(request.items.iter().all(|item| !item.is_empty()));
}

#[test]
fn an_excerpt_of_a_part_does_not_offer_its_end_as_the_next_page() {
    let rest = Rest {
        next: Some(9000),
        cut: false,
    };
    let (short, _) = cut(find, &guide(), 1, rest);
    assert!(short.contains("[… lines ") && !short.contains("Next offset"));
    assert!(short.ends_with("[Not searched: the text from line 9000 on.]\n"));
}

#[test]
fn without_scores_the_page_is_the_ordinary_one() {
    let text = guide().repeat(2);
    let rest = Rest {
        next: Some(9000),
        cut: false,
    };
    let answers: [Answer; 5] = [
        |_| None,
        |_| Some(vec![0.5]),
        |_| Some(vec![]),
        |items| Some(vec![f32::NAN; items.len() + 1]),
        |_| panic!("a broken scorer"),
    ];
    for answer in answers {
        let (out, asked) = cut(answer, &text, 1, rest);
        assert_eq!(out, page(&text, 1, rest));
        assert_eq!(asked.len(), 1);
    }
    // Nobody is asked about a short page.
    let (out, asked) = cut(find, "a needle\n", 1, rest);
    assert_eq!(out, "a needle\n[More text. Next offset: 9000]\n");
    assert!(asked.is_empty());
    // One line without an end cannot be chosen from.
    let (out, _) = cut(find, &"needle ".repeat(20_000), 1, Rest::default());
    assert!(out.contains("[Line cut.]") && out.len() < PAGE + 200);
}

#[test]
fn a_stopped_call_does_not_wait_for_scores() {
    struct Never;
    impl Relevance for Never {
        fn name(&self) -> &str {
            "never"
        }
        fn score<'a>(
            &'a self,
            _: &'a RelevanceRequest,
            _: &'a Cancel,
        ) -> BoxFuture<'a, Option<Vec<f32>>> {
            Box::pin(std::future::pending())
        }
    }
    let runtime = tokio::runtime::Builder::new_multi_thread().build().unwrap();
    let reader = Reader {
        scorer: Arc::new(Never),
        runtime: runtime.handle().clone(),
        url: "https://docs.example/".into(),
        about: "x".into(),
        offset: 1,
    };
    let (text, started) = (guide(), Instant::now());
    let mut out = text.clone() + &note(Rest::default());
    reader.cut(&mut out, text.len(), &AtomicBool::new(true));
    assert_eq!(out, page(&text, 1, Rest::default()));
    assert!(started.elapsed() < Duration::from_secs(2));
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
