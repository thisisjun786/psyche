// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::mind::{
    claim::{Claim, Kind},
    page::Page,
    ports::Scope,
    recall::MemoryView,
};
use psys_outlets::{
    BoxFuture, Cancel, Embed, Json, PortError, Use,
    outlets::{Cx, Heard, HeardIn, Outlet, Plug, SourceRef},
    past::{By, Line, Past, Stretch, What},
};
use serde_json::{Value, json};
use std::{
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    time::Duration,
};

struct Talks(Vec<Stretch>);

#[test]
fn a_note_stops_retrying_a_racing_mark_at_its_deadline() {
    use crate::mind::ports::{Batch, Mark, View};
    struct Racing {
        view: Arc<MemoryView>,
        reads: AtomicUsize,
    }
    impl Past for Racing {
        fn ended<'a>(
            &'a self,
            _: &'a Owner,
        ) -> BoxFuture<'a, Result<Vec<(SourceRef, At)>, Unsure>> {
            Box::pin(async { Ok(vec![(source("talk"), At(1))]) })
        }
        fn stretch<'a>(
            &'a self,
            owner: &'a Owner,
            _: &'a SourceRef,
        ) -> BoxFuture<'a, Result<Option<Stretch>, Unsure>> {
            Box::pin(async move {
                let n = self.reads.fetch_add(1, Ordering::SeqCst) + 1;
                if n <= 3 {
                    self.view
                        .apply(
                            owner,
                            &Batch {
                                upto: Mark {
                                    record: n as u64,
                                    withdrawal: 0,
                                },
                                ..Batch::default()
                            },
                        )
                        .await?;
                }
                crate::mind::clock::advance(Duration::from_millis(800));
                let mut talk = talks(1).0[0].clone();
                talk.source = source("talk");
                Ok(Some(talk))
            })
        }
    }
    let _clock = crate::mind::clock::freeze();
    let (_dir, seat) = setup();
    let racing = Arc::new(Racing {
        view: Arc::default(),
        reads: AtomicUsize::new(0),
    });
    let engine = Engine::new(seat, racing.clone(), racing.view.clone(), "test".into());
    let input = HeardIn {
        owner: owner(),
        session: "now".into(),
        words: "collected".into(),
    };
    let cx = Cx {
        now: At(1),
        deadline: At(5000),
        utc_offset_min: None,
        cancel: Cancel::default(),
    };
    assert!(
        block(Plug::<Heard>::at(&engine, &input, &cx))
            .unwrap()
            .is_empty()
    );
    assert_eq!(racing.reads.load(Ordering::SeqCst), 2);
}

/// A finished turn gets a new revision when the host adds a note after it,
/// such as a switch to plan mode.
struct Noted {
    talk: Stretch,
    /// Listings that name a turn whose revision is gone by the time it is read.
    stale: usize,
    listed: AtomicUsize,
}

impl Past for Noted {
    fn ended<'a>(&'a self, _: &'a Owner) -> BoxFuture<'a, Result<Vec<(SourceRef, At)>, Unsure>> {
        Box::pin(async {
            let n = self.listed.fetch_add(1, Ordering::SeqCst);
            let mut source = self.talk.source.clone();
            source.revision += u64::from(n >= self.stale);
            Ok(vec![(source, At(1))])
        })
    }
    fn stretch<'a>(
        &'a self,
        _: &'a Owner,
        source: &'a SourceRef,
    ) -> BoxFuture<'a, Result<Option<Stretch>, Unsure>> {
        Box::pin(async move {
            let mut talk = self.talk.clone();
            talk.source.revision += 1;
            Ok((talk.source == *source).then_some(talk))
        })
    }
}

#[test]
fn a_note_after_a_turn_only_makes_the_reader_look_again() {
    for (stale, found) in [(1, true), (usize::MAX, false)] {
        let (_dir, seat) = setup();
        let past = Arc::new(Noted {
            talk: talks(1).0[0].clone(),
            stale,
            listed: AtomicUsize::new(0),
        });
        let view = Arc::new(MemoryView::default());
        let engine = Engine::new(seat, past.clone(), view, "test".into());
        let ready = block(engine.ready(&owner(), 1));
        // A list that never matches is an error, not an endless search.
        assert_eq!(ready.is_ok(), found, "{stale}");
        assert_eq!(ready.is_ok_and(|work| work.len() == 1), found);
        assert!(past.listed.load(Ordering::SeqCst) <= 5);
    }
}

fn source(id: &str) -> SourceRef {
    SourceRef {
        id: id.into(),
        revision: 1,
    }
}

impl Past for Talks {
    fn ended<'a>(&'a self, _: &'a Owner) -> BoxFuture<'a, Result<Vec<(SourceRef, At)>, Unsure>> {
        Box::pin(async {
            Ok(self
                .0
                .iter()
                .enumerate()
                .map(|(i, s)| {
                    (
                        s.source.clone(),
                        s.lines.first().map_or(At(i as u64 + 1), |l| l.at),
                    )
                })
                .collect())
        })
    }
    fn stretch<'a>(
        &'a self,
        _: &'a Owner,
        s: &'a SourceRef,
    ) -> BoxFuture<'a, Result<Option<Stretch>, Unsure>> {
        Box::pin(async move { Ok(self.0.iter().find(|r| r.source == *s).cloned()) })
    }
}

fn talks(count: usize) -> Arc<Talks> {
    Arc::new(Talks(
        (1..=count)
            .map(|n| Stretch {
                source: source(&format!("talk/{n}")),
                session: "s".into(),
                lines: vec![Line {
                    of: None,
                    utc_offset_min: None,
                    source: source(&format!("line{n}")),
                    at: At(n.try_into().unwrap()),
                    what: What::Said {
                        by: By::Person,
                        text: format!("Nia collected {n} kg"),
                    },
                }],
            })
            .collect(),
    ))
}

fn setup() -> (Scratch, Arc<Seat>) {
    let dir = Scratch::new();
    let seat = Arc::new(Seat::open(&dir.0));
    block(seat.start(NAME)).unwrap();
    (dir, seat)
}

fn commit(
    seat: &Seat,
    step: psys_outlets::commit::Step,
    proposals: Vec<psys_outlets::commit::Proposal>,
) {
    let Claimed::Yours(c) = block(seat.claim(step, NOW, HOLD, 3)).unwrap() else {
        panic!()
    };
    assert!(matches!(
        block(seat.commit(c, proposals)).unwrap(),
        Committed::Written(_)
    ));
}

fn draw(engine: &Engine, seat: &Seat, n: usize) {
    let Some(Todo::Ask(step, runs)) = block(engine.next(&owner(), NOW)).unwrap() else {
        panic!()
    };
    let text = format!("Nia collected {n} kg");
    assert!(runs.first.input.contains(&text));
    let input: Value = serde_json::from_str(&runs.first.input).unwrap();
    let answer = Json(
        json!({"claims":[{"line":input["new"][0]["line"],"text":text,"kind":"event","holder":"Nia",
        "about":["Nia"],"relation":["Nia","collected",format!("{n} kg")]}]})
        .to_string(),
    );
    let rows = engine
        .read(
            &step,
            &[Asked {
                run: &runs.first,
                answer: &answer,
            }],
        )
        .unwrap();
    commit(seat, step, rows);
}

#[test]
fn legacy_rows_between_new_claims_only_advance_the_cursor() {
    use crate::mind::ports::View;
    let (_dir, seat) = setup();
    let view = Arc::new(MemoryView::default());
    let worker = Engine::new(seat.clone(), talks(2), view.clone(), "fixture".into());
    draw(&worker, &seat, 1);
    let legacy = ["memory", "draft", "give_up", "selection", "replace"].map(|name| {
        psys_outlets::commit::Proposal {
            kind: name.into(),
            made_from: vec![],
            at: NOW,
            body: Json(json!({"text":"quartz"}).to_string()),
        }
    });
    commit(
        &seat,
        block(worker.ledger(&owner()))
            .unwrap()
            .step(&owner(), "told/legacy/0-6".into(), vec![]),
        legacy.into(),
    );
    draw(&worker, &seat, 2);
    assert!(block(worker.next(&owner(), NOW)).unwrap().is_none());
    let rows = snapshot(&seat).rows;
    assert_eq!(
        block(view.mark(&owner())).unwrap().record,
        rows.last().unwrap().seq
    );
    let ids: Vec<_> = rows.iter().map(|r| r.seq).collect();
    let claims = block(view.claims(&owner(), &ids)).unwrap();
    assert_eq!(claims.len(), 2);
    assert!(
        claims
            .iter()
            .all(|r| r.claim.text.starts_with("Nia collected"))
    );
    assert!(
        block(view.by_words(&owner(), "quartz", Scope::default(), 10))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn period_asks_selected_pairs_once_even_when_reopened_between_batches() {
    let (_dir, seat) = setup();
    let embed = Arc::new(Flaky::default());
    let open = || {
        Engine::new(
            seat.clone(),
            talks(16),
            Arc::new(MemoryView::default()),
            "test".into(),
        )
        .with_thought(Arc::new(crate::mind::period::Period))
        .with_embed(embed.clone())
    };
    let worker = open();
    for n in 1..=16 {
        draw(&worker, &seat, n);
    }
    let mut pairs = std::collections::HashSet::new();
    let mut calls = 0;
    loop {
        let worker = open();
        match block(worker.next(&owner(), At(1000 + calls))).unwrap() {
            Some(Todo::Ask(step, runs)) => {
                calls += 1;
                let batch: Vec<Value> = serde_json::from_str(&runs.first.input).unwrap();
                for p in &batch {
                    let pair = (p["old"]["text"].clone(), p["fresh"]["text"].clone());
                    assert!(pairs.insert(pair.clone()), "asked twice: {pair:?}");
                }
                let answer = Json(json!({"answers":[],"through":batch.last().unwrap()["id"],"others":"compatible"}).to_string());
                let rows = worker
                    .read(
                        &step,
                        &[Asked {
                            run: &runs.first,
                            answer: &answer,
                        }],
                    )
                    .unwrap();
                commit(&seat, step, rows);
            }
            Some(Todo::Ready(step, rows)) => commit(&seat, step, rows),
            None => break,
        }
    }
    assert_eq!(calls, 3);
    assert_eq!(pairs, super::width::selected(16));
    assert!(
        !snapshot(&seat)
            .rows
            .iter()
            .any(|r| r.proposal.kind == kind::VERDICT)
    );
    assert_eq!(embed.asked.load(Ordering::SeqCst), 16);
}

#[test]
fn an_empty_revision_reopens_a_completed_page_once_without_new_claims() {
    let (_dir, seat) = setup();
    let open = |past: Arc<Talks>| {
        Engine::new(
            seat.clone(),
            past,
            Arc::new(MemoryView::default()),
            "test".into(),
        )
        .with_thought(Arc::new(Page))
    };
    let finish = |worker: &Engine| {
        let mut page = None;
        for _ in 0..2 {
            let Some(Todo::Ready(step, rows)) = block(worker.next(&owner(), NOW)).unwrap() else {
                panic!("missing page or completion")
            };
            if let Some(row) = rows.iter().find(|r| r.kind == kind::CLAIM) {
                page = Some(serde_json::from_str::<Claim>(&row.body.0).unwrap());
            }
            commit(&seat, step, rows);
        }
        assert!(block(worker.next(&owner(), NOW)).unwrap().is_none());
        page.unwrap()
    };
    let mut worker = open(talks(3));
    for n in 1..=3 {
        draw(&worker, &seat, n);
    }
    assert!(finish(&worker).text.contains("total 6 kg"));
    let mut updated = Talks(talks(3).0.clone());
    updated.0[1].source.revision += 1;
    updated.0[1].lines.clear();
    let revised = Arc::new(updated);
    worker.past = revised.clone();
    let select = |worker: &Engine| {
        let Some(Todo::Ready(step, rows)) = block(worker.next(&owner(), NOW)).unwrap() else {
            panic!("no replacement after revision")
        };
        (step, rows)
    };
    assert_eq!(select(&worker), select(&open(revised.clone())));
    let repaired = finish(&open(revised.clone()));
    assert!(repaired.text.contains("total 4 kg"));
    assert!(!repaired.text.contains("2 kg"));
    assert_eq!(repaired.rests_on().len(), 2);
    assert!(block(open(revised).next(&owner(), NOW)).unwrap().is_none());
}

#[test]
fn a_lost_page_is_rebuilt_after_restart_using_surviving_claims() {
    let (_dir, seat) = setup();
    let open = || {
        Engine::new(
            seat.clone(),
            talks(3),
            Arc::new(MemoryView::default()),
            "test".into(),
        )
        .with_thought(Arc::new(Page))
    };
    let worker = open();
    for n in 1..=3 {
        draw(&worker, &seat, n);
    }
    let finish = |worker: &Engine| {
        for _ in 0..2 {
            let Some(Todo::Ready(step, proposals)) = block(worker.next(&owner(), NOW)).unwrap()
            else {
                panic!("missing page or turn")
            };
            commit(&seat, step, proposals);
        }
        assert!(block(worker.next(&owner(), NOW)).unwrap().is_none());
        let pages: Vec<_> = snapshot(&seat)
            .rows
            .into_iter()
            .filter(|r| r.proposal.kind == kind::CLAIM)
            .map(|r| serde_json::from_str::<Claim>(&r.proposal.body.0).unwrap())
            .filter(|c| c.kind == Kind::Page)
            .collect();
        assert_eq!(pages.len(), 1);
        pages.into_iter().next().unwrap()
    };
    let first = finish(&worker);
    assert!(first.text.contains("total 6 kg"));
    assert_eq!(first.rests_on().len(), 3);
    seat.withdraw("line2").unwrap();
    let selection = |engine: &Engine| {
        let Some(Todo::Ready(step, proposals)) = block(engine.next(&owner(), NOW)).unwrap() else {
            panic!("missing replacement page")
        };
        (step, proposals)
    };
    let live = selection(&worker);
    assert_eq!(live, selection(&open()));
    let full = block(super::super::ledger::Ledger::load(seat.as_ref(), &owner())).unwrap();
    {
        let cached = worker.ledgers.lock().unwrap();
        let updated = &cached[&owner()];
        assert_eq!(updated.done, full.done);
        assert_eq!(updated.rows, full.rows);
        assert_eq!(updated.lost, full.lost);
        assert!(!updated.lost.is_empty());
    }
    let rebuilt = finish(&open());
    assert!(rebuilt.text.contains("total 4 kg"));
    assert!(!rebuilt.text.contains("2 kg"));
    assert_eq!(rebuilt.rests_on().len(), 2);
}

#[test]
fn empty_broken_and_overlong_answers_leave_the_next_talk_runnable() {
    let (_dir, seat) = setup();
    let worker = Engine::new(
        seat.clone(),
        talks(4),
        Arc::new(MemoryView::default()),
        "test".into(),
    );
    let mut front = None;
    for (i, answer) in ["", "{", "endless"].into_iter().enumerate() {
        let Some(Todo::Ask(step, runs)) = block(worker.next(&owner(), NOW)).unwrap() else {
            panic!()
        };
        assert!(
            runs.first
                .input
                .contains(&format!("collected {} kg", i + 1))
        );
        assert_eq!(
            front.get_or_insert(runs.first.instructions.clone()),
            &runs.first.instructions
        );
        assert!(runs.first.limits.ms > 0 && runs.first.limits.ms <= 300_000);
        if answer == "endless" {
            assert!(worker.shorter(&step, &runs.first).is_none());
        } else {
            assert!(
                worker
                    .read(
                        &step,
                        &[Asked {
                            run: &runs.first,
                            answer: &Json(answer.into())
                        }]
                    )
                    .is_err()
            );
        }
        let Claimed::GiveUp(lease) = block(seat.claim(step.clone(), NOW, HOLD, 0)).unwrap() else {
            panic!()
        };
        let proposals = worker.give_up(&step);
        assert!(matches!(
            block(seat.commit(lease, proposals)).unwrap(),
            Committed::Written(_)
        ));
    }
    draw(&worker, &seat, 4);
    let rows = snapshot(&seat).rows;
    assert!(
        rows[..3]
            .iter()
            .all(|r| r.proposal.kind == kind::LEFT_OUT && !r.proposal.body.0.contains("collected"))
    );
    assert_eq!(
        serde_json::from_str::<Value>(&rows[3].proposal.body.0).unwrap()["text"],
        "Nia collected 4 kg"
    );
}

#[derive(Default)]
struct Flaky {
    offline: AtomicBool,
    stored: AtomicUsize,
    asked: AtomicUsize,
}
impl Embed for Flaky {
    fn name(&self) -> &str {
        "flaky"
    }
    fn dims(&self) -> usize {
        2
    }
    fn embed<'a>(
        &'a self,
        texts: &'a [String],
        purpose: Use,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, PortError>> {
        Box::pin(async move {
            let counter = match purpose {
                Use::Asked => &self.asked,
                Use::Stored => &self.stored,
            };
            counter.fetch_add(texts.len(), Ordering::SeqCst);
            if self.offline.swap(false, Ordering::SeqCst) {
                Err(PortError("offline".into()))
            } else {
                Ok(vec![vec![1., 0.]; texts.len()])
            }
        })
    }
}

#[test]
fn failed_vectors_are_found_by_words_then_by_meaning_without_a_seat_write() {
    let (_dir, seat) = setup();
    let embed = Arc::new(Flaky {
        offline: AtomicBool::new(true),
        ..Flaky::default()
    });
    let worker = Engine::new(
        seat.clone(),
        talks(1),
        Arc::new(MemoryView::default()),
        "test".into(),
    )
    .with_embed(embed.clone());
    let owner = owner();
    let cancel = Cancel::default();
    let follow = || {
        block(worker.follow(&owner, &cancel))
            .unwrap()
            .missing_vectors
    };
    let view = || worker.read_view(&owner).unwrap();
    let hits = || block(view().by_meaning(&owner, &[1., 0.], Scope::default(), 4)).unwrap();
    assert_eq!(follow(), 1);
    assert_eq!(
        block(view().by_words(&owner, "collected", Scope::default(), 4))
            .unwrap()
            .len(),
        1
    );
    assert!(hits().is_empty());
    assert_eq!(follow(), 0);
    assert_eq!(hits().len(), 1);
    draw(&worker, &seat, 1);
    follow();
    assert_eq!(embed.stored.load(Ordering::SeqCst), 3);
    assert_eq!(hits().len(), 2);
    seat.withdraw("line1").unwrap();
    follow();
    assert!(hits().is_empty());
}

/// Answers one purpose only after the whole message limit has passed.
struct Slow(Use);
impl Embed for Slow {
    fn name(&self) -> &str {
        "slow"
    }
    fn dims(&self) -> usize {
        2
    }
    fn embed<'a>(
        &'a self,
        texts: &'a [String],
        purpose: Use,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, PortError>> {
        let mut left = if purpose == self.0 { 3 } else { 0 };
        Box::pin(std::future::poll_fn(move |cx| {
            if left == 0 {
                return std::task::Poll::Ready(Ok(vec![vec![1., 0.]; texts.len()]));
            }
            left -= 1;
            crate::mind::clock::advance(Duration::from_millis(Heard::LIMIT_MS / 2 - 100));
            cx.waker().wake_by_ref();
            std::task::Poll::Pending
        }))
    }
}

#[test]
fn a_slow_embedding_costs_only_its_own_results() {
    for (slow, late) in [(Use::Asked, 1), (Use::Stored, 0)] {
        let _clock = crate::mind::clock::freeze();
        let (_dir, seat) = setup();
        let worker = Engine::new(
            seat,
            talks(1),
            Arc::new(MemoryView::default()),
            "test".into(),
        )
        .with_embed(Arc::new(Slow(slow)));
        let input = HeardIn {
            owner: owner(),
            session: "new".into(),
            words: "collected".into(),
        };
        let cx = Cx {
            now: At(50),
            utc_offset_min: None,
            deadline: At(5000),
            cancel: Cancel::default(),
        };
        let notes = block(Plug::<Heard>::at(&worker, &input, &cx)).unwrap();
        assert!(notes.iter().any(|n| n.text.contains("Nia collected 1 kg")));
        assert_eq!(worker.path_counts().embed_late, late);
        // The background follower has no message limit and fills the gap.
        block(worker.follow(&owner(), &cx.cancel)).unwrap();
        let view = worker.read_view(&owner()).unwrap();
        let hits = block(view.by_meaning(&owner(), &[1., 0.], Scope::default(), 4)).unwrap();
        assert_eq!(hits.len(), 1);
    }
}

#[test]
fn reopening_after_a_late_note_recovers_claims_once() {
    let _clock = crate::mind::clock::freeze();
    let (_dir, seat) = setup();
    let store = Arc::new(MemoryView::default());
    let open = || Engine::new(seat.clone(), talks(4), store.clone(), "test".into());
    draw(&open(), &seat, 1);
    let input = HeardIn {
        owner: owner(),
        session: "new".into(),
        words: "collected".into(),
    };
    let cx = Cx {
        now: At(50),
        utc_offset_min: None,
        deadline: At(5000),
        cancel: Cancel::default(),
    };
    let slow = open().with_embed(Arc::new(Slow(Use::Stored)));
    let notes = block(Plug::<Heard>::at(&slow, &input, &cx)).unwrap();
    assert!(!notes.is_empty());
    drop(slow);
    let worker = open().with_embed(Arc::new(Slow(Use::Stored)));
    block(worker.follow(&owner(), &cx.cancel)).unwrap();
    drop(worker);
    use crate::mind::ports::View;
    let hits = block(store.by_meaning(&owner(), &[1., 0.], Scope::default(), 10)).unwrap();
    assert_eq!(hits.len(), 5);
}

#[test]
fn withdrawing_a_fact_erases_the_page_body_even_with_an_empty_model_edit() {
    let (_dir, seat) = setup();
    let worker = Engine::new(
        seat.clone(),
        talks(3),
        Arc::new(MemoryView::default()),
        "test".into(),
    )
    .with_thought(Arc::new(Page));
    for n in 1..=3 {
        let Some(Todo::Ask(step, runs)) = block(worker.next(&owner(), NOW)).unwrap() else {
            panic!()
        };
        let text = format!("Nia collected {n} kg");
        let input: Value = serde_json::from_str(&runs.first.input).unwrap();
        let line = &input["new"][0]["line"];
        let reply = json!({"claims":[{"line":line,"text":text,"kind":"fact","holder":"Nia","about":["Nia"]}]});
        let rows = worker
            .read(
                &step,
                &[Asked {
                    run: &runs.first,
                    answer: &Json(reply.to_string()),
                }],
            )
            .unwrap();
        commit(&seat, step, rows);
    }
    let respond = |groups: Value| {
        let Some(Todo::Ask(step, runs)) = block(worker.next(&owner(), NOW)).unwrap() else {
            panic!()
        };
        assert_eq!(runs.first.label, "moirai_page");
        let rows = worker
            .read(
                &step,
                &[Asked {
                    run: &runs.first,
                    answer: &Json(json!({"groups":groups}).to_string()),
                }],
            )
            .unwrap();
        commit(&seat, step, rows);
    };
    respond(json!([{"mode":"sequence","ids":[1,3,5]}]));
    block(worker.follow(&owner(), &Cancel::default())).unwrap();
    let page = snapshot(&seat)
        .rows
        .into_iter()
        .find(|r| {
            r.proposal.kind == kind::CLAIM
                && serde_json::from_str::<Claim>(&r.proposal.body.0)
                    .unwrap()
                    .kind
                    == Kind::Page
        })
        .unwrap();
    assert!(page.proposal.body.0.contains("2 kg"));
    seat.withdraw("line2").unwrap();
    respond(json!([]));
    block(worker.follow(&owner(), &Cancel::default())).unwrap();
    let view = block(worker.recall_view(&owner())).unwrap();
    let left = block(view.claims(&owner(), &[1, 3, 5, page.seq])).unwrap();
    assert_eq!(left.iter().map(|r| r.seq).collect::<Vec<_>>(), [1, 5]);
    assert!(
        snapshot(&seat)
            .rows
            .iter()
            .all(|r| !r.proposal.body.0.contains("2 kg"))
    );
}

/// A cold start that holds the thread until just after the limit.
struct Cold;
impl Embed for Cold {
    fn name(&self) -> &str {
        "cold"
    }
    fn dims(&self) -> usize {
        2
    }
    fn embed<'a>(
        &'a self,
        texts: &'a [String],
        _: Use,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, PortError>> {
        crate::mind::clock::advance(Duration::from_millis(Heard::LIMIT_MS + 22));
        Box::pin(async move { Ok(vec![vec![1., 0.]; texts.len()]) })
    }
}

#[test]
fn a_cold_start_past_the_limit_still_returns_what_the_words_find() {
    let (_dir, seat) = setup();
    let open = || {
        let view = Arc::new(MemoryView::default());
        Engine::new(seat.clone(), talks(2), view, "test".into()).with_embed(Arc::new(Cold))
    };
    let input = HeardIn {
        owner: owner(),
        session: "new".into(),
        words: "collected".into(),
    };
    let cx = Cx {
        now: At(50),
        utc_offset_min: None,
        deadline: At(5000),
        cancel: Cancel::default(),
    };
    let ask = |worker: &Engine| {
        let _clock = crate::mind::clock::freeze();
        block(Plug::<Heard>::at(worker, &input, &cx)).unwrap()
    };
    let worker = open();
    let notes = ask(&worker);
    assert_eq!(notes.len(), 1);
    assert!(notes[0].text.contains("Nia collected 1 kg"));
    // Nobody may have received it, so it stays eligible.
    assert_eq!(ask(&worker), notes);
    // What was forgotten stays forgotten, however late it is.
    seat.withdraw("line1").unwrap();
    for worker in [worker, open()] {
        let notes = ask(&worker);
        assert!(notes[0].text.contains("Nia collected 2 kg"));
        assert!(!notes[0].text.contains("Nia collected 1 kg"));
        assert!(notes[0].from.iter().all(|r| r.id != "line1"));
    }
    seat.withdraw("line2").unwrap();
    assert!(ask(&open()).is_empty());
    cx.cancel.cancel();
    assert!(ask(&open()).is_empty());
}

/// Takes two lines at a time and refuses one part once.
#[derive(Default)]
struct Parts(std::sync::Mutex<Vec<Vec<String>>>);
impl Embed for Parts {
    fn name(&self) -> &str {
        "parts"
    }
    fn dims(&self) -> usize {
        2
    }
    fn embed<'a>(
        &'a self,
        texts: &'a [String],
        _: Use,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, PortError>> {
        Box::pin(async { Ok(vec![vec![1., 0.]; texts.len()]) })
    }
    fn embed_each<'a>(
        &'a self,
        texts: &'a [String],
        _: &'a Cancel,
        ready: &'a mut (dyn FnMut(usize, Vec<f32>) + Send),
    ) -> BoxFuture<'a, Result<(), PortError>> {
        Box::pin(async move {
            let mut asked = self.0.lock().unwrap();
            let first = asked.is_empty();
            asked.push(texts.to_vec());
            for place in (0..texts.len()).filter(|place| !first || !(2..4).contains(place)) {
                ready(place, vec![1., 0.]);
            }
            if first {
                Err(PortError("one part".into()))
            } else {
                Ok(())
            }
        })
    }
}

#[test]
fn the_next_follow_asks_only_for_the_part_that_failed() {
    let (_dir, seat) = setup();
    let embed = Arc::new(Parts::default());
    let worker = Engine::new(
        seat,
        talks(6),
        Arc::new(MemoryView::default()),
        "test".into(),
    )
    .with_embed(embed.clone());
    let owner = owner();
    let follow = || block(worker.follow(&owner, &Cancel::default())).unwrap();
    let hits = || {
        let view = worker.read_view(&owner).unwrap();
        block(view.by_meaning(&owner, &[1., 0.], Scope::default(), 9))
            .unwrap()
            .len()
    };
    assert_eq!(follow().missing_vectors, 2);
    assert_eq!(hits(), 4);
    assert_eq!(follow().missing_vectors, 0);
    assert_eq!(hits(), 6);
    follow();
    let asked = embed.0.lock().unwrap();
    assert_eq!(asked.len(), 2);
    let mut again = asked[1].clone();
    again.sort();
    let mut failed = asked[0][2..4].to_vec();
    failed.sort();
    assert_eq!(again, failed);
}
