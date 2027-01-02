// SPDX-License-Identifier: AGPL-3.0-only

use super::{FactPlace, Moirai, Recall, Remember, seat::Seat};
use psys_outlets::{
    At, BoxFuture, Cancel, Json, Owner,
    commit::{Claimed, Commit, Committed, RecordReader, Unsure},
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
        utc_offset_min: None,
        source: source(id),
        of: None,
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
        utc_offset_min: None,
        now: END,
        deadline: At(END.0 + 1000),
        cancel: Cancel::default(),
    };
    block(Plug::<Heard>::at(recall, &input, &cx)).unwrap()
}

/// Conversations in which these lines were deleted.
struct Deleted(Vec<SourceRef>);
impl Past for Deleted {
    fn ended<'a>(&'a self, _: &'a Owner) -> BoxFuture<'a, Result<Vec<(SourceRef, At)>, Unsure>> {
        Box::pin(async { Ok(vec![]) })
    }
    fn stretch<'a>(
        &'a self,
        _: &'a Owner,
        _: &'a SourceRef,
    ) -> BoxFuture<'a, Result<Option<Stretch>, Unsure>> {
        Box::pin(async { Ok(None) })
    }
    fn gone<'a>(
        &'a self,
        _: &'a Owner,
        sources: &'a [SourceRef],
    ) -> BoxFuture<'a, Result<Vec<SourceRef>, Unsure>> {
        let gone = sources.iter().filter(|s| self.0.contains(s)).cloned();
        Box::pin(std::future::ready(Ok(gone.collect())))
    }
}

#[test]
fn a_fact_is_not_quoted_once_its_line_was_deleted() {
    let dir = Scratch::new();
    let seat = dir.open();
    let owner = Owner::new("app", "person", "agent").unwrap();
    let remember = Remember::new(seat.clone());
    let code = said("code", By::Person, "The ferry locker code is 4829.");
    let time = said("time", By::Person, "The ferry leaves at nine.");
    for line in [&code, &time] {
        let What::Said { text, .. } = &line.what else {
            panic!()
        };
        block(remember.keep(&owner, line, text, SPOKEN)).unwrap();
    }
    let told = |deleted: Vec<SourceRef>| {
        let recall = Recall::new(seat.clone()).with_past(Arc::new(Deleted(deleted)));
        heard(&recall, &owner, "new", "ferry").remove(0).text
    };
    assert!(told(vec![]).contains("4829"));
    let left = told(vec![code.source.clone()]);
    assert!(left.contains("nine") && !left.contains("4829"), "{left}");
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
    seat.put(&old.source).unwrap();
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
        assert_eq!(
            notes[0].from,
            [
                old.source.clone(),
                source(&format!("record:{}", rows[0].seq))
            ]
        );
        assert!(notes[0].text.contains("Monday"));
    }

    seat.put(&new.source).unwrap();
    let replace = block(remember.replace(
        &owner,
        selected(&rows[0], 0),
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
    let updated = block(seat.read("moirai", &owner, 0, 10))
        .unwrap()
        .into_iter()
        .find(|r| r.key == replace)
        .unwrap();
    assert_eq!(
        fresh[0].from,
        [
            new.source.clone(),
            source(&format!("record:{}", updated.seq))
        ]
    );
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

    seat.withdraw(&new.source.id).unwrap();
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

fn selected(row: &psys_outlets::commit::Record, position: usize) -> FactPlace {
    let body: Value = serde_json::from_str(&row.proposal.body.0).unwrap();
    FactPlace::from_fact(row.seq, &body["facts"][position]).unwrap()
}

#[test]
fn named_speech_preserves_the_label_without_becoming_personal_evidence() {
    let dir = Scratch::new();
    let seat = dir.open();
    let owner = Owner::new("app", "person", "agent").unwrap();
    let quote = "I sail.";
    let line = said("guest", By::Other("person".into()), quote);
    let stretch = stretch_of("conversation", vec![line.clone()]);
    put_all(&seat, &stretch);
    let worker = worker_on(&seat, vec![(stretch.source.clone(), Some(stretch))]);
    let (step, run) = next_ask(&worker, &owner);
    let input: Value = serde_json::from_str(&run.input).unwrap();
    assert_eq!(input["lines"][0]["speaker"], "person");
    let answer = Json(json!({"facts":[fact(&line, quote)]}).to_string());
    let proposals = worker
        .read(
            &step,
            &[Asked {
                run: &run,
                answer: &answer,
            }],
        )
        .unwrap();
    let [proposal] = proposals.as_slice() else {
        panic!("expected one proposal")
    };
    assert_eq!(proposal.body.0, r#"{"facts":[]}"#);
    assert!(proposal.made_from.is_empty());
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
        utc_offset_min: None,
        source: source("note-line"),
        of: None,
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
            utc_offset_min: None,
            source: source(&format!("act-{i}")),
            of: None,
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
    seat.put(&stretch.source).unwrap();
    for line in &stretch.lines {
        seat.put(&line.source).unwrap();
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
        let mut expected = vec![
            stretch.source.clone(),
            person.source.clone(),
            agent.source.clone(),
            noted.source.clone(),
            source("earlier"),
        ];
        expected.extend(stretch.lines[3..].iter().map(|l| l.source.clone()));
        assert_eq!(step.basis, expected);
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
        let proposals = worker.read(&step, &[Asked { run, answer }]).unwrap();
        let [proposal] = proposals.as_slice() else {
            panic!("expected one proposal")
        };
        assert_eq!(proposal.kind, kind);
        assert_eq!(proposal.made_from, std::slice::from_ref(&person.source));
        let body: Value = serde_json::from_str(&proposal.body.0).unwrap();
        let mut expected = accepted.clone();
        expected["start"] = json!(kept.len() + 1);
        expected["end"] = json!(both.len());
        assert_eq!(body["facts"], json!([expected]));
        assert!(matches!(
            block(seat.commit(held, proposals)).unwrap(),
            Committed::Written(_)
        ));
    }
    assert!(block(worker.next(&owner, END)).unwrap().is_none());
    let mut revised = stretch;
    revised.source.revision += 1;
    revised.lines.retain(|l| l.source != agent.source);
    seat.withdraw(&agent.source.id).unwrap();
    seat.put(&revised.source).unwrap();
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
    assert_eq!(p[0].kind, "memory");
    assert_eq!(p[0].body.0, r#"{"facts":[]}"#);
    assert_eq!(heard(&Recall::new(seat), &owner, "new", "train").len(), 1);
}

#[test]
fn a_new_stretch_revision_restores_only_the_surviving_line_after_verification() {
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
    seat.put(&stretch.source).unwrap();
    seat.put(&first.source).unwrap();
    seat.put(&second.source).unwrap();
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
        let [proposal]: [_; 1] = proposal.try_into().unwrap();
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
    seat.withdraw(&first.source.id).unwrap();
    stretch.lines.remove(0);
    stretch.source.revision += 1;
    seat.put(&stretch.source).unwrap();
    assert!(heard(&Recall::new(seat.clone()), &owner, "between", "train ferry").is_empty());
    let revised = worker(stretch);
    // Even an answer repeating both original claims can cite only the remaining line.
    let (new, asked, result) = settle(&revised, both);
    assert_ne!(new.key, old.key);
    assert!(!asked.input.contains("train"));
    assert_eq!(result.kind, "draft");
    assert_eq!(result.made_from, std::slice::from_ref(&second.source));
    assert!(heard(&Recall::new(dir.open()), &owner, "checking", "train ferry").is_empty());
    let (_, _, result) = settle(&revised, json!({"keep":[0]}));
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
    verify_correction(false);
}

#[test]
fn review_pending_correction_survives_restart_and_loss_of_new_line() {
    verify_correction(true);
}

fn verify_correction(withdraw_before_replacement: bool) {
    let dir = Scratch::new();
    let seat = dir.open();
    let owner = Owner::new("app", "person", "agent").unwrap();
    let old = said("first", By::Person, "The ferry leaves Monday.");
    seat.put(&old.source).unwrap();
    block(Remember::new(seat.clone()).keep(&owner, &old, "The ferry leaves Monday.", SPOKEN))
        .unwrap();
    let previous = heard(&Recall::new(seat.clone()), &owner, "earlier", "ferry").remove(0);
    let change = said("update", By::Person, "The ferry leaves Tuesday.");
    let note = Line {
        utc_offset_min: None,
        source: source("given"),
        of: None,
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
    seat.put(&stretch.source).unwrap();
    for l in &stretch.lines {
        seat.put(&l.source).unwrap();
    }
    let worker = Moirai::new(seat.clone(), "model".into(), "low".into())
        .with_past(Arc::new(History(Some(stretch))));
    let mut correction = fact(&change, "The ferry leaves Tuesday.");
    correction["replaces"] = json!([1, 0]);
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
    let verified = block(seat.read("moirai", &owner, 0, 10)).unwrap();
    let decision = verified.last().unwrap();
    assert_eq!(decision.proposal.kind, "selection");
    assert!(!decision.proposal.body.0.contains("Tuesday"));
    assert!(heard(&Recall::new(seat.clone()), &owner, "between", "Monday").is_empty());
    if withdraw_before_replacement {
        seat.withdraw("update").unwrap();
        let reopened = dir.open();
        let resumed = Moirai::new(reopened.clone(), "model".into(), "low".into());
        let Some(Todo::Ready(step, p)) = block(resumed.next(&owner, END)).unwrap() else {
            panic!("lost replacement after withdrawal")
        };
        assert_eq!(step.key.0, "replace/first/0-24/update");
        assert!(!p[0].body.0.contains("Tuesday"));
        let Claimed::Yours(claim) = block(reopened.claim(step, END, 100, 3)).unwrap() else {
            panic!("not claimable")
        };
        assert!(matches!(
            block(reopened.commit(claim, p)).unwrap(),
            Committed::Written(_)
        ));
        assert!(heard(&Recall::new(dir.open()), &owner, "later", "ferry").is_empty());
        assert!(block(resumed.next(&owner, END)).unwrap().is_none());
        return;
    }
    use std::sync::atomic::Ordering::Relaxed;
    seat.unavailable.store(true, Relaxed);
    assert!(block(worker.next(&owner, END)).is_err());
    seat.unavailable.store(false, Relaxed);
    let Some(Todo::Ready(publish, memory)) = block(worker.next(&owner, END)).unwrap() else {
        panic!("missing publication")
    };
    assert_eq!(publish.key.0, "publish/1/trip/1");
    assert_eq!(memory[0].kind, "memory");
    assert_eq!(memory[0].made_from, std::slice::from_ref(&change.source));
    let Claimed::Yours(claim) = block(seat.claim(publish, END, 100, 3)).unwrap() else {
        panic!("missing publication claim")
    };
    assert!(matches!(
        block(seat.commit(claim, memory)).unwrap(),
        Committed::Written(_)
    ));
    let Some(Todo::Ready(step, p)) = block(worker.next(&owner, END)).unwrap() else {
        panic!("missing replacement")
    };
    assert_eq!(p[0].kind, "replace");
    assert!(p[0].made_from.is_empty());
    assert!(!p[0].body.0.contains("Tuesday"));
    assert_eq!(step.key.0, "replace/first/0-24/update");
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
    seat.withdraw("update").unwrap();
    assert!(heard(&Recall::new(dir.open()), &owner, "later", "ferry").is_empty());
}

// ---- Reproduction of the design discussion. Append to the end of past_tests.rs.
struct Many(Vec<(SourceRef, Option<Stretch>)>);
impl Past for Many {
    fn ended<'a>(&'a self, _: &'a Owner) -> BoxFuture<'a, Result<Vec<(SourceRef, At)>, Unsure>> {
        Box::pin(async move { Ok(self.0.iter().map(|(s, _)| (s.clone(), END)).collect()) })
    }
    fn stretch<'a>(
        &'a self,
        _: &'a Owner,
        source: &'a SourceRef,
    ) -> BoxFuture<'a, Result<Option<Stretch>, Unsure>> {
        Box::pin(async move {
            match self.0.iter().find(|(s, _)| s == source) {
                Some((_, None)) => Err(Unsure("damaged journal".into())),
                Some((_, s)) => Ok(s.clone()),
                None => Ok(None),
            }
        })
    }
}
fn stretch_of(id: &str, lines: Vec<Line>) -> Stretch {
    Stretch {
        source: source(id),
        session: "s".into(),
        lines,
    }
}
fn worker_on(seat: &Arc<Seat>, all: Vec<(SourceRef, Option<Stretch>)>) -> Moirai {
    Moirai::new(seat.clone(), "model".into(), "low".into()).with_past(Arc::new(Many(all)))
}
fn next_ask(w: &Moirai, owner: &Owner) -> (psys_outlets::commit::Step, psys_outlets::run::Private) {
    let Some(Todo::Ask(step, runs)) = block(w.next(owner, END)).unwrap() else {
        panic!("expected private work")
    };
    (step, *runs.first)
}
fn settle_with(seat: &Arc<Seat>, w: &Moirai, owner: &Owner, answer: Value, short: bool) -> Value {
    let (step, mut run) = next_ask(w, owner);
    if short {
        run = w.shorter(&step, &run).expect("a shorter request");
    }
    let Claimed::Yours(claim) = block(seat.claim(step.clone(), END, 100, 3)).unwrap() else {
        panic!("expected claim")
    };
    let p = w
        .read(
            &step,
            &[Asked {
                run: &run,
                answer: &Json(answer.to_string()),
            }],
        )
        .unwrap();
    let body = serde_json::from_str(&p[0].body.0).unwrap();
    assert!(matches!(
        block(seat.commit(claim, p)).unwrap(),
        Committed::Written(_)
    ));
    body
}
fn put_all(seat: &Arc<Seat>, s: &Stretch) {
    seat.put(&s.source).unwrap();
    for l in &s.lines {
        seat.put(&l.source).unwrap();
    }
}

#[test]
fn fallen_in_damaged_fork_never_returns_from_original() {
    let dir = Scratch::new();
    let owner = Owner::new("app", "person", "agent").unwrap();
    dir.open().withdraw("shared").unwrap();
    let seat = dir.open();
    let original = stretch_of(
        "original",
        vec![said("shared", By::Person, "Forgotten words.")],
    );
    let later = stretch_of("later", vec![said("unknown", By::Person, "Still here.")]);
    let w = worker_on(
        &seat,
        vec![
            (source("damaged-fork"), None),
            (original.source.clone(), Some(original)),
            (later.source.clone(), Some(later)),
        ],
    );
    let Some(Todo::Ready(step, proposal)) = block(w.next(&owner, END)).unwrap() else {
        panic!("a withdrawn stretch must advance without a request")
    };
    assert_eq!(step.basis, [source("original")]);
    assert_eq!(proposal[0].body.0, r#"{"facts":[]}"#);
    let Claimed::Yours(c) = block(seat.claim(step, END, 100, 3)).unwrap() else {
        panic!()
    };
    assert_eq!(
        block(seat.commit(c, proposal)).unwrap(),
        Committed::Written(vec![1])
    );
    let (_, run) = next_ask(&w, &owner);
    assert!(run.input.contains("Still here."));
    assert!(!run.input.contains("Forgotten words."));
}

#[test]
fn fallen_batch_filters_lines_and_notes_on_draw_retry_and_verify() {
    use std::sync::atomic::Ordering::Relaxed;
    let dir = Scratch::new();
    let seat = dir.open();
    let owner = Owner::new("app", "person", "agent").unwrap();
    let keep = said("keep", By::Person, "I sail.");
    let original = stretch_of(
        "original",
        vec![
            said("forgotten", By::Person, "Private sentence."),
            Line {
                utc_offset_min: None,
                source: source("echo"),
                of: None,
                at: SPOKEN,
                what: What::Noted {
                    plug: "opening".into(),
                    text: "Private copy.".into(),
                    from: vec![source("forgotten")],
                },
            },
            said("context", By::Agent, "Context."),
            keep.clone(),
        ],
    );
    let w = worker_on(&seat, vec![(original.source.clone(), Some(original))]);
    seat.withdraw("forgotten").unwrap();
    for calls in 1..=2 {
        let (_, run) = next_ask(&w, &owner);
        assert!(!run.input.contains("Private"));
        assert!(run.input.contains("Context."));
        assert!(run.input.contains("I sail."));
        assert_eq!(seat.fallen_calls.load(Relaxed), calls);
    }
    settle_with(
        &seat,
        &w,
        &owner,
        json!({"facts":[fact(&keep,"I sail.")]}),
        false,
    );
    seat.withdraw("context").unwrap();
    let (_, verify) = next_ask(&w, &owner);
    assert!(!verify.input.contains("Private"));
    assert!(!verify.input.contains("Context."));
    assert!(verify.input.contains("I sail."));
    settle_with(&seat, &w, &owner, json!({"keep":[0]}), false);
    assert!(block(w.next(&owner, END)).unwrap().is_none());
}

#[test]
fn fallen_uncertain_retries_and_commit_refuses_a_late_withdrawal() {
    use std::sync::atomic::Ordering::Relaxed;
    let dir = Scratch::new();
    let seat = dir.open();
    let owner = Owner::new("app", "person", "agent").unwrap();
    let line = said("kept", By::Person, "I sail.");
    let s = stretch_of(
        "original",
        vec![line.clone(), said("late", By::Agent, "Context.")],
    );
    let w = worker_on(&seat, vec![(s.source.clone(), Some(s))]);
    seat.unavailable.store(true, Relaxed);
    assert!(block(w.next(&owner, END)).is_err());
    assert!(
        block(seat.done("moirai", &owner, 0, 10))
            .unwrap()
            .is_empty()
    );
    seat.unavailable.store(false, Relaxed);
    let (step, run) = next_ask(&w, &owner);
    let Claimed::Yours(c) = block(seat.claim(step.clone(), END, 100, 3)).unwrap() else {
        panic!()
    };
    seat.withdraw("late").unwrap();
    let answer = Json(json!({"facts":[fact(&line,"I sail.")]}).to_string());
    let p = w
        .read(
            &step,
            &[Asked {
                run: &run,
                answer: &answer,
            }],
        )
        .unwrap();
    assert_eq!(
        block(seat.commit(c, p)).unwrap(),
        Committed::Refused(psys_outlets::commit::Refusal::Withdrawn)
    );
}

#[test]
fn fallen_after_draw_blocks_shortened_dispatch_and_leaves_the_continuation() {
    let dir = Scratch::new();
    let seat = dir.open();
    let owner = Owner::new("app", "person", "agent").unwrap();
    let s = stretch_of(
        "original",
        vec![
            said("a", By::Person, "One."),
            said("b", By::Person, "Two."),
            said("c", By::Person, "Three."),
            said("d", By::Person, "Four."),
            said("e", By::Person, "Forgotten."),
        ],
    );
    let w = worker_on(&seat, vec![(s.source.clone(), Some(s))]);
    let (step, run) = next_ask(&w, &owner);
    let Claimed::Yours(c) = block(seat.claim(step.clone(), END, 100, 3)).unwrap() else {
        panic!()
    };
    seat.withdraw("e").unwrap();
    let short = w.shorter(&step, &run).unwrap();
    assert!(short.input.contains("Forgotten."));
    // The host checks the original basis before sending the shortened run.
    assert_eq!(block(seat.fallen(&step.basis)).unwrap(), [source("e")]);
    assert_eq!(
        block(seat.commit(c, w.give_up(&step))).unwrap(),
        Committed::Refused(psys_outlets::commit::Refusal::Withdrawn)
    );
    let (step, run) = next_ask(&w, &owner);
    let short = w.shorter(&step, &run).unwrap();
    assert!(!short.input.contains("Forgotten."));
    let Claimed::Yours(c) = block(seat.claim(step.clone(), At(END.0 + 101), 100, 3)).unwrap()
    else {
        panic!()
    };
    let p = w
        .read(
            &step,
            &[Asked {
                run: &short,
                answer: &Json(json!({"facts":[]}).to_string()),
            }],
        )
        .unwrap();
    assert_eq!(
        block(seat.commit(c, p)).unwrap(),
        Committed::Written(vec![1])
    );
    seat.withdraw("a").unwrap();
    let (_, rest) = next_ask(&w, &owner);
    let data: Value = serde_json::from_str(&rest.input).unwrap();
    assert_eq!(data["lines"].as_array().unwrap().len(), 1);
    assert_eq!(data["lines"][0]["id"], "b");
}

#[test]
fn long_stretch_progress_is_independent_of_first_poll_readiness() {
    for pending in [true, false] {
        let dir = Scratch::new();
        let mut seat = Seat::open(&dir.0);
        seat.pending_first = pending;
        let seat = Arc::new(seat);
        block(seat.start("moirai")).unwrap();
        let owner = Owner::new("app", "person", "agent").unwrap();
        let s = stretch_of(
            "long",
            (0..24)
                .map(|i| {
                    said(
                        &format!("line-{i}"),
                        if i % 3 == 2 { By::Agent } else { By::Person },
                        "I sail.",
                    )
                })
                .collect(),
        );
        let w = worker_on(&seat, vec![(s.source.clone(), Some(s))]);
        let mut outcomes = Vec::new();
        let mut consecutive = 0;
        while let Some(todo) = block(w.next(&owner, END)).unwrap() {
            let Todo::Ask(step, runs) = todo else {
                panic!("expected a request")
            };
            let Claimed::Yours(c) = block(seat.claim(step.clone(), END, 100, 3)).unwrap() else {
                panic!()
            };
            let mut run = *runs.first;
            let mut data: Value = serde_json::from_str(&run.input).unwrap();
            // The driver allows a single shortening per claim.
            if data["lines"].as_array().unwrap().len() > 8
                && let Some(short) = w.shorter(&step, &run)
            {
                run = short;
                data = serde_json::from_str(&run.input).unwrap();
            }
            let lines = data["lines"].as_array().unwrap();
            let proposal = if lines.len() > 8 {
                consecutive += 1;
                w.give_up(&step)
            } else {
                consecutive = 0;
                let answer = if let Some(draft) = data.get("draft") {
                    json!({"keep":(0..draft["facts"].as_array().unwrap().len()).collect::<Vec<_>>()})
                } else {
                    let facts: Vec<_> = lines
                        .iter()
                        .filter(|l| l["by"] == "person")
                        .map(|l| {
                            fact(
                                &said(l["id"].as_str().unwrap(), By::Person, "I sail."),
                                "I sail.",
                            )
                        })
                        .collect();
                    json!({"facts": facts})
                };
                w.read(
                    &step,
                    &[Asked {
                        run: &run,
                        answer: &Json(answer.to_string()),
                    }],
                )
                .unwrap()
            };
            outcomes.push(proposal[0].kind.clone());
            assert!(matches!(
                block(seat.commit(c, proposal)).unwrap(),
                Committed::Written(_)
            ));
            assert!(
                consecutive < 3,
                "halted with pending={pending}: {outcomes:?}"
            );
            assert!(outcomes.len() <= 5);
        }
        assert_eq!(outcomes, ["give_up", "draft", "memory", "draft", "memory"]);
        assert_eq!(
            seat.fallen_calls.load(std::sync::atomic::Ordering::Relaxed),
            5
        );
    }
}

#[test]
fn unavailable_dispatch_guard_leaves_the_same_step_across_reopen() {
    use std::sync::atomic::Ordering::Relaxed;
    for verify in [false, true] {
        let dir = Scratch::new();
        let seat = dir.open();
        let owner = Owner::new("app", "person", "agent").unwrap();
        let line = said("a", By::Person, "I sail.");
        let s = stretch_of(
            "original",
            vec![said("b", By::Agent, "Context."), line.clone()],
        );
        let w = worker_on(&seat, vec![(s.source.clone(), Some(s.clone()))]);
        if verify {
            settle_with(
                &seat,
                &w,
                &owner,
                json!({"facts":[fact(&line,"I sail.")]}),
                false,
            );
        }
        let (step, run) = next_ask(&w, &owner);
        let Claimed::Yours(c) = block(seat.claim(step.clone(), END, 100, 3)).unwrap() else {
            panic!()
        };
        seat.unavailable.store(true, Relaxed);
        let short = w.shorter(&step, &run).unwrap();
        assert!(block(seat.fallen(&step.basis)).is_err());
        block(seat.release(c)).unwrap();
        let reopened = dir.open();
        let resumed = worker_on(&reopened, vec![(s.source.clone(), Some(s))]);
        let (again, request) = next_ask(&resumed, &owner);
        assert_eq!(step, again);
        assert_eq!(run.input, request.input);
        let request = resumed.shorter(&again, &request).unwrap();
        assert_eq!(short.input, request.input);
        assert!(block(reopened.fallen(&again.basis)).unwrap().is_empty());
        assert!(request.input.contains("I sail."));
        assert!(!request.input.contains("Context."));
        settle_with(
            &reopened,
            &resumed,
            &owner,
            if verify {
                json!({"keep":[0]})
            } else {
                json!({"facts":[]})
            },
            true,
        );
        if !verify {
            let (_, rest) = next_ask(&resumed, &owner);
            assert!(rest.input.contains("Context."));
            assert!(!rest.input.contains("I sail."));
            settle_with(&reopened, &resumed, &owner, json!({"facts":[]}), false);
        }
        assert!(block(resumed.next(&owner, END)).unwrap().is_none());
    }
}

fn supplied_fact(seat: &Arc<Seat>, owner: &Owner, id: &str, words: &str, query: &str) -> Line {
    let original = said(id, By::Person, words);
    seat.put(&original.source).unwrap();
    block(Remember::new(seat.clone()).keep(owner, &original, words, SPOKEN)).unwrap();
    let note = heard(&Recall::new(seat.clone()), owner, "previous", query).remove(0);
    Line {
        utc_offset_min: None,
        source: source(&format!("note-{id}")),
        of: None,
        at: SPOKEN,
        what: What::Noted {
            plug: "moirai.heard".into(),
            text: note.text,
            from: note.from,
        },
    }
}

fn settle_selection(
    seat: &Arc<Seat>,
    owner: &Owner,
    stretch: Stretch,
    facts: Vec<Value>,
) -> Vec<String> {
    let w = worker_on(seat, vec![(stretch.source.clone(), Some(stretch))]);
    let keep: Vec<_> = (0..facts.len()).collect();
    settle_with(seat, &w, owner, json!({"facts":facts}), false);
    let selection = settle_with(seat, &w, owner, json!({"keep":keep}), false);
    assert_eq!(selection["approved"], json!(keep));
    let mut keys = Vec::new();
    while let Some(todo) = block(w.next(owner, END)).unwrap() {
        let Todo::Ready(step, p) = todo else {
            panic!("repeated model call")
        };
        keys.push(step.key.0.clone());
        let Claimed::Yours(claim) = block(seat.claim(step, END, 100, 3)).unwrap() else {
            panic!("repeated settlement")
        };
        assert!(matches!(
            block(seat.commit(claim, p)).unwrap(),
            Committed::Written(_)
        ));
    }
    keys
}

fn recalled_once(seat: Arc<Seat>, owner: &Owner, expected: &[&str]) {
    let notes = heard(
        &Recall::new(seat.clone()),
        owner,
        "fresh",
        "meeting sail library train",
    );
    let mut actual = Vec::new();
    for note in notes {
        let data: Value = serde_json::from_str(&note.text).unwrap();
        for fact in data["facts"].as_array().unwrap() {
            actual.push(fact["text"].as_str().unwrap().to_owned());
        }
    }
    actual.sort();
    let mut wanted = expected.to_vec();
    wanted.sort();
    assert_eq!(actual, wanted);
    let rows = block(seat.read("moirai", owner, 0, 100)).unwrap();
    for words in expected {
        let count = rows
            .iter()
            .filter(|row| row.proposal.kind == "memory")
            .map(|row| {
                let body: Value = serde_json::from_str(&row.proposal.body.0).unwrap();
                body["facts"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|f| f["text"] == *words)
                    .count()
            })
            .sum::<usize>();
        assert_eq!(count, 1, "{words}");
    }
}

#[test]
fn publication_reissues_tuesday_after_an_unrelated_withdrawal() {
    let dir = Scratch::new();
    let seat = dir.open();
    let owner = Owner::new("app", "p", "a").unwrap();
    let note = supplied_fact(&seat, &owner, "first", "My meeting is Monday.", "meeting");
    let tuesday = "My meeting is Tuesday.";
    let line = said("l", By::Person, tuesday);
    let other = said("o", By::Person, "I sail.");
    let mut stretch = stretch_of("talk", vec![note, line.clone(), other.clone()]);
    put_all(&seat, &stretch);
    let mut correction = fact(&line, tuesday);
    correction["replaces"] = json!([1, 0]);
    let first = settle_selection(
        &seat,
        &owner,
        stretch.clone(),
        vec![correction.clone(), fact(&other, "I sail.")],
    );
    recalled_once(dir.open(), &owner, &[tuesday, "I sail."]);
    seat.withdraw("o").unwrap();
    stretch.lines.pop();
    stretch.source.revision += 1;
    seat.put(&stretch.source).unwrap();
    let second = settle_selection(&dir.open(), &owner, stretch, vec![correction]);
    recalled_once(dir.open(), &owner, &[tuesday]);
    assert_eq!(first, ["publish/1/talk/1", "replace/first/0-21/l"]);
    assert_eq!(second, ["publish/1/talk/2"]);
}

#[test]
fn publication_after_immediate_correction_keeps_unrelated_facts() {
    publish_after_tool(false);
}

#[test]
fn publication_with_first_of_several_corrections_already_done() {
    publish_after_tool(true);
}

fn publish_after_tool(multiple: bool) {
    let dir = Scratch::new();
    let seat = dir.open();
    let owner = Owner::new("app", "p", "a").unwrap();
    let note = supplied_fact(&seat, &owner, "first", "My meeting is Monday.", "meeting");
    let tuesday = "My meeting is Tuesday.";
    let library = "The meeting moved to the library.";
    let line = said("l", By::Person, &format!("{tuesday} {library}"));
    let other = said("o", By::Person, "I sail.");
    let mut lines = vec![note, line.clone(), other.clone()];
    let mut correction = fact(&line, library);
    correction["replaces"] = json!([1, 0]);
    let mut facts = vec![correction, fact(&other, "I sail.")];
    let mut expected = vec![tuesday, library, "I sail."];
    if multiple {
        lines.push(supplied_fact(
            &seat,
            &owner,
            "train",
            "My train is late.",
            "train",
        ));
        let update = said("arrival", By::Person, "My train is early.");
        let mut change = fact(&update, "My train is early.");
        change["replaces"] = json!([2, 0]);
        lines.push(update);
        facts.push(change);
        expected.push("My train is early.");
    }
    let stretch = stretch_of("talk", lines);
    put_all(&seat, &stretch);
    let old = block(seat.read("moirai", &owner, 0, 1)).unwrap().remove(0);
    block(Remember::new(seat.clone()).replace(&owner, selected(&old, 0), &line, tuesday, END))
        .unwrap();
    let keys = settle_selection(&seat, &owner, stretch, facts);
    recalled_once(dir.open(), &owner, &expected);
    if multiple {
        assert_eq!(keys, ["publish/1/talk/1", "replace/train/0-17/arrival"]);
    } else {
        assert_eq!(keys, ["publish/1/talk/1"]);
    }
}

#[test]
fn review_rejected_fact_requires_verification_after_withdrawal() {
    let dir = Scratch::new();
    let seat = dir.open();
    let owner = Owner::new("app", "p", "a").unwrap();
    let lines = [("a", "I sail."), ("b", "I swim."), ("c", "I ski.")]
        .map(|(id, text)| said(id, By::Person, text));
    let mut s = stretch_of("talk", lines.to_vec());
    put_all(&seat, &s);
    let w = worker_on(&seat, vec![(s.source.clone(), Some(s.clone()))]);
    settle_with(
        &seat,
        &w,
        &owner,
        json!({"facts":[fact(&lines[0],"I sail."),fact(&lines[1],"I swim."),fact(&lines[2],"I ski.")]}),
        false,
    );
    settle_with(&seat, &w, &owner, json!({"keep":[0,1]}), false);
    seat.withdraw("a").unwrap();
    s.lines.remove(0);
    s.source.revision += 1;
    seat.put(&s.source).unwrap();
    let w = worker_on(&seat, vec![(s.source.clone(), Some(s))]);
    settle_with(
        &seat,
        &w,
        &owner,
        json!({"facts":[fact(&lines[2],"I ski.")]}),
        false,
    );
    assert!(heard(&Recall::new(dir.open()), &owner, "before-check", "ski").is_empty());
    settle_with(&seat, &w, &owner, json!({"keep":[]}), false);
    assert!(heard(&Recall::new(dir.open()), &owner, "after-check", "ski").is_empty());
}

#[test]
fn review_every_object_in_both_wire_schemas_is_closed_and_required() {
    fn check(value: &Value) {
        match value {
            Value::Array(items) => items.iter().for_each(check),
            Value::Object(fields) => {
                if value["type"] == "object" || fields.contains_key("properties") {
                    assert_eq!(value["additionalProperties"], false);
                    let mut required: Vec<String> =
                        serde_json::from_value(value["required"].clone()).unwrap();
                    let mut props: Vec<_> = value["properties"]
                        .as_object()
                        .unwrap()
                        .keys()
                        .cloned()
                        .collect();
                    required.sort();
                    props.sort();
                    assert_eq!(required, props);
                }
                fields.values().for_each(check);
            }
            _ => {}
        }
    }
    let dir = Scratch::new();
    let seat = dir.open();
    let owner = Owner::new("app", "p", "a").unwrap();
    let line = said("a", By::Person, "I sail.");
    let s = stretch_of("talk", vec![line.clone()]);
    put_all(&seat, &s);
    let w = worker_on(&seat, vec![(s.source.clone(), Some(s))]);
    let (_, draw) = next_ask(&w, &owner);
    check(&serde_json::from_str(&draw.shape.schema.0).unwrap());
    let mut f = fact(&line, "I sail.");
    f["how"] = Value::Null;
    f["replaces"] = Value::Null;
    let body = settle_with(&seat, &w, &owner, json!({"facts":[f]}), false);
    assert_eq!(body["facts"][0]["quote"], "I sail.");
    let (_, verify) = next_ask(&w, &owner);
    check(&serde_json::from_str(&verify.shape.schema.0).unwrap());
}

#[test]
fn review_preserves_exact_padded_multiline_act_result() {
    let dir = Scratch::new();
    let seat = dir.open();
    let owner = Owner::new("app", "p", "a").unwrap();
    let text = "  Route 7\nvia Québec.  ";
    let line = Line {
        utc_offset_min: None,
        source: source("receipt"),
        of: None,
        at: SPOKEN,
        what: What::Did {
            tool: "send".into(),
            args: Json("{}".into()),
            how: How::Failed,
            text: text.into(),
        },
    };
    let s = stretch_of("talk", vec![line.clone()]);
    put_all(&seat, &s);
    let w = worker_on(&seat, vec![(s.source.clone(), Some(s))]);
    let mut f = fact(&line, text);
    f["text"] = json!("Sent.");
    f["how"] = json!("Failed");
    let mut trimmed = f.clone();
    trimmed["quote"] = json!(text.trim());
    for answer in [json!({"facts":[trimmed,f]}), json!({"keep":[0]})] {
        let body = settle_with(&seat, &w, &owner, answer, false);
        assert_eq!(body["facts"].as_array().unwrap().len(), 1);
        assert_eq!(body["facts"][0]["quote"], text);
        assert_eq!(body["facts"][0]["text"], "send: Failed");
    }
}

#[test]
fn review_give_up_keeps_unread_prefix_across_restart() {
    let dir = Scratch::new();
    let seat = dir.open();
    let owner = Owner::new("app", "p", "a").unwrap();
    let s = stretch_of(
        "talk",
        vec![
            said("early", By::Person, "I sail."),
            said("late", By::Person, "I swim."),
        ],
    );
    put_all(&seat, &s);
    let w = worker_on(&seat, vec![(s.source.clone(), Some(s.clone()))]);
    let (step, run) = next_ask(&w, &owner);
    let Claimed::Yours(claim) = block(seat.claim(step.clone(), END, 100, 3)).unwrap() else {
        panic!("claim")
    };
    let short = w.shorter(&step, &run).unwrap();
    assert!(short.input.contains("I swim.") && !short.input.contains("I sail."));
    assert!(matches!(
        block(seat.commit(claim, w.give_up(&step))).unwrap(),
        Committed::Written(_)
    ));
    let reopened = dir.open();
    let resumed = worker_on(&reopened, vec![(s.source.clone(), Some(s))]);
    let (next, run) = next_ask(&resumed, &owner);
    assert_ne!(next.key, step.key);
    assert!(run.input.contains("I sail.") && !run.input.contains("I swim."));
    settle_with(&reopened, &resumed, &owner, json!({"facts":[]}), false);
    assert!(block(resumed.next(&owner, END)).unwrap().is_none());
}

#[test]
fn review_repeated_line_id_does_not_starve_next_stretch() {
    let dir = Scratch::new();
    let seat = dir.open();
    let owner = Owner::new("app", "p", "a").unwrap();
    let bad = stretch_of(
        "bad",
        vec![
            said("same", By::Person, "I sail."),
            said("same", By::Person, "I swim."),
        ],
    );
    let good = stretch_of("good", vec![said("next", By::Person, "I ski.")]);
    put_all(&seat, &bad);
    put_all(&seat, &good);
    let w = worker_on(
        &seat,
        vec![
            (bad.source.clone(), Some(bad)),
            (good.source.clone(), Some(good)),
        ],
    );
    let Some(Todo::Ready(step, p)) = block(w.next(&owner, END)).unwrap() else {
        panic!("missing refusal")
    };
    assert_eq!(p[0].kind, "give_up");
    let Claimed::Yours(claim) = block(seat.claim(step, END, 100, 3)).unwrap() else {
        panic!("claim")
    };
    assert!(matches!(
        block(seat.commit(claim, p)).unwrap(),
        Committed::Written(_)
    ));
    assert_eq!(
        next_ask(&w, &owner).0.basis,
        [source("good"), source("next")]
    );
}

/// Two things from one conversation. The person corrects one of them.
#[test]
fn a_correction_leaves_the_other_memories_of_that_conversation() {
    let dir = Scratch::new();
    let seat = dir.open();
    let owner = Owner::new("app", "p", "a").unwrap();
    let (a, b) = (
        said("a", By::Person, "My appointment is Monday."),
        said("b", By::Person, "I am allergic to peanuts."),
    );
    let s = stretch_of("talk", vec![a.clone(), b.clone()]);
    put_all(&seat, &s);
    let w = worker_on(&seat, vec![(s.source.clone(), Some(s))]);
    settle_with(
        &seat,
        &w,
        &owner,
        json!({"facts":[fact(&a, "My appointment is Monday."), fact(&b, "I am allergic to peanuts.")]}),
        false,
    );
    settle_with(&seat, &w, &owner, json!({"keep":[0,1]}), false);
    let row = block(seat.read("moirai", &owner, 0, 10))
        .unwrap()
        .into_iter()
        .find(|r| r.proposal.kind == "memory")
        .unwrap();
    assert!(
        heard(&Recall::new(seat.clone()), &owner, "before", "peanuts")[0]
            .text
            .contains("allergic")
    );
    let new = said("c", By::Person, "My appointment is Tuesday.");
    seat.put(&new.source).unwrap();
    block(Remember::new(seat.clone()).replace(
        &owner,
        selected(&row, 0),
        &new,
        "My appointment is Tuesday.",
        END,
    ))
    .unwrap();
    let after = heard(&Recall::new(seat), &owner, "after", "peanuts");
    assert!(
        after.iter().any(|n| n.text.contains("allergic")),
        "the allergy is gone too: {after:?}"
    );
}
/// Too long once. The request is halved, the step is closed for the whole conversation.
#[test]
fn a_long_conversation_keeps_what_was_said_first() {
    let dir = Scratch::new();
    let seat = dir.open();
    let owner = Owner::new("app", "p", "a").unwrap();
    let lines: Vec<_> = (0..8)
        .map(|i| {
            said(
                &format!("l{i}"),
                By::Person,
                if i == 0 {
                    "I am allergic to peanuts."
                } else {
                    "The weather is fine."
                },
            )
        })
        .collect();
    let s = stretch_of("long", lines);
    put_all(&seat, &s);
    let w = worker_on(&seat, vec![(s.source.clone(), Some(s))]);
    settle_with(&seat, &w, &owner, json!({"facts":[]}), true);
    let again = block(w.next(&owner, END)).unwrap();
    assert!(
        again.is_some(),
        "the first half was never read and no step is left for it"
    );
}
/// The draft fitted, its check did not. The kept fact stands in the first line.
#[test]
fn a_shortened_check_does_not_drop_what_it_kept() {
    let dir = Scratch::new();
    let seat = dir.open();
    let owner = Owner::new("app", "p", "a").unwrap();
    let lines: Vec<_> = (0..8)
        .map(|i| {
            said(
                &format!("l{i}"),
                By::Person,
                if i == 0 {
                    "I am allergic to peanuts."
                } else {
                    "The weather is fine."
                },
            )
        })
        .collect();
    let s = stretch_of("long", lines.clone());
    put_all(&seat, &s);
    let w = worker_on(&seat, vec![(s.source.clone(), Some(s))]);
    settle_with(
        &seat,
        &w,
        &owner,
        json!({"facts":[fact(&lines[0], "I am allergic to peanuts.")]}),
        false,
    );
    let body = settle_with(&seat, &w, &owner, json!({"keep":[0]}), true);
    assert_eq!(
        body["facts"].as_array().unwrap().len(),
        1,
        "the model said keep, the record says {body}"
    );
}
/// The same noun with another particle.
#[test]
fn korean_is_recalled_with_another_particle() {
    let dir = Scratch::new();
    let seat = dir.open();
    let owner = Owner::new("app", "p", "a").unwrap();
    let line = said("k", By::Person, "보고서 마감은 금요일이야.");
    let s = stretch_of("ko", vec![line.clone()]);
    put_all(&seat, &s);
    let w = worker_on(&seat, vec![(s.source.clone(), Some(s))]);
    settle_with(
        &seat,
        &w,
        &owner,
        json!({"facts":[fact(&line, "보고서 마감은 금요일이야.")]}),
        false,
    );
    settle_with(&seat, &w, &owner, json!({"keep":[0]}), false);
    let found = |q: &str| !heard(&Recall::new(seat.clone()), &owner, q, q).is_empty();
    assert!(found("마감은 언제야?"));
    assert!(found("마감이 언제였지?"), "마감은 is found, 마감이 is not");
}
/// One conversation cannot be read, now and later. The next one can.
#[test]
fn an_unreadable_conversation_does_not_hold_back_the_others() {
    let dir = Scratch::new();
    let seat = dir.open();
    let owner = Owner::new("app", "p", "a").unwrap();
    let s = stretch_of("good", vec![said("g", By::Person, "I sail.")]);
    put_all(&seat, &s);
    seat.put(&source("bad")).unwrap();
    let w = worker_on(
        &seat,
        vec![(source("bad"), None), (s.source.clone(), Some(s))],
    );
    let next = block(w.next(&owner, END));
    assert!(
        matches!(next, Ok(Some(_))),
        "nothing is drawn any more: {:?}",
        next.err()
    );
    settle_with(&seat, &w, &owner, json!({"facts":[]}), false);
    assert!(matches!(block(w.next(&owner,END)),Err(e) if e.0=="damaged journal"));
}

#[test]
fn shortened_draws_finish_each_line_once_across_restarts() {
    let dir = Scratch::new();
    let owner = Owner::new("app", "reader", "agent").unwrap();
    let lines = (0..8)
        .map(|i| said(&format!("line/{i}"), By::Person, "I sail."))
        .collect();
    let s = stretch_of("parts", lines);
    put_all(&dir.open(), &s);
    let mut seen = Vec::new();
    for count in [8, 4, 2, 1] {
        let seat = dir.open();
        let w = worker_on(&seat, vec![(s.source.clone(), Some(s.clone()))]);
        let (step, run) = next_ask(&w, &owner);
        if count < 8 {
            assert!(step.key.0.contains("line/0"));
            assert!(step.key.0.contains(&format!("line/{}", count - 1)));
        }
        let short = count > 1;
        let asked = if short {
            w.shorter(&step, &run).unwrap()
        } else {
            run
        };
        let data: Value = serde_json::from_str(&asked.input).unwrap();
        let read = data["lines"].as_array().unwrap();
        seen.extend(read.iter().map(|l| l["id"].as_str().unwrap().to_owned()));
        let mut answer = json!({"facts":[]});
        if count == 8 {
            answer = json!({"facts":[fact(&s.lines[7],"I sail.")]});
        }
        let body = settle_with(&seat, &w, &owner, answer, short);
        if short {
            let ids: Vec<_> = (0..count / 2).map(|i| format!("line/{i}")).collect();
            assert_eq!(body["unread"], json!(ids));
        }
        if count == 8 {
            let (_, check) = next_ask(&w, &owner);
            assert_eq!(
                serde_json::from_str::<Value>(&check.input).unwrap()["lines"],
                data["lines"]
            );
            settle_with(&seat, &w, &owner, json!({"keep":[0]}), true);
        }
    }
    seen.sort();
    assert_eq!(
        seen,
        s.lines
            .iter()
            .map(|l| l.source.id.clone())
            .collect::<Vec<_>>()
    );
    let w = worker_on(&dir.open(), vec![(s.source.clone(), Some(s))]);
    assert!(block(w.next(&owner, END)).unwrap().is_none());
}

#[test]
fn corrected_span_survives_withdrawal_rereading_and_restart() {
    let owner = Owner::new("app", "reader", "agent").unwrap();
    let right = "I travel by rail.";
    let wrong = "The meeting is Monday.";
    let both = format!("{right} {wrong}");
    let line = said("shared/line", By::Person, &both);
    let mut s = stretch_of("talk", vec![line.clone()]);
    if let Some(path) = std::env::var_os("MOIRAI_REREAD_DIR") {
        let seat = Arc::new(Seat::open(&PathBuf::from(path)));
        s.source.revision = 2;
        let w = worker_on(&seat, vec![(s.source.clone(), Some(s))]);
        assert!(block(w.next(&owner, END)).unwrap().is_none());
        let recall = Recall::new(seat.clone());
        let notes = heard(&recall, &owner, "fresh", "meeting rail sailing");
        assert_eq!(notes.len(), 1);
        assert!(notes[0].text.contains("Tuesday") && notes[0].text.contains("rail"));
        assert!(!notes[0].text.contains("Monday") && !notes[0].text.contains("sailing"));
        seat.withdraw("update").unwrap();
        let later = heard(&recall, &owner, "later", "meeting rail");
        assert_eq!(later.len(), 1);
        assert!(later[0].text.contains("rail") && !later[0].text.contains("meeting"));
        return;
    }
    let dir = Scratch::new();
    let seat = dir.open();
    let other = said("gone", By::Person, "I enjoy sailing.");
    s.lines.push(other.clone());
    put_all(&seat, &s);
    let w = worker_on(&seat, vec![(s.source.clone(), Some(s.clone()))]);
    settle_with(
        &seat,
        &w,
        &owner,
        json!({"facts":[fact(&line,right),fact(&line,wrong),fact(&other,"I enjoy sailing.")]}),
        false,
    );
    settle_with(&seat, &w, &owner, json!({"keep":[0,1,2]}), false);
    let rows = block(seat.read("moirai", &owner, 0, 10)).unwrap();
    let place = selected(&rows[1], 1);
    assert_eq!((place.start, place.end), (right.len() + 1, both.len()));
    let recall = Recall::new(seat.clone());
    let mut previous = heard(&recall, &owner, "other", "rail meeting");
    let change = said("update", By::Person, "The meeting is Tuesday.");
    seat.put(&change.source).unwrap();
    block(Remember::new(seat.clone()).replace(
        &owner,
        place,
        &change,
        "The meeting is Tuesday.",
        END,
    ))
    .unwrap();
    let notice = heard(&recall, &owner, "other", "Monday");
    assert_eq!(notice.len(), 1);
    assert_eq!(
        serde_json::from_str::<Value>(&notice[0].text).unwrap()["position"],
        1
    );
    previous.extend(notice);
    let replay = Recall::new(seat.clone());
    replay.restore(&owner, "other", &previous);
    assert!(heard(&replay, &owner, "other", "Monday rail").is_empty());
    seat.withdraw("gone").unwrap();
    s.lines.pop();
    s.source.revision += 1;
    seat.put(&s.source).unwrap();
    let w = worker_on(&seat, vec![(s.source.clone(), Some(s))]);
    let body = settle_with(
        &seat,
        &w,
        &owner,
        json!({"facts":[fact(&line,wrong),fact(&line,&both),fact(&line,right)]}),
        false,
    );
    assert_eq!(body["facts"].as_array().unwrap().len(), 1);
    assert_eq!(body["facts"][0]["quote"], right);
    settle_with(&seat, &w, &owner, json!({"keep":[0]}), false);
    let (_, module) = module_path!().split_once("::").unwrap();
    let output = process::Command::new(std::env::current_exe().unwrap())
        .arg("--exact")
        .arg(format!(
            "{module}::corrected_span_survives_withdrawal_rereading_and_restart"
        ))
        .env("MOIRAI_REREAD_DIR", &dir.0)
        .output()
        .unwrap();
    let log = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && log.contains("1 passed"), "{log}");
}

/// Corrected once. Later the person forgets something else said in the same conversation, so it is read again.
#[test]
fn a_corrected_memory_does_not_come_back_when_another_line_is_forgotten() {
    let dir = Scratch::new();
    let seat = dir.open();
    let owner = Owner::new("app", "p", "a").unwrap();
    let (a, b) = (
        said("a", By::Person, "My appointment is Monday."),
        said("b", By::Person, "I sail."),
    );
    let s = stretch_of("talk", vec![a.clone(), b.clone()]);
    put_all(&seat, &s);
    let w = worker_on(&seat, vec![(s.source.clone(), Some(s.clone()))]);
    settle_with(
        &seat,
        &w,
        &owner,
        json!({"facts":[fact(&a, "My appointment is Monday."), fact(&b, "I sail.")]}),
        false,
    );
    settle_with(&seat, &w, &owner, json!({"keep":[0,1]}), false);
    let row = block(seat.read("moirai", &owner, 0, 10))
        .unwrap()
        .into_iter()
        .find(|r| r.proposal.kind == "memory")
        .unwrap();
    let new = said("c", By::Person, "My appointment is Tuesday.");
    seat.put(&new.source).unwrap();
    block(Remember::new(seat.clone()).replace(
        &owner,
        selected(&row, 0),
        &new,
        "My appointment is Tuesday.",
        END,
    ))
    .unwrap();
    assert!(
        !heard(&Recall::new(seat.clone()), &owner, "one", "appointment")
            .iter()
            .any(|n| n.text.contains("Monday"))
    );
    seat.withdraw("b").unwrap();
    let mut again = s;
    again.source.revision += 1;
    again.lines.retain(|l| l.source.id != "b");
    seat.put(&again.source).unwrap();
    let w = worker_on(&seat, vec![(again.source.clone(), Some(again))]);
    if let Ok(Some(Todo::Ask(..))) = block(w.next(&owner, END)) {
        settle_with(
            &seat,
            &w,
            &owner,
            json!({"facts":[fact(&a, "My appointment is Monday.")]}),
            false,
        );
        if let Ok(Some(Todo::Ask(..))) = block(w.next(&owner, END)) {
            settle_with(&seat, &w, &owner, json!({"keep":[0]}), false);
        }
    }
    let notes = heard(&Recall::new(seat), &owner, "two", "appointment");
    assert!(
        !notes.iter().any(|n| n.text.contains("Monday")),
        "the wrong memory is back: {}",
        notes[0].text
    );
}
