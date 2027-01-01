// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::mind::{
    claim::{Moment, Standing, Verdict},
    engine::record,
    period::Period,
    recall::{Query, recall},
};
use psys_outlets::commit::RecordReader;
use psys_outlets::{Cancel, outlets::Note};

const FIRST: &str = "Orchard logged the riverside walk of 3 km.";
const SECOND: &str = "Orchard reported the riverside walk of 3 km.";
const OTHER: &str = "Harbor logged the riverside walk of 3 km.";

fn open(dir: &Path) -> (Arc<Seat>, Engine) {
    let seat = Arc::new(Seat::open(dir));
    block(seat.start(NAME)).unwrap();
    let talks = [FIRST, SECOND, "Orchard logged 5 km.", OTHER]
        .into_iter()
        .zip(1..)
        .map(|(text, n)| Stretch {
            source: SourceRef {
                id: format!("talk{n}"),
                revision: 1,
            },
            session: format!("day{n}"),
            lines: vec![Line {
                source: source_line(n),
                of: None,
                utc_offset_min: None,
                at: At(n),
                what: What::Said {
                    by: By::Person,
                    text: text.into(),
                },
            }],
        })
        .collect();
    let engine = Engine::new(
        seat.clone(),
        Arc::new(Talks(talks)),
        Arc::new(MemoryView::default()),
        "fixture".into(),
    )
    .with_thought(Arc::new(Period))
    .with_thought(Arc::new(Page));
    (seat, engine)
}

// Only model answers are scripted. Let the worker choose every step,
// including whether the withdrawal requires another comparison.
fn settle(seat: &Seat, engine: &Engine, decision: Option<Standing>) {
    while let Some(todo) = block(engine.next(&owner(), NOW)).unwrap() {
        let (step, rows) = match todo {
            Todo::Ready(step, rows) => (step, rows),
            Todo::Ask(step, runs) => {
                let run = &runs.first;
                let input: Value = serde_json::from_str(&run.input).unwrap();
                let answer = match run.label.as_str() {
                    "form_draw" => {
                        assert!(
                            decision.is_some(),
                            "a verdict withdrawal must not redraw the originals"
                        );
                        let row = &input["new"][0];
                        let text = row["text"].as_str().unwrap();
                        let subject = text.split_whitespace().next().unwrap();
                        let distance = if text.contains("5 km") {
                            "5 km"
                        } else {
                            "3 km"
                        };
                        json!({"claims":[{"line":1,"holder":row["speaker"],"kind":"event","text":text,
                            "relation":[subject,"walked",distance]}]})
                    }
                    "moirai_period" => {
                        let pairs = input.as_array().unwrap();
                        let mut answers = vec![];
                        for pair in pairs {
                            let (other, label) = match decision {
                                Some(Standing::Repeats) => (SECOND, "repeat"),
                                Some(Standing::Undecided) => (OTHER, "undecided"),
                                _ => continue,
                            };
                            if pair["old"]["text"] == FIRST && pair["fresh"]["text"] == other {
                                answers.push(
                                    json!({"id":pair["id"],"decision":label,"correction":""}),
                                );
                            }
                        }
                        json!({"answers":answers,"through":pairs.last().unwrap()["id"],"others":"compatible"})
                    }
                    label => panic!("unexpected question {label}"),
                };
                let rows = engine
                    .read(
                        &step,
                        &[Asked {
                            run,
                            answer: &Json(answer.to_string()),
                        }],
                    )
                    .unwrap();
                (step, rows)
            }
        };
        write(seat, lease(seat, step, NOW), rows);
    }
}

fn recalled(seat: &Seat, engine: &Engine) -> Result<Option<Note>, Unsure> {
    let o = owner();
    let view = block(engine.recall_view(&o)).unwrap();
    let mut query = Query::new(&o, "Orchard", Moment(100));
    query.seat = Some(seat);
    block(recall(&*view, &query)).map(|r| r.note)
}

fn withdraw(seat: &Seat, engine: &Engine, standing: Standing, label: &str) {
    settle(seat, engine, Some(standing));
    let saved = snapshot(seat);
    let verdict = saved
        .rows
        .iter()
        .find(|r| {
            r.proposal.kind == kind::VERDICT
                && serde_json::from_str::<Verdict>(&r.proposal.body.0)
                    .unwrap()
                    .standing
                    == standing
        })
        .unwrap();
    let page = latest(seat);
    assert_eq!(page.about, ["Orchard"]);
    assert!(page.text.contains(label), "{}", page.text);
    let row = saved
        .rows
        .iter()
        .find(|r| {
            r.proposal.kind == kind::CLAIM
                && serde_json::from_str::<Claim>(&r.proposal.body.0).unwrap() == page
        })
        .unwrap();
    assert!(row.proposal.made_from.contains(&record(verdict.seq)));
    let old = record(row.seq);
    let before = recalled(seat, engine).unwrap().unwrap();
    assert!(
        before.from.contains(&old) && before.text.contains(label),
        "{}",
        before.text
    );
    seat.withdraw(&record(verdict.seq).id).unwrap();
    assert_eq!(
        block(seat.fallen(std::slice::from_ref(&old))).unwrap(),
        std::slice::from_ref(&old)
    );
    // Even the still-stale view must not publish the page.
    match recalled(seat, engine) {
        Err(Unsure(reason)) => assert_eq!(reason, "withdrawn during recall"),
        Ok(note) => assert!(note.is_none_or(|n| !n.from.contains(&old) && !n.text.contains(label))),
    }
    block(engine.follow(&owner(), &Cancel::default())).unwrap();
    assert!(
        block(engine.view.claims(&owner(), &[row.seq]))
            .unwrap()
            .is_empty()
    );
    let after = recalled(seat, engine).unwrap().unwrap();
    assert!(
        !after.from.contains(&old) && !after.text.contains(label),
        "{}",
        after.text
    );
}

fn redraw(seat: &Seat, engine: &Engine) {
    settle(seat, engine, None);
    let page = latest(seat);
    assert!(page.text.contains("total 11 km"), "{}", page.text);
    assert!(!page.text.contains("Undecided"));
    let note = recalled(seat, engine).unwrap().unwrap();
    assert!(note.text.contains("total 11 km"), "{}", note.text);
}

#[test]
fn withdrawn_repeat_recounts_after_process_death() {
    if let Some((dir, _)) = process::child() {
        let (seat, engine) = open(&dir);
        withdraw(&seat, &engine, Standing::Repeats, "total 8 km");
        process::pause_step(0);
        panic!("child resumed before redraw");
    }
    let dir = Scratch::new();
    process::kill_current_test(&dir.0, 0);
    let (seat, engine) = open(&dir.0);
    redraw(&seat, &engine);
}

#[test]
fn withdrawn_cross_subject_decision_removes_disputed_label() {
    let dir = Scratch::new();
    let (seat, engine) = open(&dir.0);
    withdraw(&seat, &engine, Standing::Undecided, "Undecided");
    redraw(&seat, &engine);
}
