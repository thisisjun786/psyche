// SPDX-License-Identifier: AGPL-3.0-only
//! Reminders for unattended work. Each run is a script of tool names, where
//! `answer` ends a turn. `read_limited` is the fixture's failing tool.
use super::*;
use psys_runtime::WorkGuards;
use std::sync::Mutex;

const CHECK: &str = "Files changed after the last successful check.";
const PIVOT: &str = "The read_limited tool failed 3 times in a row.";

struct Steps {
    steps: &'static [&'static str],
    sent: Mutex<Vec<Wire>>,
}

impl Model for Steps {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        common::render(request)
    }

    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async move {
            let mut sent = self.sent.lock().unwrap();
            // Several names joined by a plus run as one parallel batch.
            let step = self.steps[sent.len()];
            let mut pieces = Vec::new();
            if step == "answer" {
                pieces.push(Piece::Text(format!("answer {}", sent.len())));
                pieces.push(Piece::End(Stop::Done));
            } else {
                for (index, tool) in step.split('+').enumerate() {
                    pieces.push(Piece::Block(Block::Call {
                        item_id: None,
                        id: format!("call_{}_{index}", sent.len()),
                        tool: tool.into(),
                        args: Json(ARGS.into()),
                    }));
                }
                pieces.push(Piece::End(Stop::Calls));
            }
            sent.push(wire.clone());
            Ok(Box::new(Batch(pieces.into_iter())) as Box<dyn Answering>)
        })
    }
}

struct Batch(std::vec::IntoIter<Piece>);

impl Answering for Batch {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        Box::pin(async { self.0.next().map(Ok) })
    }
}

/// Runs one script and returns how often each request shows each reminder.
async fn play(steps: &'static [&'static str], turns: u64, verify: bool) -> Vec<(usize, usize)> {
    let guards = WorkGuards {
        edits: |tool| tool == "edit",
        runs: |tool| tool == "shell",
        verify,
    };
    play_with(steps, turns, |parts| parts.guards = Some(guards)).await
}

async fn play_with(
    steps: &'static [&'static str],
    turns: u64,
    set: impl FnOnce(&mut Parts),
) -> Vec<(usize, usize)> {
    let dir = tempfile::tempdir().unwrap();
    let script = Steps {
        steps,
        sent: Mutex::default(),
    };
    let (mut parts, model, _) = fixture(&dir.path().join("chat"), script, false);
    parts.classify = |tool| match tool {
        "read_limited" | "read_denied" => Kind::Read,
        _ => Kind::Outward,
    };
    set(&mut parts);
    let mut settings = opening("edit");
    settings.grant.limits.turns = turns;
    for name in ["shell", "read_limited", "read_denied"] {
        let tool = Tool {
            name: name.into(),
            ..settings.tools[0].clone()
        };
        settings.tools.push(tool);
        settings.grant.tools.push(name.into());
    }
    let words = Some(("go".into(), Delivery::Immediate));
    let live = Icarus::new(parts)
        .open(key(), settings, How::Create, words)
        .await
        .unwrap();
    let mut events = live.events();
    loop {
        if let EventKind::Ended { answer, why, .. } = next_action(&mut events).await {
            let last = format!("answer {}", steps.len() - 1);
            assert_eq!(answer, Some(last), "{why:?}");
            break;
        }
    }
    live.close().await.unwrap();
    let sent = model.sent.lock().unwrap();
    assert_eq!(sent.len(), steps.len(), "every scripted turn was used");
    // A reminder only ever extends what the provider has already cached.
    for pair in sent.windows(2) {
        assert!(pair[0].is_continued_by(&pair[1]));
    }
    sent.iter()
        .map(|wire| {
            let text = String::from_utf8_lossy(&wire.bytes);
            (text.matches(CHECK).count(), text.matches(PIVOT).count())
        })
        .collect()
}

#[tokio::test]
async fn an_unchecked_edit_continues_the_run_once() {
    let seen = play(&["edit", "answer", "answer"], 20, true).await;
    assert_eq!(seen, [(0, 0), (0, 0), (1, 0)]);
    // Another unchecked edit cannot start a second cycle.
    let seen = play(&["edit", "answer", "edit", "answer"], 20, true).await;
    assert_eq!(seen.last(), Some(&(1, 0)));
    // A real check can, after the next edit.
    let steps = &["edit", "answer", "shell", "edit", "answer", "answer"];
    assert_eq!(play(steps, 20, true).await.last(), Some(&(2, 0)));
}

#[tokio::test]
async fn checked_or_bounded_work_ends_without_a_reminder() {
    let cases: [(&'static [&'static str], u64, bool); 4] = [
        (&["edit", "shell", "answer"], 20, true),
        (&["shell", "answer"], 20, true),
        // Too few turns remain to check, repair and answer.
        (&["edit", "answer"], 4, true),
        // The host did not pre-approve a check.
        (&["edit", "answer"], 20, false),
    ];
    for (steps, turns, verify) in cases {
        let seen = play(steps, turns, verify).await;
        assert!(seen.iter().all(|count| *count == (0, 0)), "{steps:?}");
    }
}

#[tokio::test]
async fn three_failing_rounds_of_one_tool_suggest_another_approach() {
    const FAIL: &str = "read_limited";
    let steps = &[FAIL, FAIL, FAIL, FAIL, FAIL, FAIL, "answer"];
    let seen: Vec<_> = play(steps, 20, true).await.iter().map(|c| c.1).collect();
    assert_eq!(seen, [0, 0, 0, 1, 1, 1, 2]);
    // A parallel batch is one attempt, whatever its size.
    let steps = &["read_limited+read_limited+read_limited", FAIL, "answer"];
    assert_eq!(play(steps, 20, true).await.last(), Some(&(0, 0)));
}

#[tokio::test]
async fn a_host_that_sets_nothing_gets_only_the_pivot_and_can_turn_it_off() {
    const FAIL: &str = "read_limited";
    let steps = &["edit", FAIL, FAIL, FAIL, "answer"];
    let seen = play_with(steps, 20, |_| {}).await;
    assert_eq!(seen, [(0, 0), (0, 0), (0, 0), (0, 0), (0, 1)]);
    let seen = play_with(steps, 20, |parts| parts.guards = None).await;
    assert!(seen.iter().all(|count| *count == (0, 0)));
    // Two failures and a retry that works are ordinary.
    let steps = &["shell", "shell", "shell", FAIL, FAIL, "answer"];
    let seen = play_with(steps, 20, |_| {}).await;
    assert!(seen.iter().all(|count| *count == (0, 0)));
}

#[tokio::test]
async fn a_refused_permission_is_not_a_failure_to_work_around() {
    const NO: &str = "read_denied";
    let seen = play_with(&[NO, NO, NO, NO, "answer"], 20, |_| {}).await;
    assert_eq!(seen, [(0, 0); 5]);
}
