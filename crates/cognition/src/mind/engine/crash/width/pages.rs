// SPDX-License-Identifier: MIT
use super::*;
use crate::mind::{claim::Kind, page::Page};
mod decisions;

fn open_pages(seat: &Arc<Seat>, count: u64) -> Engine {
    let source = |id| SourceRef { id, revision: 1 };
    let talks = (0..count)
        .step_by(5)
        .map(|start| Stretch {
            source: source(format!("talk{start}")),
            session: format!("session{start}"),
            lines: (start..count.min(start + 5))
                .map(|n| Line {
                    of: None,
                    utc_offset_min: None,
                    source: source(format!("line{n}")),
                    at: At(n + 1),
                    what: What::Said {
                        by: By::Person,
                        text: format!("Orchard parcel{n:03}."),
                    },
                })
                .collect(),
        })
        .collect();
    Engine::new(
        seat.clone(),
        Arc::new(Talks(talks)),
        Arc::new(MemoryView::default()),
        "fixture".into(),
    )
    .with_thought(Arc::new(Page))
}

fn observations(engine: &Engine, step: &Step, run: &Private) -> Vec<Proposal> {
    assert_eq!(run.label, "form_draw");
    let input: Value = serde_json::from_str(&run.input).unwrap();
    let claims: Vec<_> = input["new"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            json!({"line":row["line"],"text":row["text"],"quote":row["text"],
            "holder":row["speaker"],"kind":"event","about":["Orchard"]})
        })
        .collect();
    engine
        .read(
            step,
            &[Asked {
                run,
                answer: &Json(json!({"claims":claims}).to_string()),
            }],
        )
        .unwrap()
}

fn drain(seat: &Seat, engine: &Engine) {
    while let Some(todo) = block(engine.next(&owner(), NOW)).unwrap() {
        match todo {
            Todo::Ready(step, rows) => write(seat, lease(seat, step, NOW), rows),
            Todo::Ask(step, runs) => {
                let rows = observations(engine, &step, &runs.first);
                write(seat, lease(seat, step, NOW), rows);
            }
        }
    }
}

#[test]
fn fallen_page_is_rebuilt_once_from_survivors_and_the_redrawn_observation() {
    let dir = Scratch::new();
    let seat = Arc::new(Seat::open(&dir.0));
    block(seat.start(NAME)).unwrap();
    let engine = open_pages(&seat, 6);
    let (step, run) = forms(&engine, 1).pop().unwrap();
    let mut rows = observations(&engine, &step, &run);
    let mut joint: Claim = serde_json::from_str(&rows[0].body.0).unwrap();
    let second: Claim = serde_json::from_str(&rows.remove(1).body.0).unwrap();
    joint.evidence.extend(second.evidence);
    joint.text.push_str(&second.text);
    rows[0] = crate::mind::engine::ledger::claim_record(&joint);
    write(&seat, lease(&seat, step, NOW), rows);
    drain(&seat, &engine);
    assert!(latest(&seat).text.contains("parcel000"));

    seat.withdraw("line0");
    let (step, run) = forms(&engine, 1).pop().unwrap();
    assert!(!run.input.contains("parcel000"));
    let rows = observations(&engine, &step, &run);
    assert_eq!(rows[0].made_from, [source_line(1)]);
    write(&seat, lease(&seat, step, NOW), rows);
    let redrawn = snapshot(&seat)
        .rows
        .into_iter()
        .find(|r| r.proposal.made_from == [source_line(1)])
        .unwrap();
    let mut pages = 0;
    while let Some(todo) = block(engine.next(&owner(), NOW)).unwrap() {
        let Todo::Ready(step, rows) = todo else {
            panic!("unexpected question")
        };
        pages += rows.iter().filter(|p| p.kind == kind::CLAIM).count();
        write(&seat, lease(&seat, step, NOW), rows);
    }
    assert_eq!(pages, 1);
    let page = latest(&seat);
    assert!(
        page.rests_on()
            .contains(&crate::mind::engine::record(redrawn.seq))
    );
    assert_eq!(page.derived_from.len(), 5);
    for n in 1..6 {
        assert!(page.text.contains(&format!("parcel{n:03}")));
        seat.withdraw(&format!("line{n}"));
    }
    assert!(!page.text.contains("parcel000"));
    assert!(
        block(open_pages(&seat, 6).next(&owner(), NOW))
            .unwrap()
            .is_none()
    );
    assert!(
        snapshot(&seat)
            .rows
            .iter()
            .all(|r| r.proposal.kind != kind::CLAIM)
    );
}

fn source_line(n: u64) -> SourceRef {
    SourceRef {
        id: format!("line{n}"),
        revision: 1,
    }
}

fn latest(seat: &Seat) -> Claim {
    snapshot(seat)
        .rows
        .iter()
        .rev()
        .filter(|r| r.proposal.kind == kind::CLAIM)
        .map(|r| serde_json::from_str::<Claim>(&r.proposal.body.0).unwrap())
        .find(|c| c.kind == Kind::Page)
        .unwrap()
}

#[test]
fn long_timeline_revises_and_rebuilds_after_middle_withdrawal() {
    let dir = Scratch::new();
    let seat = Arc::new(Seat::open(&dir.0));
    block(seat.start(NAME)).unwrap();
    drain(&seat, &open_pages(&seat, 60));
    let engine = open_pages(&seat, 61);
    let (draw, run) = forms(&engine, 1).pop().unwrap();
    let reply = Json(
        json!({"claims":[{"line":1,"text":"Orchard parcel060.",
        "quote":"Orchard parcel060.","holder":"Nia","kind":"event","about":["Orchard"]}]})
        .to_string(),
    );
    let rows = engine
        .read(
            &draw,
            &[Asked {
                run: &run,
                answer: &reply,
            }],
        )
        .unwrap();
    write(&seat, lease(&seat, draw, NOW), rows);
    let ready = |worker: &Engine| {
        let Some(Todo::Ready(step, rows)) = block(worker.next(&owner(), NOW)).unwrap() else {
            panic!("expected a page or its turn")
        };
        (step, rows)
    };
    let (step, rows) = ready(&engine);
    let basis = step.basis.clone();
    write(&seat, lease(&seat, step, NOW), rows);
    let (turn, rows) = ready(&engine);
    assert_eq!(turn.basis, basis);
    assert_eq!(ready(&open_pages(&seat, 61)), (turn.clone(), rows.clone()));
    let held = lease(&seat, turn, NOW);
    let check = |missing| {
        let page = latest(&seat);
        let steps: Vec<_> = page
            .text
            .lines()
            .map(|line| {
                assert!(line.starts_with("Earlier — ") || line.starts_with("Latest — "));
                line.split_once("parcel").unwrap().1[..3]
                    .parse::<u64>()
                    .unwrap()
            })
            .collect();
        assert_eq!(
            steps,
            (0..61).filter(|n| Some(*n) != missing).collect::<Vec<_>>()
        );
        assert_eq!(page.derived_from.len(), steps.len());
        assert!(page.replaces.is_some());
    };
    check(None);
    seat.withdraw("line30");
    assert_eq!(
        block(seat.commit(held, rows)).unwrap(),
        Committed::Refused(Refusal::Withdrawn)
    );
    drain(&seat, &engine);
    check(Some(30));
    assert!(
        snapshot(&seat)
            .rows
            .iter()
            .all(|r| !r.proposal.body.0.contains("parcel030"))
    );
}
