// SPDX-License-Identifier: MIT
use super::*;
use crate::mind::{
    claim::{Claim, Kind, Ref},
    engine::{ledger::claim_record, record},
    ports::Scope,
    recall::MemoryView,
};
use psyche_outlets::past::{By, Stretch, What};

fn original(worker: &Engine) -> Stretch {
    let ended = block(worker.past.ended(&owner())).unwrap();
    block(worker.past.stretch(&owner(), &ended[0].0))
        .unwrap()
        .unwrap()
}

fn revise(worker: &mut Engine, new_id: bool) {
    let mut talk = original(worker);
    talk.source.revision += 1;
    let tail = talk
        .lines
        .iter_mut()
        .find(|l| l.source.id == "pets")
        .unwrap();
    if new_id {
        tail.source.id = "animals".into();
    } else {
        tail.source.revision += 1;
    }
    tail.what = What::Said {
        by: By::Person,
        text: "I have dogs.".into(),
    };
    worker.past = Arc::new(fixture::Talk(talk));
}

fn observations(seat: &Seat, worker: &mut Engine) -> Vec<u64> {
    // The first 24 lines and the last line go through separate extraction calls.
    let mut talk = original(worker);
    let filler = talk.lines.pop().unwrap();
    talk.lines.splice(
        1..1,
        (1..24).map(|i| {
            let mut line = filler.clone();
            line.source.id = format!("filler-{i}");
            line
        }),
    );
    worker.past = Arc::new(fixture::Talk(talk));
    for (n, text) in [(1, "I live in Oslo."), (25, "I have two cats.")] {
        let (step, run) = ask(worker);
        assert_eq!(run.label, "form_draw");
        let answer =
            json!({"claims":[{"line":n,"quote":text,"text":text,"holder":"Nia","kind":"fact"}]});
        let proposals = read(worker, &step, &run, &Json(answer.to_string()));
        write(seat, step, proposals);
    }
    let facts: Vec<_> = snapshot(seat)
        .rows
        .into_iter()
        .filter(|r| r.proposal.kind == kind::CLAIM)
        .collect();
    let reading = |text: &str, parents: &[usize]| {
        let mut claim: Claim = serde_json::from_str(&facts[0].proposal.body.0).unwrap();
        claim.kind = Kind::Reading;
        claim.holder = owner().agent().into();
        claim.text = text.into();
        // A derived reading may depend on a parent without quoting it directly.
        claim.evidence.clear();
        claim.derived_from = parents
            .iter()
            .map(|&i| Ref::from(&record(facts[i].seq)))
            .collect();
        claim_record(&claim)
    };
    let basis = facts.iter().map(|r| record(r.seq)).collect();
    let step = block(worker.ledger(&owner())).unwrap().step(
        &owner(),
        "think/1/reading/test".into(),
        basis,
    );
    write(
        seat,
        step,
        vec![reading("Home is Oslo", &[0]), reading("Oslo cats", &[0, 1])],
    );
    block(worker.follow(&owner(), &Cancel::default())).unwrap();
    let ids: Vec<_> = snapshot(seat)
        .rows
        .into_iter()
        .filter(|r| r.proposal.kind == kind::CLAIM)
        .map(|r| r.seq)
        .collect();
    assert_eq!(block(worker.view.claims(&owner(), &ids)).unwrap().len(), 4);
    ids
}

#[test]
fn reopening_before_extraction_retires_a_replaced_line_even_when_its_id_changes() {
    check_reopening(false);
}

#[test]
fn reopening_before_extraction_reconciles_legacy_lines_without_a_stretch() {
    check_reopening(true);
}

fn check_reopening(legacy: bool) {
    let (_dir, seat, mut worker) = setup();
    assert!(heard(&worker).contains("cats"));
    if legacy {
        let lines = block(worker.view.lines(
            &owner(),
            &[Ref {
                id: "pets".into(),
                revision: 1,
            }],
            2,
        ))
        .unwrap();
        assert!(lines.iter().any(|l| l.source.id == "pets"));
        block(worker.view.clear(&owner())).unwrap();
        assert!(
            block(
                worker
                    .view
                    .supplement(&owner(), Default::default(), &lines, &[])
            )
            .unwrap()
        );
    }
    assert!(snapshot(&seat).rows.is_empty());
    revise(&mut worker, true);
    let restarted = Engine::new(
        seat,
        worker.past.clone(),
        worker.view.clone(),
        "test".into(),
    );
    let note = heard(&restarted);
    assert!(note.contains("Oslo") && !note.contains("cats"), "{note}");
    let view = block(restarted.recall_view(&owner())).unwrap();
    for (word, count) in [("cats", 0), ("dogs", 1), ("Oslo", 1)] {
        assert_eq!(
            block(view.by_words(&owner(), word, Scope::default(), 20))
                .unwrap()
                .len(),
            count
        );
    }
}

#[test]
fn revised_tail_invalidates_only_its_fact_and_joint_reading_before_redraw_and_on_replay() {
    for new_id in [false, true] {
        let (_dir, seat, mut worker) = setup();
        let ids = observations(&seat, &mut worker);
        revise(&mut worker, new_id);
        let check = |engine: &Engine| {
            block(engine.follow(&owner(), &Cancel::default())).unwrap();
            let view = block(engine.recall_view(&owner())).unwrap();
            let rows = block(view.claims(&owner(), &ids)).unwrap();
            assert_eq!(
                rows.iter().map(|r| r.seq).collect::<Vec<_>>(),
                [ids[0], ids[2]]
            );
            assert_eq!(rows[1].claim.text, "Home is Oslo");
            let edits = crate::mind::edit::Edits(seat.clone());
            let listing = block(edits.list(&owner(), &*view, 0)).unwrap();
            assert_eq!(listing.claims, rows);
            assert!(
                block(view.by_words(&owner(), "cats", Scope::default(), 20))
                    .unwrap()
                    .is_empty()
            );
            assert_eq!(
                block(view.by_words(&owner(), "dogs", Scope::default(), 20))
                    .unwrap()
                    .len(),
                1
            );
        };
        if new_id {
            // The journal changed while the process was offline.
            worker = Engine::new(
                seat.clone(),
                worker.past.clone(),
                worker.view.clone(),
                "test".into(),
            )
            .with_thought(worker.thoughts[0].clone());
        }
        check(&worker);
        let fresh = Engine::new(
            seat.clone(),
            worker.past.clone(),
            Arc::new(MemoryView::default()),
            "test".into(),
        );
        check(&fresh);
        let (step, run) = ask(&worker);
        assert_eq!(run.label, "form_draw");
        assert!(!run.input.contains("Oslo") && run.input.contains("dogs"));
        write(&seat, step.clone(), redraw::draw(&worker, &step, &run));
        let (_, run) = ask(&worker);
        assert_eq!(run.label, "moirai_summary");
        assert!(!run.input.contains("cats"));
        let view = block(worker.recall_view(&owner())).unwrap();
        assert_eq!(
            block(view.by_words(&owner(), "dogs", Scope::default(), 20))
                .unwrap()
                .len(),
            2
        );
    }
}

#[test]
fn deleting_one_finished_summary_does_not_repeat_the_other() {
    let (_dir, seat, mut worker) = setup();
    for _ in 0..4 {
        advance(&seat, &worker);
    }
    let Some(Todo::Ready(step, rows)) = block(worker.next(&owner(), NOW)).unwrap() else {
        panic!("expected summary completion");
    };
    write(&seat, step, rows);
    assert!(block(worker.next(&owner(), NOW)).unwrap().is_none());
    let mut talk = original(&worker);
    talk.source.revision += 1;
    talk.lines.retain(|line| line.source.id != "pets");
    worker.past = Arc::new(fixture::Talk(talk));
    let reopened = Engine::new(
        seat.clone(),
        worker.past.clone(),
        Arc::new(MemoryView::default()),
        "fixture".into(),
    )
    .with_thought(worker.thoughts[0].clone());
    for engine in [&worker, &reopened] {
        let next = block(engine.next(&owner(), NOW)).unwrap();
        if let Some(Todo::Ask(_, runs)) = next {
            panic!("repeated {} on {}", runs.first.label, runs.first.input);
        }
        assert!(next.is_none());
        let ids: Vec<_> = snapshot(&seat).rows.iter().map(|row| row.seq).collect();
        let visible = block(engine.view.claims(&owner(), &ids)).unwrap();
        assert_eq!(visible.len(), 2);
        assert!(visible.iter().all(|r| r.claim.text.contains("Oslo")));
    }
}

#[test]
fn a_revised_source_expires_an_inflight_reflection_without_withdrawing_the_new_words() {
    let (_dir, seat, mut worker) = setup();
    advance(&seat, &worker);
    advance(&seat, &worker);
    let (pending, run) = ask(&worker);
    assert_eq!(run.label, "moirai_summary");
    revise(&mut worker, false);
    block(worker.follow(&owner(), &Cancel::default())).unwrap();
    assert!(
        worker
            .read(
                &pending,
                &[Asked {
                    run: &run,
                    answer: &fixture::answer(&run)
                }]
            )
            .is_err()
    );
    assert!(heard(&worker).contains("Oslo"));
}

#[test]
fn reflection_rechecks_the_journal_even_if_the_indexed_revision_looks_current() {
    let (_dir, seat, mut worker) = setup();
    advance(&seat, &worker);
    advance(&seat, &worker);
    let mut talk = original(&worker);
    talk.lines[0].what = What::Said {
        by: By::Person,
        text: "I live in Rome.".into(),
    };
    worker.past = Arc::new(fixture::Talk(talk));
    assert!(block(worker.next(&owner(), NOW)).is_err());
}

#[test]
fn editing_joint_evidence_reopens_the_surviving_line_without_a_withdrawal() {
    let (_dir, _seat, mut worker) = redraw::joint();
    revise(&mut worker, false);
    let batch = block(worker.ready(&owner(), 8)).unwrap();
    let inputs: Vec<_> = batch
        .into_iter()
        .map(|todo| {
            let Todo::Ask(_, runs) = todo else {
                panic!("draw expected")
            };
            let input: serde_json::Value = serde_json::from_str(&runs.first.input).unwrap();
            assert_eq!(input["new"].as_array().unwrap().len(), 1);
            input["new"][0]["text"].as_str().unwrap().to_owned()
        })
        .collect();
    assert_eq!(inputs, ["I live in Oslo.", "I have dogs."]);
}
