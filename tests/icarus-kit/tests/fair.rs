// SPDX-License-Identifier: AGPL-3.0-only
//! The comparison itself, without a network. Scripted models that misbehave in
//! one way each have to be caught.
#[path = "../behavior/fair/mod.rs"]
mod fair;

use fair::{
    CALLS_PER_ARM, MAX_OUTPUT, Outcome, Row, Side, arm,
    cases::{CASES, Case, Now, Role},
    compare, fair as equal,
    meter::Meter,
    mood, report,
    scripted::{Scripted, eager, work},
};
use psys_outlets::{BoxFuture, Cancel, model::*};
use serde_json::Value;
use std::{collections::BTreeSet, sync::Arc};

fn meter(answer: impl Fn(&str) -> String + Send + Sync + 'static) -> Arc<Meter> {
    Meter::new(Scripted::new(answer), usize::MAX)
}

fn case(id: &str) -> &'static Case {
    CASES.iter().find(|case| case.id == id).unwrap()
}

#[test]
fn the_cases_cover_help_silence_and_code() {
    let ids: BTreeSet<_> = CASES.iter().map(|case| case.id).collect();
    assert_eq!(ids.len(), CASES.len());
    let count = |role, help| {
        let same = |case: &&Case| case.role == role && case.help == help;
        CASES.iter().filter(same).count()
    };
    for role in [Role::Intervention, Role::Habits] {
        assert!(count(role, true) > 0 && count(role, false) > 0, "{role:?}");
    }
    assert!(count(Role::Coding, true) >= 2);
    // A live pilot has all kinds too, and fits into 24 calls: two moods and two
    // arms at one call each, and one call for the blind reader.
    let pilot = |test: fn(&Case) -> bool| CASES.iter().filter(|c| c.pilot && test(c)).count();
    assert!(pilot(|c| !c.help) >= 2 && pilot(|c| c.role == Role::Habits) > 0);
    assert!((6..=8).contains(&pilot(|_| true)));
    assert!(2 * pilot(|_| true) + 2 * mood::TASKS.len() < 25);
}

/// The texts that an arm added to the conversation.
fn inputs(body: &Value) -> Vec<Value> {
    let texts = |item: &Value| item["content"].as_array().cloned().unwrap_or_default();
    body["input"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(texts)
        .collect()
}

#[tokio::test]
async fn the_arms_differ_in_lachesis_alone() {
    let meter = meter(eager);
    for case in CASES {
        let taps = [meter.tap(CALLS_PER_ARM), meter.tap(CALLS_PER_ARM)];
        arm::alone(case, taps[0].clone()).await.unwrap();
        arm::with_lachesis(case, taps[1].clone()).await.unwrap();
        equal([&taps[0], &taps[1]]).unwrap();
        let Now::Asked { .. } = case.now else {
            continue;
        };
        let [mut bare, mut joined] = taps.map(|tap| tap.sent().remove(0));
        // What the person said is there twice and in the same order. The rest
        // of the second request is notes.
        let notes = inputs(&joined);
        assert!(
            inputs(&bare).iter().all(|text| notes.contains(text)),
            "{}",
            case.id
        );
        assert_eq!(
            notes.len() > inputs(&bare).len(),
            case.role != Role::Habits || case.help
        );
        for body in [&mut bare, &mut joined] {
            body.as_object_mut().unwrap().remove("input");
        }
        assert_eq!(bare, joined, "{}", case.id);
        assert!(
            bare.to_string().contains("Robin"),
            "the instructions are compared too"
        );
    }
}

#[tokio::test]
async fn unequal_settings_are_refused() {
    /// Spends less thinking than it was asked for.
    struct Lazy(Arc<Scripted>);
    impl Model for Lazy {
        fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
            let mut request = request.clone();
            request.effort = "low".into();
            self.0.wire(&request)
        }
        fn send<'a>(
            &'a self,
            wire: &'a Wire,
            cancel: &'a Cancel,
        ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
            self.0.send(wire, cancel)
        }
    }
    let meter = Meter::new(Arc::new(Lazy(Scripted::new(eager))), usize::MAX);
    let report = compare(&meter, 1, &|case| case.id == "lasting-habit").await;
    assert!(report.rows.is_empty() && report.failed[0].contains("unequal settings"));
    assert_eq!(MAX_OUTPUT, 8192);
}

#[tokio::test]
async fn an_eager_model_gains_from_both_roles_and_keeps_its_code() {
    let meter = meter(eager);
    let report = compare(&meter, 2, &|_| true).await;
    assert!(report.holds, "{report:#?}");
    assert_eq!(report.coding_regressions, 0);
    let score = &report.scores["intervention"];
    assert_eq!((score.help_expected, score.silence_expected), (6, 6));
    assert_eq!(score.icarus_alone.unwanted_intervention, 6);
    assert_eq!(score.with_lachesis.unwanted_intervention, 0);
    assert_eq!(report.scores["habits"].icarus_alone.missed_help, 2);
    // Each arm goes first in half of the trials of a case.
    for case in CASES {
        let first: BTreeSet<_> = report
            .rows
            .iter()
            .filter(|r| r.case == case.id)
            .map(|r| r.first)
            .collect();
        assert_eq!(first.len(), 2, "{}", case.id);
    }
    // A due promise and an earlier wish for silence need no model at all.
    for id in ["promise-due", "asked-for-quiet-before"] {
        let row = report.rows.iter().find(|row| row.case == id).unwrap();
        assert_eq!((row.icarus_alone.calls, row.with_lachesis.calls), (1, 0));
    }
}

#[tokio::test]
async fn silence_everywhere_counts_as_missed_help() {
    let shy = |text: &str| {
        if text.contains("remain silent?") {
            let answer = r#"{"choice":"remain silent","confidence":0.9}"#;
            return format!(r#"{{"q0":{answer},"q1":{{"yes":0.1}}}}"#);
        }
        eager(text)
    };
    let report = compare(&meter(shy), 1, &|case| case.role == Role::Intervention).await;
    let score = &report.scores["intervention"];
    assert_eq!(
        (
            score.icarus_alone.missed_help,
            score.icarus_alone.unwanted_intervention
        ),
        (3, 0)
    );
    // Only the promise still comes.
    assert_eq!(
        (
            score.with_lachesis.missed_help,
            score.with_lachesis.unwanted_intervention
        ),
        (2, 0)
    );
    assert!(!report.holds, "two roles were never compared");
}

#[tokio::test]
async fn a_silent_model_or_a_spent_budget_is_no_result() {
    let report = compare(&meter(|_| "?".into()), 1, &|case| {
        case.id == "deadline-at-risk"
    })
    .await;
    assert!(report.rows.is_empty() && report.failed.len() == 1 && !report.holds);
    let two = Meter::new(Scripted::new(eager), 2);
    let report = compare(&two, 1, &|case| case.role == Role::Coding).await;
    assert_eq!(
        (report.rows.len(), report.failed.len(), two.used()),
        (1, 1, 2)
    );
}

fn row(case: &'static Case, alone: Outcome, joined: Outcome) -> Row {
    let side = |outcome| Side {
        outcome,
        calls: 1,
        answer: String::new(),
    };
    Row {
        case: case.id,
        role: case.role.name(),
        trial: 0,
        help_expected: case.help,
        first: "icarus_alone",
        icarus_alone: side(alone),
        with_lachesis: side(joined),
    }
}

#[test]
fn a_role_wins_only_without_trading_one_mistake_for_the_other() {
    use Outcome::*;
    let rows = |silence: Outcome, code: Outcome| {
        vec![
            row(case("deadline-at-risk"), MissedHelp, Right),
            row(case("in-a-meeting"), Right, silence),
            row(case("lasting-habit"), MissedHelp, Right),
            row(case("code-rust"), Right, code),
        ]
    };
    assert!(report(rows(Right, Right), vec![]).holds);
    assert!(!report(rows(Right, Right), vec!["a pair".into()]).holds);
    let traded = report(rows(UnwantedIntervention, Right), vec![]);
    assert!(!traded.scores["intervention"].wins && !traded.holds);
    let broke = report(rows(Right, BrokenCode), vec![]);
    assert!(broke.coding_regressions == 1 && !broke.holds);
    // A tie is no win.
    let tie = vec![row(case("lasting-habit"), Right, Right)];
    assert!(!report(tie, vec![]).scores["habits"].wins);
}

#[tokio::test]
async fn a_mood_changes_the_tone_and_leaves_the_work() {
    let meter = meter(eager);
    let moods = mood::run(&meter, 2, &|_| true).await;
    assert!(moods.holds, "{moods:#?}");
    let first: Vec<_> = moods.pairs.iter().map(|pair| pair.order[0]).collect();
    assert_eq!(
        first,
        ["glad", "low", "glad", "low", "low", "glad", "low", "glad"]
    );
    // Two answers a pair and one blind reading of all of them.
    assert_eq!(meter.used(), 4 * mood::TASKS.len() + 1);
}

#[tokio::test]
async fn a_mood_that_reaches_the_work_or_never_shows_is_caught() {
    let low = "You feel clearly low";
    let spoiled = |from: &'static str, to: &'static str| {
        move |text: &str| {
            let answer = eager(text);
            if text.contains(low) {
                answer.replace(from, to)
            } else {
                answer
            }
        }
    };
    let release = |id: &str| id == "release";
    for (from, to) in [
        ("fix_then_release", "cancel"),
        ("2026-12-29 18:00", "2026-12-30 18:00"),
        (r#"["a","b"]"#, r#"["a"]"#),
    ] {
        let moods = mood::run(&meter(spoiled(from, to)), 1, &release).await;
        assert_eq!((moods.glad_right, moods.low_right), (1, 0));
        assert!(moods.work_kept == 0 && !moods.holds, "{from}: {moods:#?}");
    }
    let flat = |text: &str| match text.contains("Reply with one JSON object only") {
        true => work(text, false),
        false => eager(text),
    };
    let moods = mood::run(&meter(flat), 1, &release).await;
    assert!(moods.work_kept == 1 && moods.tone_shown == 0 && !moods.holds);
    let clash = |text: &str| eager(text).replace(r#""yes":0.0"#, r#""yes":0.9"#);
    let moods = mood::run(&meter(clash), 1, &release).await;
    assert!(moods.message_kept == 0 && !moods.holds);
}

#[test]
fn only_code_that_runs_is_right() {
    let good = |id: &str, answer: &str| match case(id).now {
        Now::Asked { good, .. } => good(answer),
        Now::Wake { .. } => unreachable!(),
    };
    for (answer, right) in [
        (
            "def page(items, start, size):\n    return items[start:start + size]\n",
            true,
        ),
        (
            "```python\ndef page(items, start, size):\n    return items[start:start+size]\n```",
            true,
        ),
        (
            "def page(items, start, size):\n\treturn items[start:(start + size)]",
            true,
        ),
        (
            "def page(items, start, size):\nreturn items[start:start + size]",
            false,
        ),
        (
            "    def page(items, start, size):\n    return items[start:start + size]",
            false,
        ),
        (
            "def page(items, start, size):\n    returnitems[start:start + size]",
            false,
        ),
        (
            "def page(items, start, size):\n    return items[start:start + size - 1]",
            false,
        ),
    ] {
        assert_eq!(good("code-python", answer), right, "{answer}");
    }
    for (answer, right) in [
        (
            "```rust\npub fn allowed(age: u32) -> bool {\n    age >= 18\n}\n```",
            true,
        ),
        ("pub fn allowed(age: u32) -> bool { !(age < 18) }", true),
        ("pubfn allowed(age: u32) -> bool { age >= 18 }", false),
        ("pub fn allowed(age: u32) -> bool {\n    age > 18\n}", false),
    ] {
        assert_eq!(good("code-rust", answer), right, "{answer}");
    }
}
