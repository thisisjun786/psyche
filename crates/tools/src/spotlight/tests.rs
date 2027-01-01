// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::output::{HEAD, TAIL, is_error};
use psys_outlets::BoxFuture;
use psys_types::output::{fit_gaps, parts, valid_gaps};
use std::sync::Mutex;

/// A small generator with a fixed seed, so that a failure repeats.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % sides as u64) as usize
    }

    fn text(&mut self, lines: usize) -> String {
        const PIECES: [&str; 14] = [
            "plain words ",
            "ERROR ",
            "경고 없음 ",
            "warning: unused ",
            "실패",
            "# heading ",
            "日本語",
            "👩‍👩‍👧‍👦",
            "e\u{301}",
            "\0",
            "\t",
            "\r",
            "\u{2028}",
            "x",
        ];
        let mut text = String::new();
        for _ in 0..lines {
            for _ in 0..self.roll(9) {
                // Errors are rare enough to leave something to fold.
                let piece = self.roll(PIECES.len() + 60);
                text.push_str(PIECES.get(piece).unwrap_or(&"some ordinary output, "));
            }
            text.push_str(["\n", "\n", "\n", "\r\n", "\n\n"][self.roll(5)]);
        }
        if self.roll(2) == 0 {
            text.push_str("no line end 끝");
        }
        text
    }
}

/// Answers with `reply` and remembers what it was asked.
struct Scorer {
    reply: Box<dyn Fn(usize) -> Option<Vec<f32>> + Send + Sync>,
    asked: Mutex<Vec<RelevanceRequest>>,
}

impl Scorer {
    fn new(reply: impl Fn(usize) -> Option<Vec<f32>> + Send + Sync + 'static) -> Self {
        Self {
            reply: Box::new(reply),
            asked: Mutex::default(),
        }
    }

    fn count(&self) -> usize {
        self.asked.lock().unwrap().len()
    }
}

impl Relevance for Scorer {
    fn name(&self) -> &str {
        "scripted"
    }

    fn score<'a>(
        &'a self,
        request: &'a RelevanceRequest,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Option<Vec<f32>>> {
        self.asked.lock().unwrap().push(request.clone());
        Box::pin(async { (self.reply)(request.items.len()) })
    }
}

fn focus() -> Focus {
    Focus {
        task: "Find the port.".into(),
        ..Focus::default()
    }
}

const GREP: (&str, &str) = ("grep", r#"{"pattern":"port"}"#);

async fn folded(
    scorer: Option<&dyn Relevance>,
    call: (&str, &str),
    text: &str,
) -> Vec<Range<usize>> {
    let gaps = fold(scorer, call, text, &focus(), &Cancel::default()).await;
    gaps.unwrap_or_default()
}

fn check(text: &str, gaps: &[Range<usize>], log: bool) {
    let whole = 0..text.len();
    assert!(valid_gaps(text, &whole, gaps));
    let mut fitted = gaps.to_vec();
    fit_gaps(text, &whole, &mut fitted);
    assert_eq!(fitted, gaps);
    let lines: Vec<_> = text.split_inclusive('\n').collect();
    // In other output errors stay unless they would fill the room alone.
    let ranges = crate::output::lines(text);
    let mut errors = vec![false; ranges.len()];
    show_errors(text, &ranges, &mut errors);
    let all = ranges.iter().zip(errors).filter(|(_, error)| *error);
    let log = log || all.map(|(line, _)| line.len()).sum::<usize>() <= ROOM;
    let mut from = 0;
    for (at, line) in lines.iter().enumerate() {
        let hidden = gaps
            .iter()
            .any(|gap| gap.start < from + line.len() && from < gap.end);
        let whole = !hidden
            || gaps
                .iter()
                .any(|gap| gap.start <= from && from + line.len() <= gap.end);
        assert!(whole, "a gap cuts line {at}");
        let kept = at < HEAD || at + TAIL >= lines.len() || log && is_error(line);
        assert!(!(kept && hidden), "line {at} {line:?}");
        from += line.len();
    }
    // The gaps and what is left between them are the whole text again.
    let mut pieces = parts(&whole, gaps);
    pieces.extend(gaps.iter().cloned());
    pieces.sort_by_key(|piece| piece.start);
    let joined: String = pieces.into_iter().map(|piece| &text[piece]).collect();
    assert_eq!(joined, text);
    if !gaps.is_empty() {
        let saved: usize = gaps.iter().map(|gap| tokens(&text[gap.clone()])).sum();
        assert!(saved >= output::LEAST_SAVED + gaps.len() * MARK);
    }
}

#[tokio::test]
async fn any_text_and_any_scores_keep_errors_both_ends_and_every_byte() {
    let mut dice = Dice(0x51f0_7a3b_9e37_79b9);
    let (mut shorter, mut several) = (0, 0);
    for round in 0..80 {
        let lines = dice.roll(500);
        let text = dice.text(lines);
        let seed = dice.roll(usize::MAX) as u64 | 1;
        let flat = round % 5 == 0;
        let scorer = Scorer::new(move |count| {
            let mut dice = Dice(seed);
            let score = |_| {
                if flat {
                    0.5
                } else {
                    dice.roll(1001) as f32 / 1000.0
                }
            };
            Some((0..count).map(score).collect())
        });
        for call in [GREP, ("shell", r#"{"command":"cargo test"}"#)] {
            let gaps = folded(Some(&scorer), call, &text).await;
            check(&text, &gaps, call != GREP);
            shorter += usize::from(!gaps.is_empty());
            several += usize::from(gaps.len() > 1);
        }
    }
    assert!(shorter > 60 && several > 45, "{shorter} {several}");
}

#[tokio::test]
async fn no_score_leaves_what_this_computer_can_do_alone() {
    let mut dice = Dice(0x0dd5_eed5_1234_5678);
    type Reply = fn(usize) -> Option<Vec<f32>>;
    let bad: [Reply; 5] = [
        |_| None,
        |count| Some(vec![0.5; count + 1]),
        |_| Some(vec![]),
        |count| Some(vec![f32::NAN; count]),
        |count| Some(vec![1.5; count]),
    ];
    for _ in 0..5 {
        let text = dice.text(400);
        for reply in bad {
            let scorer = Scorer::new(reply);
            for call in [GREP, ("shell", r#"{"command":"cargo test"}"#)] {
                let alone = folded(None, call, &text).await;
                let gaps = folded(Some(&scorer), call, &text).await;
                check(&text, &gaps, call != GREP);
                if text.len() <= psys_types::output::VIEW {
                    assert_eq!(gaps, alone);
                }
            }
        }
    }
}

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

#[tokio::test(start_paused = true)]
async fn a_silent_scorer_costs_five_seconds_and_a_huge_text_none() {
    let text = "port 80 is open\n".repeat(2000);
    let started = tokio::time::Instant::now();
    assert!(folded(Some(&Never), GREP, &text).await.is_empty());
    assert_eq!(started.elapsed(), WAIT);

    // More than one view holds, so both ends show without any score.
    let long = "port 80 is open\n".repeat(4000);
    let gaps = folded(Some(&Never), GREP, &long).await;
    let left = psys_types::output::kept(&(0..long.len()), &gaps);
    assert!(!gaps.is_empty() && left <= psys_types::output::VIEW);
    assert!(
        !gaps
            .iter()
            .any(|gap| gap.start == 0 || gap.end == long.len())
    );

    let scorer = Scorer::new(|count| Some(vec![0.5; count]));
    let huge = "port 80 is open\n".repeat(MOST / 16 + 1);
    check(&huge, &folded(Some(&scorer), GREP, &huge).await, true);
    assert_eq!(scorer.count(), 0);
}

#[tokio::test]
async fn only_long_output_that_nobody_needs_exactly_is_scored() {
    let scorer = Scorer::new(|count| Some((0..count).map(|at| at as f32 / count as f32).collect()));
    let text = "a line of some file\n".repeat(1000);
    let shell = |command: &str| serde_json::json!({"command":command}).to_string();
    let whole = [
        ("read", r#"{"path":"a"}"#.to_owned()),
        ("edit", "{}".into()),
        ("write", "{}".into()),
        ("web_fetch", "{}".into()),
        ("task_output", "{}".into()),
        ("look_back", "{}".into()),
        ("delegate", "{}".into()),
        ("shell", "not JSON".into()),
        ("shell", shell("cat a")),
        ("shell", shell("git diff")),
        ("shell", shell("gh pr view 3")),
    ];
    for (tool, args) in &whole {
        assert!(tokens(&text) < output::WHOLE);
        assert!(folded(Some(&scorer), (tool, args), &text).await.is_empty());
    }
    assert!(folded(Some(&scorer), GREP, &text[..8000]).await.is_empty());
    assert_eq!(scorer.count(), 0);

    for call in [GREP, ("mail__list", "{}"), ("shell", &shell("./report"))] {
        assert!(!folded(Some(&scorer), call, &text).await.is_empty());
    }
    // A log that went well needs no scorer.
    let log = "   Compiling a crate\n".repeat(1000);
    let test = shell("cargo test");
    assert!(
        !folded(Some(&scorer), ("shell", &test), &log)
            .await
            .is_empty()
    );
    assert_eq!(scorer.count(), 3);
    let asked = scorer.asked.lock().unwrap();
    assert_eq!(asked[0].focus, focus());
    assert!(asked[2].source.contains("./report"));
}

#[tokio::test]
async fn a_file_is_scored_only_for_a_reader_who_said_what_it_is_about() {
    let args = r#"{"path":"app.log","about":"the port"}"#;
    let text: String = (0..2500)
        .map(|n| format!("step {n} copied one asset\n"))
        .collect();
    let scorer = Scorer::new(|count| Some((0..count).map(|n| (n == 1500) as u8 as f32).collect()));
    let call = ("read", args);
    let gaps = folded(Some(&scorer), call, &text).await;
    check(&text, &gaps, false);
    let short = output::without(&text, &gaps, |_| "…".into());
    assert!(short.contains("step 1500 ") && short.len() < 2 * ROOM);
    {
        let asked = scorer.asked.lock().unwrap();
        assert_eq!(asked[0].focus.intent, "the port");
        assert_eq!(asked[0].focus.task, focus().task);
        assert!(asked[0].probe.contains("the port") && asked[0].source.contains("app.log"));
    }

    // A short file stays whole, and so does one that nobody asked about.
    assert!(
        folded(Some(&scorer), call, &text[..SHORT - 1])
            .await
            .is_empty()
    );
    assert_eq!(ordinary(args, &text[..SHORT - 1]), None);
    for args in [r#"{"path":"app.log"}"#, r#"{"path":"app.log","about":" "}"#] {
        assert!(
            folded(Some(&scorer), ("read", args), &text)
                .await
                .is_empty()
        );
        assert_eq!(ordinary(args, &text), None);
    }
    assert_eq!(scorer.count(), 1);

    // Without scores nothing is hidden, not even where other output shows its ends.
    let long = text.repeat(3);
    assert!(long.len() > psys_types::output::VIEW && long.len() < MOST);
    for scorer in [None, Some(&Scorer::new(|_| None) as &dyn Relevance)] {
        let gaps = fold(scorer, call, &long, &focus(), &Cancel::default()).await;
        assert_eq!(gaps, None);
    }
    let page = ordinary(args, &long).unwrap();
    let (kept, next) = page.split_at(page.rfind('\n').unwrap() + 1);
    assert!(long.starts_with(kept) && kept.lines().count() == 2000);
    assert_eq!(next, "[next offset: 2001]");
    // That page is what a worker without a scorer sends, so it stays.
    assert_eq!(ordinary(args, &page), None);
    let limited = r#"{"path":"app.log","about":"the port","offset":9,"limit":1000}"#;
    assert!(
        ordinary(limited, &long)
            .unwrap()
            .ends_with("[next offset: 1009]")
    );
}

#[tokio::test]
async fn warnings_of_a_build_that_went_well_stay() {
    let mut log = "   Compiling a crate\n".repeat(300);
    log += "warning: unused variable: `port`\n --> src/main.rs:7:9\n  |\n7 | let port = 1;\n\n";
    log += &"   Compiling a crate\n".repeat(300);
    let call = ("shell", r#"{"command":"cargo clippy"}"#);
    let gaps = folded(None, call, &log).await;
    let short = output::without(&log, &gaps, |_| "…".into());
    assert!(short.contains("src/main.rs:7:9\n  |\n7 | let port = 1;"));
    assert!(short.len() < log.len() / 10, "{short}");
}

#[tokio::test]
async fn a_failed_run_keeps_all_but_its_successes_and_asks_nobody() {
    let filler = "   Compiling a crate\n".repeat(300);
    let call = ("shell", r#"{"command":"npx jest 2>&1; echo $?"}"#);
    let scorer = Scorer::new(|count| Some(vec![0.5; count]));
    for failure in [
        "FAIL src/sum.test.js\n  ✕ adds (2 ms)\n\n    Expected: 4\n    Received: 3\n",
        "test sum ... FAILED\n\nDiff < left / right >:\n<4\n>3\n",
        "thread 'sum' panicked at src/lib.rs:3:5:\n",
        "Tests: 1 failed, 20 passed\n",
        "error[E0382]: borrow of moved value\n",
        "src/a.ts(1,2): error TS2322: Type\n",
    ] {
        let log = format!("{filler}{failure}{filler}");
        assert!(folded(None, call, &log).await.is_empty(), "{failure}");
        assert!(folded(Some(&scorer), call, &log).await.is_empty());
        let passed = "test one::more ... ok\n".repeat(200);
        let log = format!("{passed}{log}{passed}");
        for scorer in [None, Some(&scorer as &dyn Relevance)] {
            let gaps = folded(scorer, call, &log).await;
            let short = output::without(&log, &gaps, |_| String::new());
            assert!(short.contains(&format!("{filler}{failure}{filler}")));
            assert!(short.len() + 8000 < log.len(), "{failure}");
        }
    }
    assert_eq!(scorer.count(), 0);
    for fine in [
        "test result: ok. 20 passed; 0 failed; 0 ignored\n",
        "  ✓ reports 3 failed logins\n",
        "test an_error ... ok\n",
    ] {
        let log = format!("{filler}{fine}{filler}");
        assert!(!folded(None, call, &log).await.is_empty(), "{fine}");
    }
}

#[tokio::test]
async fn paths_only_change_their_order() {
    let mut dice = Dice(0xfeed_beef_0000_0001);
    for _ in 0..60 {
        let count = PATHS + dice.roll(400);
        let text: String = (0..count).map(|n| format!("src/경로/{n}.rs\n")).collect();
        let seed = dice.roll(usize::MAX) as u64 | 1;
        let scorer = Scorer::new(move |count| {
            let mut dice = Dice(seed);
            Some((0..count).map(|_| dice.roll(11) as f32 / 10.0).collect())
        });
        let found = order(&scorer, "{}", &text, &focus(), &Cancel::default()).await;
        let found = found.unwrap();
        let paths = found.strip_prefix(ORDERED).unwrap();
        let (mut before, mut after): (Vec<_>, Vec<_>) =
            (text.lines().collect(), paths.lines().collect());
        assert_ne!(before, after);
        before.sort_unstable();
        after.sort_unstable();
        assert_eq!(before, after);
    }
    let text = "src/a.rs\n".repeat(PATHS);
    let ask = async |scorer: &dyn Relevance, text: &str, focus: &Focus| {
        order(scorer, "{}", text, focus, &Cancel::default()).await
    };
    let fine = Scorer::new(|count| Some(vec![0.5; count]));
    assert!(ask(&fine, &text, &focus()).await.is_some());
    assert!(ask(&fine, &text, &Focus::default()).await.is_none());
    assert!(ask(&fine, &text[9..], &focus()).await.is_none());
    assert!(ask(&fine, &text.repeat(700), &focus()).await.is_none());
    // The list says that it is not complete.
    for text in [
        format!("{text}[Skipped 3 unreadable paths]\n"),
        format!("[Partial output: 120 s time limit reached]\n{text}"),
    ] {
        assert!(ask(&fine, &text, &focus()).await.is_none());
    }
    assert_eq!(fine.count(), 1);
    assert!(ask(&Scorer::new(|_| None), &text, &focus()).await.is_none());
}

#[tokio::test]
async fn json_without_line_ends_keeps_the_record_that_matters() {
    let record = |n: usize| {
        let title = if n == 777 {
            "needle 바늘"
        } else {
            "ordinary 기록"
        };
        format!(
            r#"{{"number":{n},"title":"{title}","body":"{}"}},"#,
            "words ".repeat(20)
        )
    };
    let text: String = (0..1200).map(record).collect();
    let scorer = Scorer::new(|count| Some(vec![0.1; count]));
    let call = ("tracker__list", "{}");
    folded(Some(&scorer), call, &text).await;
    let items = scorer.asked.lock().unwrap()[0].items.clone();
    assert!(items.iter().all(|item| item.len() <= 2 * PIECE + 4));
    let at = items
        .iter()
        .position(|item| item.contains("needle"))
        .unwrap();
    let scorer = Scorer::new(move |count| {
        Some(
            (0..count)
                .map(|n| if n == at { 1.0 } else { 0.1 })
                .collect(),
        )
    });
    let gaps = folded(Some(&scorer), call, &text).await;
    let short = output::without(&text, &gaps, |_| "…".into());
    assert!(
        short.contains("needle 바늘") && short.len() < 2 * ROOM,
        "{}",
        short.len()
    );
    assert!(valid_gaps(&text, &(0..text.len()), &gaps));
}

#[tokio::test]
async fn a_word_that_stands_on_every_line_is_no_error_to_keep() {
    let line = |n: usize| format!("src/{n}.rs:{n}: return Err(Error::Failed)\n");
    let text: String = (0..900).map(line).collect();
    let scorer = Scorer::new(|count| Some((0..count).map(|n| (n == 500) as u8 as f32).collect()));
    let gaps = folded(Some(&scorer), GREP, &text).await;
    let short = output::without(&text, &gaps, |_| "…".into());
    assert!(short.contains("src/500.rs") && short.len() < 2 * ROOM);
}

#[tokio::test]
async fn a_long_line_at_an_end_does_not_push_out_the_short_ones() {
    let long = "words, ".repeat(3000) + "\n";
    let text = format!("first\n{long}third\nbody\nbody\nfourth last\n{long}second last\nlast\n");
    let scorer = Scorer::new(|count| Some((0..count).map(|n| (n == 50) as u8 as f32).collect()));
    let gaps = folded(Some(&scorer), GREP, &text).await;
    let short = output::without(&text, &gaps, |_| "…".into());
    for line in ["first", "third", "fourth last", "second last", "last"] {
        assert!(short.lines().any(|shown| shown == line), "{line}");
    }
    assert!(short.len() < 2 * ROOM);
}

#[tokio::test]
async fn a_long_warning_of_a_log_stays_whole_with_its_explanation() {
    let warning = format!(
        "warning: {}the target is crates/late\n",
        "words, ".repeat(2000)
    );
    let notes: String = (0..6)
        .map(|n| format!("  note {n} explains it\n"))
        .collect();
    let body: String = (0..900).map(|n| format!("step {n} went on\n")).collect();
    let text = format!("{body}{warning}{notes}\n{body}");
    let call = ("shell", r#"{"command":"cargo build"}"#);
    let scorer = Scorer::new(|count| Some(vec![0.1; count]));
    let gaps = folded(Some(&scorer), call, &text).await;
    let short = output::without(&text, &gaps, |_| "…".into());
    assert!(
        !gaps.is_empty() && short.contains(&(warning + &notes)),
        "{short}"
    );
}

#[tokio::test]
async fn a_page_about_something_falls_back_to_the_ordinary_one() {
    let args = r#"{"path":"notes.txt","about":"the port"}"#;
    let call = ("read", args);
    // Many short lines go past an ordinary page long before they fill a score.
    let short = "x\n".repeat(DEFAULT_LIMIT + 50);
    // Long lines fill more than one score within an ordinary page.
    let wide = format!("{}\n", "y".repeat(200)).repeat(DEFAULT_LIMIT) + "[next offset: 2001]";
    assert!(short.len() < SHORT && wide.len() > MOST);
    for text in [&short, &wide] {
        let silent = Scorer::new(|_| None);
        let none = fold(Some(&silent), call, text, &focus(), &Cancel::default()).await;
        assert_eq!(none, None);
    }
    let page = ordinary(args, &short).unwrap();
    assert_eq!(
        page,
        format!("{}[next offset: 2001]", "x\n".repeat(DEFAULT_LIMIT))
    );
    assert_eq!(ordinary(args, &wide), None);

    // With scores the far end of a wide page still says where to go on.
    let scorer = Scorer::new(|count| Some((0..count).map(|n| (n % 50) as f32 / 50.0).collect()));
    let gaps = fold(Some(&scorer), call, &wide, &focus(), &Cancel::default()).await;
    let gaps = gaps.unwrap();
    assert!(valid_gaps(&wide, &(0..wide.len()), &gaps));
    let last = gaps.last().unwrap();
    assert_eq!(&wide[last.end..], "[next offset: 2001]");
    assert_eq!(scorer.count(), 1);
}
