// SPDX-License-Identifier: LicenseRef-LINA-Module-1.1

use super::{Moirai, Recall, Remember, seat::Seat};
use psyche_outlets::{
    At, BoxFuture, Cancel, Json, Owner,
    commit::{Claimed, Commit, Committed, Unsure},
    outlets::{Cx, Heard, HeardIn, How, Note, Plug, Seen, SourceRef},
    past::{By, Line, Past, Stretch, What},
    run::{Asked, Todo, Worker},
    seat_test::block,
};
use serde_json::{Value, json};
use std::{fs, io::ErrorKind, path::PathBuf, process, sync::Arc};

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        for n in 0_u64.. {
            let dir = PathBuf::from(format!(".moirai-past-{}-{n}", process::id()));
            match fs::create_dir(&dir) {
                Ok(()) => return Self(dir),
                Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                Err(e) => panic!("create {dir:?}: {e}"),
            }
        }
        unreachable!()
    }

    fn open(&self) -> Arc<Seat> {
        let seat = Arc::new(Seat::open(&self.0));
        block(seat.start("moirai")).unwrap();
        seat
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const SPOKEN: At = At(1_704_067_199_999); // 2023-12-31 23:59:59.999 UTC
const END: At = At(1_704_067_200_000);

struct History(Option<Stretch>);

impl Past for History {
    fn ended<'a>(&'a self, _: &'a Owner) -> BoxFuture<'a, Result<Vec<(SourceRef, At)>, Unsure>> {
        Box::pin(async move { Ok(self.0.iter().map(|s| (s.source.clone(), END)).collect()) })
    }

    fn stretch<'a>(
        &'a self,
        _: &'a Owner,
        source: &'a SourceRef,
    ) -> BoxFuture<'a, Result<Option<Stretch>, Unsure>> {
        Box::pin(async move { Ok(self.0.as_ref().filter(|s| &s.source == source).cloned()) })
    }
}

fn source(id: &str) -> SourceRef {
    SourceRef {
        id: id.into(),
        revision: 1,
    }
}

fn said(id: &str, by: By, text: &str) -> Line {
    Line {
        source: source(id),
        at: SPOKEN,
        what: What::Said {
            by,
            text: text.into(),
        },
    }
}

fn heard(recall: &Recall, owner: &Owner, session: &str, words: &str) -> Vec<Note> {
    let input = HeardIn {
        owner: owner.clone(),
        session: session.into(),
        words: words.into(),
    };
    let cx = Cx {
        now: END,
        deadline: At(END.0 + 1000),
        cancel: Cancel::default(),
    };
    block(Plug::<Heard>::at(recall, &input, &cx)).unwrap()
}

#[test]
fn immediate_correction_outlives_its_withdrawn_line() {
    let dir = Scratch::new();
    let seat = dir.open();
    let owner = Owner::new("app", "person", "agent").unwrap();
    let worker =
        Moirai::new(seat.clone(), "model".into(), "low".into()).with_past(Arc::new(History(None)));
    let remember = Remember::new(seat.clone());
    let recall = Recall::new(seat.clone());
    let old = said("first", By::Person, "My appointment is Monday.");
    let new = said("correction", By::Person, "My appointment is Tuesday.");
    seat.put(&old.source);
    let keep = block(remember.keep(&owner, &old, "My appointment is Monday.", SPOKEN)).unwrap();
    assert!(block(remember.done(&owner, &keep)).unwrap());
    let rows = block(seat.read("moirai", &owner, 0, 10)).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].key, keep);
    assert_eq!(
        rows[0].proposal.made_from,
        std::slice::from_ref(&old.source)
    );
    for session in ["here", "elsewhere"] {
        let notes = heard(&recall, &owner, session, "appointment");
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].from, std::slice::from_ref(&old.source));
        assert!(notes[0].text.contains("Monday"));
    }

    seat.put(&new.source);
    let replace = block(remember.replace(
        &owner,
        rows[0].seq,
        &new,
        "My appointment is Tuesday.",
        SPOKEN,
    ))
    .unwrap();
    assert!(block(remember.done(&owner, &replace)).unwrap());
    assert!(block(worker.next(&owner, END)).unwrap().is_none());
    let current = heard(&recall, &owner, "here", "appointment");
    assert!(current.iter().any(|n| n.text.contains("Tuesday")));
    let fresh = heard(&recall, &owner, "fresh", "appointment");
    assert_eq!(fresh.len(), 1);
    assert_eq!(fresh[0].from, std::slice::from_ref(&new.source));
    assert!(fresh[0].text.contains("Tuesday"));
    assert!(!fresh[0].text.contains("Monday"));

    // Only the obsolete fact matches this query.
    let notice = heard(&recall, &owner, "elsewhere", "Monday");
    assert_eq!(notice.len(), 1);
    assert_eq!(notice[0].seen, Seen::ModelOnly);
    let body: Value = serde_json::from_str(&notice[0].text).unwrap();
    assert_eq!(body["kind"], "moirai.invalidation");
    assert_eq!(body["seq"], rows[0].seq);
    assert!(heard(&recall, &owner, "elsewhere", "Monday").is_empty());

    seat.withdraw(&new.source.id);
    let reopened = dir.open();
    assert_eq!(block(reopened.read("moirai", &owner, 0, 10)).unwrap(), rows);
    assert!(block(Remember::new(reopened.clone()).done(&owner, &replace)).unwrap());
    assert!(heard(&Recall::new(reopened), &owner, "later", "appointment").is_empty());
}

fn has_leaf(value: &Value, expected: &str) -> bool {
    match value {
        Value::String(s) => s == expected,
        Value::Array(items) => items.iter().any(|v| has_leaf(v, expected)),
        Value::Object(fields) => fields.values().any(|v| has_leaf(v, expected)),
        _ => false,
    }
}

fn fact(line: &Line, quote: &str) -> Value {
    assert_eq!(line.at, SPOKEN);
    json!({
        "message":line.source.id, "date":"2023-12-31",
        "text":quote, "quote":quote, "standing":false
    })
}

#[test]
fn original_lines_reach_the_model_but_only_new_evidence_reaches_memory() {
    let dir = Scratch::new();
    let seat = dir.open();
    let owner = Owner::new("app", "person", "agent").unwrap();
    let kept = "I live in Montréal.";
    let separate = "I travel by train.";
    let both = format!("{kept} {separate}");
    let person = said("person-line", By::Person, &both);
    let echo = "You live in Montréal.";
    let agent = said("agent-line", By::Agent, echo);
    let note = "I prefer window seats.";
    let noted = Line {
        source: source("note-line"),
        at: SPOKEN,
        what: What::Noted {
            plug: "opening".into(),
            text: note.into(),
            from: vec![source("earlier")],
        },
    };
    let mut lines = vec![person.clone(), agent.clone(), noted.clone()];
    for (i, how) in [How::Done, How::Failed, How::Blocked, How::Cut, How::Unknown]
        .into_iter()
        .enumerate()
    {
        lines.push(Line {
            source: source(&format!("act-{i}")),
            at: SPOKEN,
            what: What::Did {
                tool: "schedule".into(),
                args: Json(json!({"route":i}).to_string()),
                how,
                text: format!("  Route \"{i}\"\nvia Québec.  "),
            },
        });
    }
    let stretch = Stretch {
        source: source("ended-run"),
        session: "here".into(),
        lines,
    };
    seat.put(&stretch.source);
    for line in &stretch.lines {
        seat.put(&line.source);
    }
    block(Remember::new(seat.clone()).keep(&owner, &person, kept, SPOKEN)).unwrap();
    let worker = Moirai::new(seat.clone(), "model".into(), "low".into())
        .with_past(Arc::new(History(Some(stretch.clone()))));
    let accepted = fact(&person, separate);
    let draw = json!({"facts":[
        fact(&agent, echo), fact(&noted, note),
        fact(&person, kept), fact(&person, &both), accepted
    ]});
    for (kind, reply) in [("draft", draw), ("memory", json!({"keep":[0]}))] {
        let Some(Todo::Ask(step, runs)) = block(worker.next(&owner, END)).unwrap() else {
            panic!("expected a request for {kind}");
        };
        assert_eq!(step.basis, std::slice::from_ref(&stretch.source));
        let Claimed::Yours(held) = block(seat.claim(step.clone(), END, 100, 3)).unwrap() else {
            panic!("expected claim for {kind}");
        };
        let run = &runs.first;
        if kind == "draft" {
            let input: Value = serde_json::from_str(&run.input).unwrap();
            for line in &stretch.lines {
                let text = match &line.what {
                    What::Said { text, .. } | What::Noted { text, .. } | What::Did { text, .. } => {
                        text
                    }
                };
                assert!(has_leaf(&input, text), "missing original {line:?}");
            }
        }
        let answer = &Json(reply.to_string());
        let proposal = worker.read(&step, &[Asked { run, answer }]).unwrap();
        assert_eq!(proposal.kind, kind);
        assert_eq!(proposal.made_from, std::slice::from_ref(&person.source));
        let body: Value = serde_json::from_str(&proposal.body.0).unwrap();
        assert_eq!(body["facts"], json!([accepted]));
        assert!(matches!(
            block(seat.commit(held, proposal)).unwrap(),
            Committed::Written(_)
        ));
    }
    assert!(block(worker.next(&owner, END)).unwrap().is_none());
    let mut revised = stretch;
    revised.source.revision += 1;
    revised.lines.retain(|l| l.source != agent.source);
    seat.withdraw(&agent.source.id);
    seat.put(&revised.source);
    let again = Moirai::new(seat.clone(), "model".into(), "low".into())
        .with_past(Arc::new(History(Some(revised))));
    let Some(Todo::Ask(step, runs)) = block(again.next(&owner, END)).unwrap() else {
        panic!("expected new stretch revision");
    };
    let duplicate = Json(json!({"facts":[accepted]}).to_string());
    let p = again
        .read(
            &step,
            &[Asked {
                run: &runs.first,
                answer: &duplicate,
            }],
        )
        .unwrap();
    assert_eq!(p.kind, "memory");
    assert_eq!(p.body.0, r#"{"facts":[]}"#);
    assert_eq!(heard(&Recall::new(seat), &owner, "new", "train").len(), 1);
}

#[test]
fn a_new_stretch_revision_restores_only_the_surviving_line_in_one_step() {
    let dir = Scratch::new();
    let seat = dir.open();
    let owner = Owner::new("app", "reader", "agent").unwrap();
    let first = said("a", By::Person, "I travel by train.");
    let second = said("b", By::Person, "I prefer the ferry.");
    let mut stretch = Stretch {
        source: source("trip"),
        session: "one".into(),
        lines: vec![first.clone(), second.clone()],
    };
    seat.put(&stretch.source);
    seat.put(&first.source);
    seat.put(&second.source);
    let worker = |s| {
        Moirai::new(seat.clone(), "model".into(), "low".into())
            .with_past(Arc::new(History(Some(s))))
    };
    let original = worker(stretch.clone());
    let both =
        json!({"facts":[fact(&first,"I travel by train."),fact(&second,"I prefer the ferry.")]});
    let settle = |w: &Moirai, answer: Value| {
        let Some(Todo::Ask(step, runs)) = block(w.next(&owner, END)).unwrap() else {
            panic!("expected private work")
        };
        let Claimed::Yours(claim) = block(seat.claim(step.clone(), END, 100, 3)).unwrap() else {
            panic!("expected claim")
        };
        let proposal = w
            .read(
                &step,
                &[Asked {
                    run: &runs.first,
                    answer: &Json(answer.to_string()),
                }],
            )
            .unwrap();
        assert!(matches!(
            block(seat.commit(claim, proposal.clone())).unwrap(),
            Committed::Written(_)
        ));
        (step, runs.first, proposal)
    };
    let (old, _, draft) = settle(&original, both.clone());
    assert_eq!(draft.kind, "draft");
    let (_, _, memory) = settle(&original, json!({"keep":[0,1]}));
    assert_eq!(
        memory.made_from,
        [first.source.clone(), second.source.clone()]
    );
    let before = heard(&Recall::new(seat.clone()), &owner, "before", "train ferry");
    assert!(before[0].text.contains("train") && before[0].text.contains("ferry"));
    seat.withdraw(&first.source.id);
    stretch.lines.remove(0);
    stretch.source.revision += 1;
    seat.put(&stretch.source);
    assert!(heard(&Recall::new(seat.clone()), &owner, "between", "train ferry").is_empty());
    let revised = worker(stretch);
    // Even an answer repeating both original claims can cite only the remaining line.
    let (new, asked, result) = settle(&revised, both);
    assert_ne!(new.key, old.key);
    assert!(!asked.input.contains("train"));
    assert_eq!(result.kind, "memory");
    assert_eq!(result.made_from, std::slice::from_ref(&second.source));
    let after = heard(&Recall::new(dir.open()), &owner, "after", "train ferry");
    assert_eq!(after.len(), 1);
    assert!(after[0].text.contains("ferry"));
    assert!(!after[0].text.contains("train"));
    assert!(block(revised.next(&owner, END)).unwrap().is_none());
}

#[test]
fn verified_correction_emits_a_separate_durable_replacement_step() {
    let dir = Scratch::new();
    let seat = dir.open();
    let owner = Owner::new("app", "person", "agent").unwrap();
    let old = said("first", By::Person, "The ferry leaves Monday.");
    seat.put(&old.source);
    block(Remember::new(seat.clone()).keep(&owner, &old, "The ferry leaves Monday.", SPOKEN))
        .unwrap();
    let previous = heard(&Recall::new(seat.clone()), &owner, "earlier", "ferry").remove(0);
    let change = said("update", By::Person, "The ferry leaves Tuesday.");
    let note = Line {
        source: source("given"),
        at: SPOKEN,
        what: What::Noted {
            plug: "moirai.heard".into(),
            text: previous.text,
            from: previous.from,
        },
    };
    let stretch = Stretch {
        source: source("trip"),
        session: "here".into(),
        lines: vec![note, change.clone()],
    };
    seat.put(&stretch.source);
    for l in &stretch.lines {
        seat.put(&l.source);
    }
    let worker = Moirai::new(seat.clone(), "model".into(), "low".into())
        .with_past(Arc::new(History(Some(stretch))));
    let mut correction = fact(&change, "The ferry leaves Tuesday.");
    correction["replaces"] = json!(1);
    for answer in [json!({"facts":[correction]}), json!({"keep":[0]})] {
        let Some(Todo::Ask(step, runs)) = block(worker.next(&owner, END)).unwrap() else {
            panic!("expected draw or verification")
        };
        let Claimed::Yours(claim) = block(seat.claim(step.clone(), END, 100, 3)).unwrap() else {
            panic!("missing claim")
        };
        let p = worker
            .read(
                &step,
                &[Asked {
                    run: &runs.first,
                    answer: &Json(answer.to_string()),
                }],
            )
            .unwrap();
        assert!(matches!(
            block(seat.commit(claim, p)).unwrap(),
            Committed::Written(_)
        ));
    }
    let Some(Todo::Ready(step, p)) = block(worker.next(&owner, END)).unwrap() else {
        panic!("missing replacement")
    };
    assert_eq!(step.key.0, "replace/1/update");
    let Claimed::Yours(claim) = block(seat.claim(step, END, 100, 3)).unwrap() else {
        panic!("missing claim")
    };
    assert!(matches!(
        block(seat.commit(claim, p)).unwrap(),
        Committed::Written(_)
    ));
    let notes = heard(&Recall::new(seat.clone()), &owner, "new", "ferry");
    assert!(notes[0].text.contains("Tuesday"));
    assert!(!notes[0].text.contains("Monday"));
    seat.withdraw("update");
    assert!(heard(&Recall::new(dir.open()), &owner, "later", "ferry").is_empty());
}
