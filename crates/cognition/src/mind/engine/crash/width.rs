// SPDX-License-Identifier: MIT
mod pages;
use super::*;
use crate::mind::{claim::Claim, recall::MemoryView};
use psyche_outlets::{
    BoxFuture, Json,
    commit::{Claim as Lease, Proposal, Refusal, Step},
    outlets::SourceRef,
    past::{By, Line, Past, Stretch, What},
    run::Private,
};
use serde_json::{Value, json};

struct Talks(Vec<Stretch>);

impl Past for Talks {
    fn ended<'a>(&'a self, _: &'a Owner) -> BoxFuture<'a, Result<Vec<(SourceRef, At)>, Unsure>> {
        Box::pin(async {
            Ok(self
                .0
                .iter()
                .map(|s| (s.source.clone(), s.lines[0].at))
                .collect())
        })
    }

    fn stretch<'a>(
        &'a self,
        _: &'a Owner,
        source: &'a SourceRef,
    ) -> BoxFuture<'a, Result<Option<Stretch>, Unsure>> {
        Box::pin(async move { Ok(self.0.iter().find(|s| s.source == *source).cloned()) })
    }
}

fn open(dir: &Path) -> (Arc<Seat>, Engine) {
    let seat = Arc::new(Seat::open(dir));
    block(seat.start(NAME)).unwrap();
    let talks = (1..=8)
        .map(|n| {
            let source = |prefix: &str| SourceRef {
                id: format!("{prefix}{n}"),
                revision: 1,
            };
            Stretch {
                source: source("talk"),
                session: format!("session{n}"),
                lines: vec![Line {
                    of: None,
                    utc_offset_min: None,
                    source: source("line"),
                    at: At(n),
                    what: What::Said {
                        by: By::Person,
                        text: format!("Nia collected {n} kg"),
                    },
                }],
            }
        })
        .collect();
    let engine = Engine::new(
        seat.clone(),
        Arc::new(Talks(talks)),
        Arc::new(MemoryView::default()),
        "fixture".into(),
    );
    (seat, engine)
}

fn forms(engine: &Engine, width: usize) -> Vec<(Step, Private)> {
    block(engine.ready(&owner(), width))
        .unwrap()
        .into_iter()
        .map(|todo| {
            let Todo::Ask(step, runs) = todo else {
                panic!("expected form request")
            };
            assert_eq!(runs.first.label, "form_draw");
            (step, *runs.first)
        })
        .collect()
}

fn answer(run: &Private) -> Json {
    let input: Value = serde_json::from_str(&run.input).unwrap();
    let row = &input["new"][0];
    Json(
        json!({"claims":[{"line":row["line"],"text":row["text"],"quote":row["text"],
        "holder":row["speaker"],"kind":"event","about":["kg"]}]})
        .to_string(),
    )
}

fn lease(seat: &Seat, step: Step, now: At) -> Lease {
    let Claimed::Yours(lease) = block(seat.claim(step, now, HOLD, 3)).unwrap() else {
        panic!("expected an unsettled form")
    };
    lease
}

fn read(engine: &Engine, lease: &Lease, run: &Private) -> Vec<Proposal> {
    engine
        .read(
            lease.step(),
            &[Asked {
                run,
                answer: &answer(run),
            }],
        )
        .unwrap()
}

fn write(seat: &Seat, lease: Lease, rows: Vec<Proposal>) {
    assert!(matches!(
        block(crate::mind::authority::publish_past(
            seat, lease, rows, NOW, HOLD, 3
        ))
        .unwrap(),
        Committed::Written(_)
    ));
}

// Keep the entire claim (including quote offsets and revisions) and its durable
// dependencies. Record numbers and receipt order belong to the seat.
fn claims(seat: &Seat) -> Vec<(Claim, Vec<SourceRef>)> {
    let mut claims: Vec<_> = snapshot(seat)
        .rows
        .into_iter()
        .filter(|r| r.proposal.kind == kind::CLAIM)
        .map(|r| {
            (
                serde_json::from_str::<Claim>(&r.proposal.body.0).unwrap(),
                r.proposal.made_from,
            )
        })
        .collect();
    claims.sort_by(|a, b| a.0.text.cmp(&b.0.text));
    claims
}

fn shuffled(seat: &Seat, batch: Vec<(Step, Private)>, now: At) -> Vec<(Lease, Private)> {
    let mut pending: Vec<_> = batch
        .into_iter()
        .map(|(step, run)| (lease(seat, step, now), run))
        .collect();
    if pending.len() > 1 {
        pending.rotate_left(2);
        pending.swap(0, 1);
    }
    pending
}

fn run_forms(dir: &Path, width: usize, now: At) -> Vec<(Claim, Vec<SourceRef>)> {
    let (seat, engine) = open(dir);
    let mut remaining = 8 - snapshot(&seat).done.len();
    while remaining > 0 {
        let batch = forms(&engine, width);
        assert_eq!(batch.len(), width.min(remaining));
        remaining -= batch.len();
        for (lease, run) in shuffled(&seat, batch, now) {
            let rows = read(&engine, &lease, &run);
            write(&seat, lease, rows);
        }
    }
    assert!(forms(&engine, width).is_empty());
    assert_eq!(snapshot(&seat).done.len(), 8);
    claims(&seat)
}

#[test]
fn shuffled_eight_wide_forms_preserve_serial_claims_and_evidence() {
    let serial = run_forms(&Scratch::new().0, 1, NOW);
    assert_eq!(serial.len(), 8);
    for (n, (claim, sources)) in (1..=8).zip(&serial) {
        assert_eq!(claim.text, format!("Nia collected {n} kg"));
        assert_eq!(claim.evidence.len(), 1);
        assert_eq!(claim.evidence[0].line.id, format!("line{n}"));
        assert_eq!(*sources, claim.rests_on());
    }
    assert_eq!(run_forms(&Scratch::new().0, 8, NOW), serial);
}

pub(super) fn selected(n: usize) -> std::collections::HashSet<(Value, Value)> {
    let text = |i| json!(format!("Nia collected {i} kg"));
    (2..=n)
        .flat_map(|later| {
            (later.saturating_sub(4).max(1)..later).map(move |older| (text(older), text(later)))
        })
        .collect()
}

fn judged(width: usize) -> Vec<(String, String)> {
    use crate::mind::{claim::Verdict, period::Period};
    let dir = Scratch::new();
    run_forms(&dir.0, width, NOW);
    let (seat, engine) = open(&dir.0);
    let engine = engine.with_thought(Arc::new(Period));
    let mut requests = 0;
    loop {
        let wave = block(engine.ready(&owner(), width)).unwrap();
        if wave.is_empty() {
            break;
        }
        for todo in wave.into_iter().rev() {
            match todo {
                Todo::Ready(step, rows) => write(&seat, lease(&seat, step, NOW), rows),
                Todo::Ask(step, runs) => {
                    requests += 1;
                    let pairs: Vec<Value> = serde_json::from_str(&runs.first.input).unwrap();
                    let answers: Vec<_> = pairs
                        .iter()
                        .map(|p| json!({"id":p["id"],"decision":"undecided","correction":""}))
                        .collect();
                    let answer = Json(json!({"answers":answers,"through":pairs.last().unwrap()["id"],"others":"compatible"}).to_string());
                    let held = lease(&seat, step, NOW);
                    let rows = engine
                        .read(
                            held.step(),
                            &[Asked {
                                run: &runs.first,
                                answer: &answer,
                            }],
                        )
                        .unwrap();
                    write(&seat, held, rows);
                }
            }
        }
    }
    assert_eq!(requests, 1);
    let rows = snapshot(&seat).rows;
    let text = |id: &str| {
        let row = rows
            .iter()
            .find(|r| format!("record:{}", r.seq) == id)
            .unwrap();
        serde_json::from_str::<Claim>(&row.proposal.body.0)
            .unwrap()
            .text
    };
    let mut pairs: Vec<_> = rows
        .iter()
        .filter(|r| r.proposal.kind == kind::VERDICT)
        .map(|r| {
            let v: Verdict = serde_json::from_str(&r.proposal.body.0).unwrap();
            (text(&v.earlier.id), text(&v.later.id))
        })
        .collect();
    pairs.sort();
    pairs
}

#[test]
fn equal_scores_choose_the_same_near_claims_and_seed_order() {
    use super::super::{ledger::Ledger, order::Numbers};
    let compare = |width| {
        let dir = Scratch::new();
        run_forms(&dir.0, width, NOW);
        let (seat, engine) = open(&dir.0);
        block(engine.follow(&owner(), &psyche_outlets::Cancel::default())).unwrap();
        let ledger = block(Ledger::load(seat.as_ref(), &owner())).unwrap();
        let numbers = Numbers::from_ledger(&ledger, u64::MAX).unwrap();
        let mut ids: Vec<_> = ledger
            .rows
            .iter()
            .filter(|r| r.proposal.kind == kind::CLAIM)
            .map(|r| r.seq)
            .collect();
        ids.sort_by_key(|&n| numbers.id(n));
        let m = block(engine.material(&owner(), &ids[..2], &numbers)).unwrap();
        assert_eq!(m.fresh.len(), 2);
        assert!(!m.near.is_empty());
        m.fresh
            .into_iter()
            .chain(m.near)
            .map(|k| k.claim.text)
            .collect::<Vec<_>>()
    };
    assert_eq!(compare(1), compare(8));
}

#[test]
fn check_restores_draw_context_and_fences_withdrawal() {
    let dir = Scratch::new();
    let seat = Arc::new(Seat::open(&dir.0));
    block(seat.start(NAME)).unwrap();
    let source = |id: String| SourceRef { id, revision: 1 };
    let past = Arc::new(Talks(vec![Stretch {
        source: source("meeting".into()),
        session: "one".into(),
        lines: (0..25)
            .map(|n| Line {
                of: None,
                utc_offset_min: None,
                source: source(format!("l{n}")),
                at: At(n),
                what: What::Said {
                    by: if n == 0 {
                        By::Other(String::new())
                    } else {
                        By::Person
                    },
                    text: match n {
                        0 => "Workshop minutes",
                        21 => "Off topic",
                        22 => "How many ceramic kilns are operating?",
                        23 => "Let me count.",
                        24 => "We are at five now.",
                        _ => "Hello",
                    }
                    .into(),
                },
            })
            .collect(),
    }]));
    let open = || {
        Engine::new(
            seat.clone(),
            past.clone(),
            Arc::new(MemoryView::default()),
            "fixture".into(),
        )
    };
    let engine = open();
    for (step, run) in forms(&engine, 2) {
        let reply = if run.input.contains("We are at five") {
            assert!(run.input.contains("ceramic kilns"));
            let skipped = engine.give_up(&step);
            let report: Value = serde_json::from_str(&skipped[0].body.0).unwrap();
            assert_eq!(report["undrawn"], json!([{"id":"l24","revision":1}]));
            assert_eq!(report["ids"], report["undrawn"]);
            assert_eq!(report["dropped"], json!([]));
            json!({"claims":[{"line":25,"quote":"We are at five now.","text":"5 ceramic kilns are operating.","holder":"Nia","kind":"fact"}]})
        } else {
            json!({"claims":[]})
        };
        let rows = engine
            .read(
                &step,
                &[Asked {
                    run: &run,
                    answer: &Json(reply.to_string()),
                }],
            )
            .unwrap();
        write(&seat, lease(&seat, step, NOW), rows);
    }
    let worker = open();
    let check = |engine: &Engine| {
        let Some(Todo::Ask(step, runs)) = block(engine.next(&owner(), NOW)).unwrap() else {
            panic!()
        };
        assert_eq!(runs.first.label, "form_check");
        let data: Value = serde_json::from_str(&runs.first.input).unwrap();
        let words: Vec<_> = data["lines"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| l[2].as_str().unwrap().to_owned())
            .collect();
        (step, *runs.first, words)
    };
    let (step, run, words) = check(&worker);
    assert_eq!(
        words,
        [
            "Workshop minutes",
            "How many ceramic kilns are operating?",
            "Let me count.",
            "We are at five now."
        ]
    );
    for n in [0, 22, 23, 24] {
        assert!(step.basis.contains(&source(format!("l{n}"))));
    }
    let held = lease(&seat, step, NOW);
    seat.withdraw("l23");
    let verdict = Json(json!({"verdicts":[{"number":1,"verdict":"supported"}]}).to_string());
    let rows = worker
        .read(
            held.step(),
            &[Asked {
                run: &run,
                answer: &verdict,
            }],
        )
        .unwrap();
    assert_eq!(
        block(seat.commit(held, rows)).unwrap(),
        Committed::Refused(Refusal::Withdrawn)
    );
    let (step, run, words) = check(&worker);
    assert_eq!(
        words,
        [
            "Workshop minutes",
            "How many ceramic kilns are operating?",
            "We are at five now."
        ]
    );
    assert!(!step.basis.contains(&source("l23".into())));
    let (cold, replay, _) = check(&open());
    assert_eq!(cold, step);
    assert_eq!(replay, run);
}

#[test]
fn eight_chunks_of_one_talk_have_independent_draws_and_checks() {
    let dir = Scratch::new();
    let seat = Arc::new(Seat::open(&dir.0));
    block(seat.start(NAME)).unwrap();
    let past = Talks(vec![Stretch {
        source: SourceRef {
            id: "talk".into(),
            revision: 1,
        },
        session: "same".into(),
        lines: (0..192)
            .map(|n| Line {
                of: None,
                utc_offset_min: None,
                at: At(n),
                source: SourceRef {
                    id: format!("source{n}"),
                    revision: 1,
                },
                what: What::Said {
                    by: By::Person,
                    text: format!("Parcel {n} contains two lamps."),
                },
            })
            .collect(),
    }]);
    let engine = Engine::new(
        seat.clone(),
        Arc::new(past),
        Arc::new(MemoryView::default()),
        "fixture".into(),
    );
    for label in ["form_draw", "form_check"] {
        let wave = block(engine.ready(&owner(), 8)).unwrap();
        assert_eq!(wave.len(), 8);
        for todo in wave.into_iter().rev() {
            let Todo::Ask(step, runs) = todo else {
                panic!()
            };
            assert_eq!(runs.first.label, label);
            let held = lease(&seat, step, NOW);
            let reply = if label == "form_draw" {
                let input: Value = serde_json::from_str(&runs.first.input).unwrap();
                let row = &input["new"][0];
                let text = row["text"].as_str().unwrap().replace("two", "2");
                json!({"claims":[{"line":row["line"],"quote":row["text"],"text":text,
                    "holder":row["speaker"],"kind":"fact"}]})
            } else {
                json!({"verdicts":[{"number":1,"verdict":"supported"}]})
            };
            let rows = engine
                .read(
                    held.step(),
                    &[Asked {
                        run: &runs.first,
                        answer: &Json(reply.to_string()),
                    }],
                )
                .unwrap();
            write(&seat, held, rows);
        }
    }
    assert!(block(engine.ready(&owner(), 8)).unwrap().is_empty());
    let saved = claims(&seat);
    assert_eq!(saved.len(), 8);
    for n in (0..192).step_by(24) {
        let (c, sources) = saved
            .iter()
            .find(|(c, _)| c.text == format!("Parcel {n} contains 2 lamps."))
            .unwrap();
        assert_eq!(*sources, c.rests_on());
        assert_eq!(sources[0].id, format!("source{n}"));
    }
}

#[test]
fn frozen_questions_commit_in_reverse_without_repeating_or_skipping_a_pair() {
    use crate::mind::period::Period;
    let dir = Scratch::new();
    let seat = Arc::new(Seat::open(&dir.0));
    block(seat.start(NAME)).unwrap();
    let source = |id: String| SourceRef { id, revision: 1 };
    let past = Arc::new(Talks(vec![Stretch {
        source: source("talk".into()),
        session: "one".into(),
        lines: (1..=16)
            .map(|n| Line {
                of: None,
                utc_offset_min: None,
                source: source(format!("l{n}")),
                at: At(n),
                what: What::Said {
                    by: By::Person,
                    text: format!("Nia collected {n} kg"),
                },
            })
            .collect(),
    }]));
    let open = || {
        Engine::new(
            seat.clone(),
            past.clone(),
            Arc::new(MemoryView::default()),
            "fixture".into(),
        )
        .with_thought(Arc::new(Period))
    };
    let engine = open();
    assert!(block(engine.ready(&owner(), 0)).unwrap().is_empty());
    let (step, run) = forms(&engine, 8).pop().unwrap();
    let input: Value = serde_json::from_str(&run.input).unwrap();
    let claims:Vec<_>=input["new"].as_array().unwrap().iter().map(|row|{
        json!({"line":row["line"],"text":row["text"],"quote":row["text"],"holder":row["speaker"],"kind":"event","about":["kg"]})
    }).collect();
    let answer = Json(json!({"claims":claims}).to_string());
    let held = lease(&seat, step, NOW);
    let rows = engine
        .read(
            held.step(),
            &[Asked {
                run: &run,
                answer: &answer,
            }],
        )
        .unwrap();
    write(&seat, held, rows);
    let mut seen = std::collections::HashSet::new();
    let Some(Todo::Ready(step, rows)) = block(open().next(&owner(), NOW)).unwrap() else {
        panic!("missing settled decisions");
    };
    write(&seat, lease(&seat, step, NOW), rows);
    {
        let worker = open();
        let wave = block(worker.ready(&owner(), 8)).unwrap();
        assert_eq!(wave.len(), 3);
        let first = block(worker.next(&owner(), NOW)).unwrap().unwrap();
        let (Todo::Ask(a, _), Todo::Ask(b, _)) = (&first, &wave[0]) else {
            panic!()
        };
        assert_eq!(a, b);
        for todo in wave.into_iter().rev() {
            let Todo::Ask(step, runs) = todo else {
                panic!()
            };
            let held = lease(&seat, step, NOW);
            let pairs: Vec<Value> = serde_json::from_str(&runs.first.input).unwrap();
            for p in &pairs {
                assert!(seen.insert((p["old"]["text"].clone(), p["fresh"]["text"].clone())));
            }
            let answer = Json(
                json!({"answers":[],"through":pairs.last().unwrap()["id"],"others":"compatible"})
                    .to_string(),
            );
            let rows = worker
                .read(
                    held.step(),
                    &[Asked {
                        run: &runs.first,
                        answer: &answer,
                    }],
                )
                .unwrap();
            write(&seat, held, rows);
        }
    }
    assert_eq!(seen, selected(16));
    assert!(
        !snapshot(&seat)
            .rows
            .iter()
            .any(|r| r.proposal.kind == kind::VERDICT)
    );
    let mut wave = block(open().ready(&owner(), 8)).unwrap();
    assert_eq!(wave.len(), 1);
    let Todo::Ready(step, rows) = wave.pop().unwrap() else {
        panic!()
    };
    assert!(step.key.0.starts_with("turn/"));
    write(&seat, lease(&seat, step, NOW), rows);
    assert!(block(open().ready(&owner(), 8)).unwrap().is_empty());
}

#[test]
fn shuffled_claim_commits_preserve_the_direction_of_every_verdict() {
    let serial = judged(1);
    assert_eq!(serial.len(), 22);
    assert_eq!(
        serial
            .iter()
            .map(|(a, b)| (json!(a), json!(b)))
            .collect::<std::collections::HashSet<_>>(),
        selected(8)
    );
    assert_eq!(judged(8), serial);
}

#[cfg(unix)]
#[test]
fn sigkill_between_shuffled_commits_resumes_only_unsettled_forms() {
    use std::{
        env,
        os::unix::process::ExitStatusExt,
        process::{Command, Stdio},
        time::{Duration, Instant},
    };

    const DIR: &str = "PSYCHE_ENGINE_CRASH_DIR";
    if let Some(dir) = env::var_os(DIR) {
        let (seat, engine) = open(Path::new(&dir));
        let batch = forms(&engine, 8);
        assert_eq!(batch.len(), 8);
        for (i, (lease, run)) in shuffled(&seat, batch, NOW).into_iter().enumerate() {
            if i == 3 {
                process::pause_step(i);
                panic!("child resumed after third commit");
            }
            let rows = read(&engine, &lease, &run);
            write(&seat, lease, rows);
        }
        return;
    }

    let dir = Scratch::new();
    let marker = dir.0.join("3");
    let (_, module) = module_path!().split_once("::").unwrap();
    let mut child = Command::new(env::current_exe().unwrap())
        .arg("--exact")
        .arg(format!(
            "{module}::sigkill_between_shuffled_commits_resumes_only_unsettled_forms"
        ))
        .env(DIR, &dir.0)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let start = Instant::now();
    while !marker.exists() {
        if let Some(status) = child.try_wait().unwrap() {
            panic!("child exited before third commit: {status}");
        }
        if start.elapsed() > Duration::from_secs(20) {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("child stalled before third commit");
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    child.kill().unwrap();
    assert_eq!(child.wait().unwrap().signal(), Some(9));
    let seat = Seat::open(&dir.0);
    assert_eq!(snapshot(&seat).done.len(), 3);
    assert_eq!(claims(&seat).len(), 3);
    let resumed = run_forms(&dir.0, 8, At(NOW.0 + HOLD + 1));
    assert_eq!(resumed, run_forms(&Scratch::new().0, 1, NOW));
}

#[test]
fn withdrawal_fences_only_the_affected_form_in_flight() {
    let dir = Scratch::new();
    let (seat, engine) = open(&dir.0);
    let mut batch = forms(&engine, 8).into_iter();
    let (first, a) = batch.next().unwrap();
    let (second, b) = batch.next().unwrap();
    let withdrawn = lease(&seat, first, NOW);
    let surviving = lease(&seat, second, NOW);
    seat.withdraw("line1");
    let rows = read(&engine, &withdrawn, &a);
    assert_eq!(
        block(seat.commit(withdrawn, rows)).unwrap(),
        Committed::Refused(Refusal::Withdrawn)
    );
    let rows = read(&engine, &surviving, &b);
    write(&seat, surviving, rows);
    let kept = claims(&seat);
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].0.text, "Nia collected 2 kg");
    assert_eq!(kept[0].0.evidence[0].line.id, "line2");
}

#[test]
fn expired_attempts_leave_each_new_line_undrawn_after_restart() {
    let dir = Scratch::new();
    let seat = Arc::new(Seat::open(&dir.0));
    block(seat.start(NAME)).unwrap();
    for i in 0..=2 {
        let worker = fixture::engine(seat.clone());
        let (step, _) = forms(&worker, 1).pop().unwrap();
        let attempt = block(seat.claim(step.clone(), At(NOW.0 + HOLD * i), HOLD, 2)).unwrap();
        if i < 2 {
            assert!(matches!(attempt, Claimed::Yours(_)));
            assert!(snapshot(&seat).rows.is_empty());
            continue;
        }
        let Claimed::GiveUp(last) = attempt else {
            panic!()
        };
        write(&seat, last, worker.give_up(&step));
    }
    assert!(forms(&fixture::engine(seat.clone()), 1).is_empty());
    let saved = snapshot(&seat);
    assert_eq!(saved.rows.len(), 1);
    assert_eq!(saved.rows[0].proposal.kind, kind::LEFT_OUT);
    let report: Value = serde_json::from_str(&saved.rows[0].proposal.body.0).unwrap();
    let expected = ["home", "pets", "bye"].map(|id| json!({"id":id, "revision":1}));
    assert_eq!(report["undrawn"], json!(expected));
    assert_eq!(report["ids"], report["undrawn"]);
    assert_eq!(report["reason"], "gave_up");
    assert_eq!(report["dropped"], json!([]));
}

#[test]
fn giving_up_one_form_preserves_its_neighbors_pending_read() {
    let dir = Scratch::new();
    let (seat, engine) = open(&dir.0);
    let mut batch = forms(&engine, 8).into_iter();
    let (first, a) = batch.next().unwrap();
    let (second, b) = batch.next().unwrap();
    let Claimed::GiveUp(skipped) = block(seat.claim(first.clone(), NOW, HOLD, 0)).unwrap() else {
        panic!("expected exhausted lease")
    };
    let other = lease(&seat, second, NOW);
    write(&seat, skipped, engine.give_up(&first));
    assert!(
        engine
            .read(
                other.step(),
                &[Asked {
                    run: &a,
                    answer: &answer(&a)
                }]
            )
            .is_err()
    );
    let rows = read(&engine, &other, &b);
    write(&seat, other, rows);

    let saved = snapshot(&seat);
    let omission = &saved.rows[0];
    assert_eq!(omission.key, first.key);
    assert_eq!(omission.proposal.kind, kind::LEFT_OUT);
    let body: Value = serde_json::from_str(&omission.proposal.body.0).unwrap();
    assert_eq!(body["reason"], "gave_up");
    assert_eq!(
        serde_json::from_value::<Vec<crate::mind::claim::Ref>>(body["basis"].clone()).unwrap(),
        first
            .basis
            .iter()
            .map(crate::mind::claim::Ref::from)
            .collect::<Vec<_>>()
    );
    let kept = claims(&seat);
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].0.text, "Nia collected 2 kg");
}
