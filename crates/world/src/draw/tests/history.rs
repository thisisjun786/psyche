// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use serde_json::{Value, json};

const VIEW: &str = "A tide mark was missing.";
const NOTE: &str = "Careful eye.";

fn returning() -> (Place, World) {
    return_with_view("The coast had shifted.")
}

fn return_with_view(kite: &str) -> (Place, World) {
    let p = start();
    for t in 0..3 {
        advance(&p.1, t);
    }
    let todo = next(&p.1);
    let c = claim(&p.1, &todo, 3);
    let Todo::Ask(s, runs) = todo else { panic!() };
    let mut close: Value = serde_json::from_str(&answer(&s).0).unwrap();
    assert_eq!(close["participant_views"][1]["agent_id"], "kite");
    close["participant_views"][1]["view"] = json!(kite);
    let proposal = check(&world(&p.1), &s, &runs.first, close).unwrap();
    assert_eq!(
        block(p.1.commit(c, proposal)).unwrap(),
        Committed::Written(vec![4])
    );
    advance(&p.1, 4);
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
        Committed::Written(vec![6])
    );
    (p, w)
}

fn ask(w: &World) -> (Step, Private) {
    let Some(Todo::Ask(s, runs)) = block(w.next(&owner(), END)).unwrap() else {
        panic!()
    };
    (s, *runs.first)
}

fn check(w: &World, s: &Step, run: &Private, body: Value) -> Result<Vec<Proposal>, WorkerError> {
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

fn develop(p: &Place, w: &World) {
    for (t, event) in [(6, "A chart unfolded."), (7, "A mark emerged.")] {
        let (s, run) = ask(w);
        let Claimed::Yours(c) = block(p.1.claim(s.clone(), At(t), 10, 3)).unwrap() else {
            panic!()
        };
        let proposal = check(w, &s, &run, json!({"event":event})).unwrap();
        assert_eq!(
            block(p.1.commit(c, proposal)).unwrap(),
            Committed::Written(vec![t + 1])
        );
    }
}

#[test]
fn history_views_and_notes_follow_the_writer_and_shared_fields_are_checked() {
    let (p, w) = returning();
    develop(&p, &w);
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
            Committed::Written(vec![t + 1])
        );
    }
    assert!(block(w.next(&owner(), END)).unwrap().is_none());
}

const BOTH: &str = "A tide mark was missing. I still feared the storm.";
#[test]
fn overlap_never_makes_a_private_passage_a_shared_event() {
    let (_p, w) = return_with_view(BOTH);
    let (s, run) = ask(&w);
    let input: Value = serde_json::from_str(&run.input).unwrap();
    for person in input["history"].as_array().unwrap() {
        assert!(
            person["events"][0]["detail"]
                .as_str()
                .unwrap()
                .contains(VIEW)
        );
    }
    refused(&w, &s, &run, json!({"event":VIEW}));
}

#[test]
fn overlap_allows_a_prior_view_in_personal_prose_only() {
    let (p, w) = return_with_view(BOTH);
    develop(&p, &w);
    let (s, run) = ask(&w);
    let mut minimal = run.clone();
    while let Some(short) = w.shorter(&s, &minimal) {
        minimal = short;
    }
    assert!(!minimal.input.contains(VIEW));
    let rows = block(p.1.read("world", &owner(), 3, 1)).unwrap();
    let first: Value = serde_json::from_str(&rows[0].proposal.body.0).unwrap();
    let close = json!({"summary":"They compared charts.","participant_views":first["participant_views"],"peer_updates":first["peer_updates"]});
    for q in [&run, &minimal] {
        check(&w, &s, q, close.clone()).unwrap();
        for id in ["reed", "kite"] {
            let mut own = close.clone();
            own["post"] = json!({"who":id,"text":VIEW});
            for update in own["peer_updates"].as_array_mut().unwrap() {
                if update["agent_id"] == id {
                    update["note"] = json!(VIEW);
                }
            }
            check(&w, &s, q, own).unwrap();
        }
        let mut leaked = close.clone();
        leaked["participant_views"]["reed"] = json!(BOTH);
        refused(&w, &s, q, leaked);
        let mut shared = close.clone();
        shared["summary"] = json!(VIEW);
        refused(&w, &s, q, shared);
    }
}
