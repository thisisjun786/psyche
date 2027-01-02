// SPDX-License-Identifier: AGPL-3.0-only
//! An integration test links the library as a product does, without `cfg(test)`. The environment variables
//! that steer the crash and pair tests must mean nothing to it.
#[path = "../../world/tests/support/mod.rs"]
mod support;

use psys_cognition::moirai::Moirai;
use psys_outlets::{
    At, BoxFuture, Json, Owner,
    commit::{Commit, Unsure},
    outlets::SourceRef,
    past::{By, Line, Past, Stretch, What},
    run::{Asked, Todo, Worker},
    seat_test::block,
};
use std::{env, fs, process::Command, sync::Arc};
use support::Seat;

// Names are spelled in parts so that this file does not put them in the binary it searches.
const HOOKS: [&[&str]; 4] = [
    &["MOIRAI", "CRASH", "PROGRESS"],
    &["MOIRAI", "CRASH", "MODE"],
    &["MOIRAI", "TEST", "PAIR"],
    &["PSYCHE", "JOINT", "PROPOSALS"],
];

fn source(id: &str) -> SourceRef {
    SourceRef {
        id: id.into(),
        revision: 1,
    }
}

struct Talk;

impl Past for Talk {
    fn ended<'a>(&'a self, _: &'a Owner) -> BoxFuture<'a, Result<Vec<(SourceRef, At)>, Unsure>> {
        Box::pin(async { Ok(vec![(source("talk"), At(1))]) })
    }

    fn stretch<'a>(
        &'a self,
        _: &'a Owner,
        id: &'a SourceRef,
    ) -> BoxFuture<'a, Result<Option<Stretch>, Unsure>> {
        Box::pin(async move {
            let said = |(id, text): (&str, &str)| Line {
                source: source(id),
                at: At(0),
                utc_offset_min: None,
                of: None,
                what: What::Said {
                    by: By::Person,
                    text: text.into(),
                },
            };
            Ok(Some(Stretch {
                source: id.clone(),
                session: "talk".into(),
                lines: [("a", "I prefer tea."), ("b", "The ferry leaves Monday.")]
                    .map(said)
                    .into(),
            }))
        })
    }
}

#[test]
fn a_draw_uses_the_answer_of_the_model() {
    let seat = Arc::new(Seat::default());
    block(seat.start("moirai")).unwrap();
    let owner = Owner::new("app", "person", "agent").unwrap();
    let worker = Moirai::new(seat, "model".into(), "low".into()).with_past(Arc::new(Talk));
    let Some(Todo::Ask(step, runs)) = block(worker.next(&owner, At(1))).unwrap() else {
        panic!("expected a private run");
    };
    // The pair hook ignores this answer and returns both lines.
    let asked = Asked {
        run: &runs.first,
        answer: &Json(r#"{"facts":[]}"#.into()),
    };
    let proposals = worker.read(&step, &[asked]).unwrap();
    assert_eq!(proposals.len(), 1);
    let body: serde_json::Value = serde_json::from_str(&proposals[0].body.0).unwrap();
    assert_eq!(body["facts"], serde_json::json!([]));
}

#[test]
fn test_variables_do_not_reach_a_normal_build() {
    let mut child = Command::new(env::current_exe().unwrap());
    child.args(["--exact", "a_draw_uses_the_answer_of_the_model"]);
    for hook in HOOKS {
        child.env(hook.join("_"), "1");
    }
    let output = child.output().unwrap();
    let log = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && log.contains("1 passed"),
        "{log}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn a_normal_build_does_not_name_the_test_variables() {
    let binary = fs::read(env::current_exe().unwrap()).unwrap();
    let names = |text: &str| binary.windows(text.len()).any(|w| w == text.as_bytes());
    // The message beside the pair hook shows that the search sees the strings of the library.
    assert!(names(&["expected one", "answered request"].join(" ")));
    for hook in HOOKS {
        let hook = hook.join("_");
        assert!(!names(&hook), "{hook} is in a normal build");
    }
}
