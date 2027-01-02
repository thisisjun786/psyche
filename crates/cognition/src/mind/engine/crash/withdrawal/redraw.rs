// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::mind::{claim::Claim, engine::ledger::claim_record};
use serde_json::Value;

pub(super) fn draw(worker: &Engine, step: &Step, run: &Private) -> Vec<Proposal> {
    let input: Value = serde_json::from_str(&run.input).unwrap();
    let claims: Vec<_> = input["new"]
        .as_array()
        .unwrap()
        .iter()
        .map(|line| {
            json!({"line":line["line"], "holder":line["speaker"], "kind":"fact",
               "text":line["text"]})
        })
        .collect();
    read(
        worker,
        step,
        run,
        &Json(json!({"claims":claims}).to_string()),
    )
}

pub(super) fn joint() -> (Scratch, Arc<Seat>, Engine) {
    joined(0, false)
}

#[test]
fn changed_joint_claim_routes_by_position_and_never_supplies_evidence() {
    check_joint_correction(false);
}

#[test]
fn removing_a_line_in_a_new_revision_recompares_the_survivor_with_the_correction() {
    check_joint_correction(true);
}

fn check_joint_correction(replace: bool) {
    use crate::mind::{
        claim::{Moment, Ref, Standing, Verdict, Why},
        engine::{
            ledger::{Ledger, proposals},
            link::Positions,
            order::Numbers,
            record,
        },
        thought::Offer,
    };
    let (_dir, seat, mut worker) = joint();
    let ledger = block(Ledger::load(&*seat, &owner())).unwrap();
    let m = block(worker.material(&owner(), &[1, 2], &Numbers::default())).unwrap();
    let change = Verdict {
        earlier: Ref::from(&record(1)),
        later: Ref::from(&record(2)),
        standing: Standing::Replaces(Why::Changed),
        learned_at: Moment(10),
        boundary: None,
    };
    let offer = Offer {
        verdicts: vec![change],
        ..Offer::default()
    };
    let positions = Positions::for_turn(&ledger, [1, 2].into_iter()).unwrap();
    let rows = proposals(&m, offer, Moment(10), &positions);
    assert_eq!(rows.len(), 2);
    assert_eq!(
        serde_json::from_str::<Value>(&rows[1].body.0).unwrap(),
        json!({"earlier":1,"later":2,"reason":"changed","joint":{"coverage":3,"positions":[0,1]}})
    );
    let step = ledger.step(
        &owner(),
        "think/1/period/question/2/0".into(),
        vec![record(1), record(2)],
    );
    write(&seat, step, rows);
    if replace {
        remove_first_line(&mut worker);
    } else {
        seat.withdraw("home").unwrap();
    }
    let (step, run) = ask(&worker);
    write(&seat, step.clone(), draw(&worker, &step, &run));
    let (compare, run) = ask(&worker);
    assert_eq!(compare.basis, [record(2), record(6)]);
    assert!(!run.input.contains("Oslo"));
    assert_eq!(run.label, "moirai_period");
    let view = block(worker.recall_view(&owner())).unwrap();
    assert!(block(view.claims(&owner(), &[5])).unwrap().is_empty());
    assert!(block(view.verdicts(&owner(), &[2, 6])).unwrap().is_empty());
    let trace = block(crate::mind::recall::trace(&*view, &owner(), 6)).unwrap();
    assert!(trace.bases.is_empty());
    assert_eq!(trace.versions.len(), 1);
    assert_eq!(
        trace.versions[0].claim.rests_on(),
        [psys_outlets::outlets::SourceRef {
            id: "pets".into(),
            revision: 1
        }]
    );
    // Trace includes one neighbouring line of context, not a second root.
    assert_eq!(trace.lines.len(), 2);
    assert_eq!(trace.lines[1].source.id, "bye");
    assert_eq!(trace.lines[0].source.id, "pets");
    let rows=read(&worker,&compare,&run,&Json(json!({"answers":[{"id":0,"decision":"changed","correction":""}],"through":0,"others":"compatible"}).to_string()));
    write(&seat, compare, rows);
    assert!(block(worker.next(&owner(), NOW)).unwrap().is_none());
    // The surviving pair is still compared, but neither claim has a
    // validity date. Redrawing one cannot make the other a successor.
    let redrawn = block(worker.view.claims(&owner(), &[6])).unwrap();
    assert_eq!(redrawn[0].replaced_by, None);
    assert_eq!(redrawn[0].undecided, [2]);
}

fn joined(first: usize, overlap: bool) -> (Scratch, Arc<Seat>, Engine) {
    let (dir, seat, mut worker) = setup();
    worker.thoughts.clear();
    let (step, run) = ask(&worker);
    // The wire format offers one line per item. Commit a joint observation
    // through the seat, keeping the original word-free coverage and third claim.
    let mut rows = draw(&worker, &step, &run);
    let mut combined: Claim = serde_json::from_str(&rows[first].body.0).unwrap();
    let second: Claim = serde_json::from_str(&rows[first + 1].body.0).unwrap();
    combined.evidence.extend(second.evidence);
    combined.text.push_str(&second.text);
    rows[first] = claim_record(&combined);
    if overlap {
        let (report, claims) = rows.split_last_mut().unwrap();
        let mut body: Value = serde_json::from_str(&report.body.0).unwrap();
        crate::mind::engine::extract::note_joint_evidence(&mut body, claims);
        report.body = Json(body.to_string());
    } else {
        rows.remove(first + 1);
    }
    write(&seat, step, rows);
    assert!(block(worker.next(&owner(), NOW)).unwrap().is_none());
    (dir, seat, worker)
}

fn remove_first_line(worker: &mut Engine) {
    let ended = block(worker.past.ended(&owner())).unwrap();
    let mut talk = block(worker.past.stretch(&owner(), &ended[0].0))
        .unwrap()
        .unwrap();
    talk.lines.remove(0);
    talk.source.revision += 1;
    worker.past = Arc::new(fixture::Talk(talk));
}

#[test]
fn revised_stretch_reopens_only_the_joint_observation() {
    let (_dir, seat, mut worker) = joint();
    seat.withdraw("home").unwrap();
    remove_first_line(&mut worker);
    let mut batch = block(worker.ready(&owner(), 8)).unwrap();
    assert_eq!(batch.len(), 1);
    let Todo::Ask(step, runs) = batch.pop().unwrap() else {
        panic!()
    };
    assert!(!runs.first.input.contains("Oslo") && !runs.first.input.contains("Bye!"));
    let rows = draw(&worker, &step, &runs.first);
    assert_eq!(rows[0].made_from[0].id, "pets");
    write(&seat, step, rows);
    assert!(block(worker.next(&owner(), NOW)).unwrap().is_none());
}

#[test]
fn partial_withdrawal_restores_only_the_surviving_evidence() {
    let (_dir, seat, worker) = joint();
    seat.withdraw("home").unwrap();
    let mut requests = 0;
    while let Some(todo) = block(worker.next(&owner(), NOW)).unwrap() {
        let Todo::Ask(step, runs) = todo else {
            panic!("expected a draw")
        };
        requests += 1;
        assert_eq!(requests, 1);
        assert!(!runs.first.input.contains("Oslo"));
        let input: Value = serde_json::from_str(&runs.first.input).unwrap();
        assert_eq!(input["new"].as_array().unwrap().len(), 1);
        assert_eq!(input["new"][0]["text"], "I have two cats.");
        let proposals = draw(&worker, &step, &runs.first);
        assert_eq!(proposals.len(), 2);
        assert_eq!(proposals[0].kind, kind::CLAIM);
        assert_eq!(proposals[1].kind, kind::LEFT_OUT);
        write(&seat, step, proposals);
    }
    let rows = snapshot(&seat).rows;
    assert!(rows.iter().all(|r| !r.proposal.body.0.contains("Oslo")));
    let claims: Vec<_> = rows
        .iter()
        .filter(|r| r.proposal.kind == kind::CLAIM)
        .map(|r| {
            r.proposal
                .made_from
                .iter()
                .map(|s| s.id.as_str())
                .collect::<Vec<_>>()
        })
        .collect();
    assert_eq!(claims, [vec!["bye"], vec!["pets"]]);
    assert_eq!(requests, 1);
}

#[test]
fn crash_after_fall_replays_the_draw_but_not_a_settled_empty_answer() {
    let (dir, seat, worker) = joint();
    seat.withdraw("pets").unwrap();
    let expected = ask(&worker);
    drop((worker, seat));
    let seat = Arc::new(Seat::open(&dir.0));
    let open = || {
        let mut worker = fixture::engine(seat.clone());
        worker.thoughts.clear();
        worker
    };
    let worker = open();
    let (step, run) = ask(&worker);
    assert_eq!((step.clone(), run.clone()), expected);
    assert!(!run.input.contains("cats"));
    let rows = read(
        &worker,
        &step,
        &run,
        &Json(json!({"claims":[]}).to_string()),
    );
    write(&seat, step, rows);
    assert!(block(open().next(&owner(), NOW)).unwrap().is_none());
}

#[test]
fn withdrawing_both_before_or_during_redraw_never_restores_either() {
    for pending in [false, true] {
        let (_dir, seat, worker) = joint();
        seat.withdraw("home").unwrap();
        if pending {
            let (step, run) = ask(&worker);
            let Claimed::Yours(c) = block(seat.claim(step.clone(), NOW, HOLD, 3)).unwrap() else {
                panic!()
            };
            seat.withdraw("pets").unwrap();
            let rows = draw(&worker, &step, &run);
            assert_eq!(
                block(seat.commit(c, rows)).unwrap(),
                Committed::Refused(Refusal::Withdrawn)
            );
            block(worker.follow(&owner(), &Cancel::default())).unwrap();
            assert!(worker.request(&step).is_none());
        } else {
            seat.withdraw("pets").unwrap();
        }
        assert!(block(worker.next(&owner(), NOW)).unwrap().is_none());
        let rows = snapshot(&seat).rows;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].proposal.made_from[0].id, "bye");
        assert!(!format!("{rows:?}").contains("cats"));
        assert!(!format!("{rows:?}").contains("Oslo"));
    }
}

#[test]
fn context_withdrawal_after_another_follower_caught_up_rebuilds_only_the_pending_draw() {
    let (_dir, seat, worker) = joined(1, false);
    let other = Engine::new(
        seat.clone(),
        worker.past.clone(),
        worker.view.clone(),
        "fixture".into(),
    );
    seat.withdraw("bye").unwrap();
    block(other.follow(&owner(), &Cancel::default())).unwrap();
    let (pending, run) = ask(&worker);
    let input: Value = serde_json::from_str(&run.input).unwrap();
    assert_eq!(input["context_only"][0]["text"], "I live in Oslo.");
    assert!(!run.input.contains("Bye!"));
    seat.withdraw("home").unwrap();
    block(other.follow(&owner(), &Cancel::default())).unwrap();
    let (step, clean) = ask(&worker);
    assert!(worker.request(&pending).is_none());
    assert!(!clean.input.contains("Oslo") && !clean.input.contains("Bye!"));
    let rows = draw(&worker, &step, &clean);
    write(&seat, step, rows);
    assert!(block(worker.next(&owner(), NOW)).unwrap().is_none());
    let live = snapshot(&seat).rows;
    assert_eq!(
        live.iter()
            .filter(|r| r.proposal.kind == kind::CLAIM)
            .count(),
        1
    );
    assert!(!format!("{live:?}").contains("Oslo"));
    assert!(!format!("{live:?}").contains("Bye!"));
}

#[test]
fn redraw_does_not_duplicate_an_independent_claim_on_the_same_line() {
    let (_dir, seat, worker) = joined(0, true);
    seat.withdraw("home").unwrap();
    let before = snapshot(&seat).rows;
    let (step, run) = ask(&worker);
    let rows = draw(&worker, &step, &run);
    write(&seat, step, rows);
    assert!(block(worker.next(&owner(), NOW)).unwrap().is_none());
    let after = snapshot(&seat).rows;
    assert_eq!(&after[..before.len()], before);
    assert_eq!(after.len(), before.len() + 1);
    assert_eq!(after.last().unwrap().proposal.kind, kind::LEFT_OUT);
}

#[test]
fn redraw_resumes_an_oversized_survivor_until_its_last_fragment() {
    use crate::mind::claim::Ref;
    use psys_outlets::past::{By, What};

    let (_dir, seat, worker) = setup();
    let ended = block(worker.past.ended(&owner())).unwrap();
    let mut talk = block(worker.past.stretch(&owner(), &ended[0].0))
        .unwrap()
        .unwrap();
    talk.lines.truncate(2);
    let words = format!("{}I have two cats.", "🧭".repeat(35_000));
    talk.lines[1].what = What::Said {
        by: By::Person,
        text: words.clone(),
    };

    // A legacy joint claim has fallen. Only its word-free coverage survives.
    let ids: Vec<_> = talk.lines.iter().map(|l| Ref::from(&l.source)).collect();
    let step = block(worker.ledger(&owner())).unwrap().step(
        &owner(),
        "form/1/talk/1/0".into(),
        vec![talk.source.clone()],
    );
    write(
        &seat,
        step,
        vec![Proposal {
            kind: kind::LEFT_OUT.into(),
            at: NOW,
            body: Json(json!({"ids":ids,"joint":[ids]}).to_string()),
            made_from: vec![],
        }],
    );
    seat.withdraw("home").unwrap();
    let mut restored = String::new();
    for i in 0..4 {
        let mut engine = fixture::engine(seat.clone());
        engine.thoughts.clear();
        engine.past = Arc::new(fixture::Talk(talk.clone()));
        if i == 3 {
            assert!(block(engine.next(&owner(), NOW)).unwrap().is_none());
            break;
        }
        let (step, run) = ask(&engine);
        assert!(step.key.0.contains("/again/"));
        let input: Value = serde_json::from_str(&run.input).unwrap();
        let line = &input["new"][0];
        let fragment = line["text"].as_str().unwrap();
        restored.push_str(fragment);
        let claims = if fragment.ends_with("cats.") {
            json!([{"line":line["line"],"holder":"Nia","kind":"fact","text":"I have two cats."}])
        } else {
            json!([])
        };
        let rows = read(
            &engine,
            &step,
            &run,
            &Json(json!({"claims":claims}).to_string()),
        );
        write(&seat, step, rows);
        if i == 0 {
            talk.source.revision += 1;
        }
    }
    assert_eq!(restored, words);
    let rows = snapshot(&seat).rows;
    let claim = rows
        .iter()
        .find(|r| r.proposal.kind == kind::CLAIM)
        .unwrap();
    assert_eq!(claim.proposal.made_from, [talk.lines[1].source.clone()]);
}
