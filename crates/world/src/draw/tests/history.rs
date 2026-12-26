// SPDX-License-Identifier: MIT
use super::*;
use serde_json::{Value, json};

const VIEW: &str = "A tide mark was missing.";
const NOTE: &str = "Careful eye.";

fn returning() -> (Place, World) {
    let p = start();
    for t in 0..5 {
        advance(&p.1, t);
    }
    let Activity::Meet(mut m) = plan().remove(1) else {
        panic!()
    };
    m.at = At(17 * HOUR);
    m.participants.swap(0, 1);
    let w = World::new(
        Schedule::new(owner(), vec![Activity::Meet(m)]).unwrap(),
        Arc::new(p.1.clone()),
        "script".into(),
    );
    let todo = block(w.next(&owner(), END)).unwrap().unwrap();
    let c = claim(&p.1, &todo, 5);
    let Todo::Ready(_, opening) = todo else {
        panic!()
    };
    assert_eq!(
        block(p.1.commit(c, opening)).unwrap(),
        Committed::Written(6)
    );
    (p, w)
}

fn ask(w: &World) -> (Step, Private) {
    let Some(Todo::Ask(s, runs)) = block(w.next(&owner(), END)).unwrap() else {
        panic!()
    };
    (s, *runs.first)
}

fn check(w: &World, s: &Step, run: &Private, body: Value) -> Result<Proposal, WorkerError> {
    w.read(
        s,
        &[Asked {
            run,
            answer: &Json(body.to_string()),
        }],
    )
}

fn refused(w: &World, s: &Step, run: &Private, body: Value) {
    assert_eq!(
        check(w, s, run, body).unwrap_err().0,
        super::super::memory::REASON
    );
    let (retry, next) = ask(w);
    assert_eq!(retry, *s);
    let input: Value = serde_json::from_str(&next.input).unwrap();
    assert_eq!(input["retry"], super::super::memory::REASON);
}

#[test]
fn history_event_retries_even_after_shortening() {
    let (_p, w) = returning();
    let (s, run) = ask(&w);
    assert!(run.input.contains(VIEW));
    let mut short = run.clone();
    while let Some(smaller) = w.shorter(&s, &short) {
        short = smaller;
    }
    assert!(!short.input.contains(VIEW));
    for q in [&short, &run] {
        refused(&w, &s, q, json!({"event":"A TIDE mark, was missing!"}));
        check(&w, &s, q, json!({"event":"A chart unfolded."})).unwrap();
    }
}

#[test]
fn history_post_belongs_to_its_author() {
    let (_p, w) = returning();
    let (s, run) = ask(&w);
    let beat = |who| json!({"event":"A chart unfolded.","post":{"who":who,"text":VIEW}});
    check(&w, &s, &run, beat("reed")).unwrap();
    refused(&w, &s, &run, beat("kite"));
}

#[test]
fn history_views_and_notes_follow_the_writer_and_shared_fields_are_checked() {
    let (p, w) = returning();
    for (t, event) in [(6, "A chart unfolded."), (7, "A mark emerged.")] {
        let (s, run) = ask(&w);
        let Claimed::Yours(c) = block(p.1.claim(s.clone(), At(t), 10, 3)).unwrap() else {
            panic!()
        };
        let proposal = check(&w, &s, &run, json!({"event":event})).unwrap();
        assert_eq!(
            block(p.1.commit(c, proposal)).unwrap(),
            Committed::Written(t + 1)
        );
    }
    let (s, run) = ask(&w);
    let first = block(p.1.read("world", &owner(), 3, 1)).unwrap();
    let original: Value = serde_json::from_str(&first[0].proposal.body.0).unwrap();
    let close = json!({
        "summary":"The charts were folded.","tags":["chart"],"agreement":null,"mood_shift":null,
        "participant_views":original["participant_views"],
        "peer_updates":original["peer_updates"]
    });
    assert_eq!(close["participant_views"]["reed"], VIEW);
    check(&w, &s, &run, close.clone()).unwrap();
    for (path, text) in [
        ("/participant_views/kite", VIEW),
        ("/participant_views/reed", "The coast had shifted."),
        ("/peer_updates/1/note", NOTE),
        ("/summary", "The faded ink was clear in the afternoon."),
        ("/agreement", VIEW),
        ("/mood_shift", NOTE),
        ("/tags/0", VIEW),
    ] {
        let mut leaked = close.clone();
        *leaked.pointer_mut(path).unwrap() = json!(text);
        refused(&w, &s, &run, leaked);
    }
}

#[test]
fn history_shared_passages_only_are_exempt() {
    let (_p, w) = returning();
    let (s, mut run) = ask(&w);
    let mut input: Value = serde_json::from_str(&run.input).unwrap();
    let topic = input["topic"].as_str().unwrap().to_owned();
    input["observations"] = json!([{"event":VIEW},{"event":"A chart unfolded."}]);
    input["history"][0]["events"] = json!([
        {"detail":"blue table"}, {"detail":format!("{topic} A private doubt lingered.")},
        {"detail":"Reed"}
    ]);
    run.input = input.to_string();
    while let Some(short) = w.shorter(&s, &run) {
        run = short;
    }
    assert!(!run.input.contains(VIEW));
    for event in ["Reed set a cup on the blue table.", &topic, VIEW] {
        check(&w, &s, &run, json!({"event":event})).unwrap();
    }
    refused(
        &w,
        &s,
        &run,
        json!({"event":format!("{topic} A private doubt lingered.")}),
    );
}

#[test]
fn history_accepts_the_original_script_at_a_return_meeting() {
    let (p, w) = returning();
    let first = block(p.1.read("world", &owner(), 1, 3)).unwrap();
    assert_eq!(first.len(), 3);
    for (t, record) in (6..).zip(first) {
        let (s, run) = ask(&w);
        let Claimed::Yours(c) = block(p.1.claim(s.clone(), At(t), 10, 3)).unwrap() else {
            panic!()
        };
        let original = answer(&Step {
            key: record.key,
            ..s.clone()
        });
        let proposal = w
            .read(
                &s,
                &[Asked {
                    run: &run,
                    answer: &original,
                }],
            )
            .unwrap();
        assert_eq!(
            block(p.1.commit(c, proposal)).unwrap(),
            Committed::Written(t + 1)
        );
    }
    assert!(block(w.next(&owner(), END)).unwrap().is_none());
}
