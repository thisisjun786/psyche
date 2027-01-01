// SPDX-License-Identifier: AGPL-3.0-only
use super::*;

/// A small generator with a fixed seed, so that a failure repeats.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % sides as u64) as usize
    }

    fn pick<'a>(&mut self, from: &[&'a str]) -> &'a str {
        from[self.roll(from.len())]
    }

    fn text(&mut self) -> String {
        const PIECES: [&str; 22] = [
            "error",
            "error[E0308]: ",
            "실패",
            "ok",
            "test a::b ... ok",
            "Compiling ",
            "日本語",
            "👩‍👩‍👧‍👦",
            "🇰🇷",
            "e\u{301}",
            "\u{202e}",
            "\0",
            "\t",
            "  ",
            "\r",
            "\r\n",
            "\n",
            "\n",
            "\n\n",
            "\u{2028}",
            "FAILED",
            "글자",
        ];
        let mut text = String::new();
        for _ in 0..self.roll(400) {
            let piece = self.pick(&PIECES);
            for _ in 0..=self.roll(4) {
                text.push_str(piece);
            }
        }
        text
    }
}

const KINDS: [Kind; 5] = [
    Kind::Log,
    Kind::Report,
    Kind::Edit,
    Kind::Diff,
    Kind::PullRequest,
];

#[test]
fn no_text_breaks_a_fold_and_no_fold_hides_an_error_or_an_end() {
    let mut dice = Dice(0x9e37_79b9_7f4a_7c15);
    let mut folded = 0;
    for round in 0..800 {
        let text = dice.text();
        let kind = KINDS[dice.roll(KINDS.len())];
        let gaps = fold(kind, false, &text);
        assert!(fold(kind, true, &text).is_empty());
        if kind != Kind::Log && tokens(&text) <= WHOLE {
            assert!(gaps.is_empty(), "{round}");
        }
        // Whole lines, in order, apart from each other.
        let mut end = None;
        for gap in &gaps {
            assert!(gap.start < gap.end && Some(gap.start) > end, "{round}");
            assert!(gap.start == 0 || text[..gap.start].ends_with('\n'));
            assert!(gap.end == text.len() || text[..gap.end].ends_with('\n'));
            end = Some(gap.end);
        }
        let lines: Vec<_> = text.split_inclusive('\n').collect();
        let mut from = 0;
        for (at, line) in lines.iter().enumerate() {
            let hidden = gaps.iter().any(|gap| gap.contains(&from));
            from += line.len();
            let kept = at < HEAD || at + TAIL >= lines.len() || is_error(line);
            assert!(!(kept && hidden), "{round}: line {at} {line:?}");
        }
        let short = without(&text, &gaps, |_| "[left out]".into());
        if gaps.is_empty() {
            assert_eq!(short, text);
        } else {
            folded += 1;
            assert!(tokens(&text) >= tokens(&short) + LEAST_SAVED / 2);
        }
    }
    assert!(folded > 50, "{folded}");
}

fn log(passed: usize) -> String {
    let mut log = String::from(
        "   Compiling app v0.1.0\n    Finished test profile\n     Running unittests\n",
    );
    for n in 0..passed {
        log += &format!("test parser::error_case_{n} ... ok\n");
    }
    log += "thread 'parser::nested' panicked at src/parser.rs:42:9:\n";
    log += "  left: 3\n right: 4\n\n";
    for n in 0..passed {
        log += &format!("test lexer::case_{n} ... ok\n");
    }
    log + "failures:\n    parser::nested\n\ntest result: FAILED. 1 failed\n"
}

#[test]
fn a_long_log_shrinks_to_its_error_and_both_ends() {
    let log = log(300);
    let gaps = fold(Kind::Log, false, &log);
    let short = without(&log, &gaps, |gap| {
        format!("[{} lines left out]", log[gap.clone()].lines().count())
    });
    assert!(tokens(&short) * 5 < tokens(&log), "{short}");
    for kept in [
        "Compiling app",
        "src/parser.rs:42:9",
        "  left: 3\n right: 4",
        "[299 lines left out]",
        "test result: FAILED",
    ] {
        assert!(short.contains(kept), "{kept}\n{short}");
    }
}

#[test]
fn short_failed_and_written_text_stays_whole() {
    assert!(fold(Kind::Log, false, &log(8)).is_empty());
    let long = log(300);
    assert!(fold(Kind::Log, true, &long).is_empty());
    for kind in &KINDS[1..] {
        assert!(fold(*kind, false, &long).is_empty(), "{kind:?}");
    }
    let huge = "A sentence that somebody wrote.\n".repeat(5000);
    for kind in &KINDS[1..] {
        let gaps = fold(*kind, false, &huge);
        assert_eq!(gaps.len(), 1, "{kind:?}");
        let short = without(&huge, &gaps, |_| String::new());
        assert!(tokens(&short) > WHOLE * 9 / 10 && tokens(&short) <= WHOLE + 1);
    }
    let same = "error: again\n".repeat(500);
    assert!(fold(Kind::Log, false, &same).is_empty());
}

#[test]
fn a_passed_test_is_no_error_whatever_its_name() {
    for line in [
        "error: x",
        "AssertionError: x",
        "2 tests FAILED",
        "빌드 실패",
        "a: No such file",
    ] {
        assert!(is_error(line), "{line}");
    }
    for line in [
        "test error::fatal ... ok",
        "✓ handles a failure (3 ms)",
        "Compiling terror v1",
        "",
    ] {
        assert!(!is_error(line), "{line}");
    }
}

#[test]
fn a_failed_log_loses_only_what_went_well() {
    let build: String = (0..200)
        .map(|n| format!("   Compiling part-{n} v1.{n}.0 (/repo/part-{n})\n"))
        .collect();
    let tap: String = (0..200).map(|n| format!("ok {n} - a port\n")).collect();
    let hosts = "ok but the port is wrong\nok 3 of 4 hosts failed\n";
    let log = build + hosts + &tap + &log(200);
    let gaps = fold_failed(&log);
    let short = without(&log, &gaps, |_| "…".into());
    assert!(short.len() * 10 < log.len(), "{short}");
    assert!(!short.contains(" - a port"));
    let went_well = |line: &&str| {
        line.trim_start().starts_with("Compiling ")
            || line.ends_with(" ... ok")
            || line.ends_with(" - a port")
    };
    for line in log.lines().filter(|line| !went_well(line)) {
        assert!(short.lines().any(|shown| shown == line), "{line}");
    }
    assert!(fold_failed("test a ... ok\ntest b ... FAILED\n").is_empty());
}

#[test]
fn a_log_tells_its_failures_first_then_its_result_then_other_errors() {
    let log = "\
building
warning: unused import

test a::works ... ok
test a::breaks ... FAILED

routine output
thread 'a::breaks' panicked at src/a.rs:3:5:
assertion failed: left == right

more routine output
test result: FAILED. 1 passed; 1 failed
";
    let parts: Vec<_> = telling(log).into_iter().map(|part| &log[part]).collect();
    let at = |words: &str| {
        let found = parts.iter().position(|part| part.contains(words));
        found.unwrap_or_else(|| panic!("{words}: {parts:#?}"))
    };
    assert!(at("a::breaks ... FAILED") < at("test result:"));
    assert!(at("test result:") < at("unused import"));
    assert!(at("assertion failed") < parts.len());
    assert!(!parts.iter().any(|part| part.contains("more routine")));
    assert!(telling("all is well\nand stays so\n").is_empty());

    // Any text gives whole characters and no byte twice.
    let mut dice = Dice(0x51ab_90fe_2277_0c0d);
    for _ in 0..300 {
        let text = dice.text();
        let mut parts = telling(&text);
        parts.sort_by_key(|part| part.start);
        assert!(parts.windows(2).all(|two| two[0].end <= two[1].start));
        assert!(parts.into_iter().all(|part| text.get(part).is_some()));
    }
}
