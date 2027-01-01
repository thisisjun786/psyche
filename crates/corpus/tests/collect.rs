// SPDX-License-Identifier: AGPL-3.0-only
use psys_corpus::{Batch, Collector, Fault, Kept, Reached, Store};
use psys_outlets::{At, BoxFuture, Cancel, Owner, corpus::*};
use psys_types::Json;
use std::{
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

fn step(position: u64, kind: StepKind) -> Step {
    Step {
        address: Address {
            stream: "session/talk".into(),
            position,
            revision: 1,
        },
        module: Module::Icarus,
        kind,
        turn: Some(1),
        call: None,
        outcome: Outcome::Done,
        body: Json("{}".into()),
        refs: Vec::new(),
        at: At(position),
    }
}

fn seen(steps: Vec<Step>) -> Observation {
    Observation {
        episode: Episode {
            id: "session/talk".into(),
            owner: Owner::new("desk", "person", "agent").unwrap(),
            module: Module::Icarus,
            kind: EpisodeKind::Conversation,
            lineage: Lineage::top("session/talk", Origin::Person),
            at: At(1),
        },
        steps,
    }
}

/// Keeps positions. `down` makes it unreachable and `hangs` never answers.
#[derive(Default)]
struct Shelf {
    kept: Mutex<Vec<u64>>,
    down: AtomicBool,
    hangs: bool,
    refuses: Option<u64>,
}

impl Store for Shelf {
    fn keep<'a>(&'a self, batch: &'a Batch) -> BoxFuture<'a, Result<Kept, Fault>> {
        Box::pin(async move {
            if self.hangs {
                std::future::pending::<()>().await;
            }
            if self.down.load(Ordering::SeqCst) {
                return Err(Fault::Unavailable("down".into()));
            }
            let steps = batch.observations.iter().flat_map(|seen| &seen.steps);
            let positions: Vec<_> = steps.map(|step| step.address.position).collect();
            if positions.iter().any(|at| Some(*at) == self.refuses) {
                return Err(Fault::Refused("bad row".into()));
            }
            let added = positions.len() as u64;
            self.kept.lock().unwrap().extend(positions);
            Ok(Kept {
                added,
                ..Kept::default()
            })
        })
    }

    fn reached<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<Option<Reached>, Fault>> {
        Box::pin(async { Ok(None) })
    }
}

#[test]
fn handing_over_never_waits_for_a_store_that_is_gone() {
    // Nobody takes anything out of the queue.
    let (collector, _worker) = Collector::holding(8);
    let started = Instant::now();
    for at in 0..50_000 {
        collector.observe(seen(vec![step(at, StepKind::Tool)]));
    }
    assert!(started.elapsed() < Duration::from_secs(5));
    let health = collector.health();
    assert_eq!((health.waiting, health.dropped), (8, 49_992));
}

#[tokio::test(start_paused = true)]
async fn a_store_that_comes_back_gets_everything_that_waited() {
    let (collector, worker) = Collector::new();
    let shelf = Shelf::default();
    shelf.down.store(true, Ordering::SeqCst);
    let cancel = Cancel::default();
    for at in 1..=100 {
        collector.observe(seen(vec![step(at, StepKind::Tool)]));
    }
    let host = async {
        tokio::time::sleep(Duration::from_secs(10)).await;
        assert_eq!(collector.health().fault.as_deref(), Some("down"));
        shelf.down.store(false, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_secs(120)).await;
        assert_eq!(collector.health().fault, None);
        cancel.cancel();
    };
    tokio::join!(worker.run(&shelf, &cancel), host);
    assert_eq!(*shelf.kept.lock().unwrap(), (1..=100).collect::<Vec<_>>());
    assert_eq!(collector.health().dropped, 0);
}

#[tokio::test(start_paused = true)]
async fn a_store_that_hangs_is_given_up_at_the_end() {
    let (collector, worker) = Collector::new();
    let shelf = Shelf {
        hangs: true,
        ..Shelf::default()
    };
    let cancel = Cancel::default();
    collector.observe(seen(vec![step(1, StepKind::Tool)]));
    cancel.cancel();
    worker.run(&shelf, &cancel).await;
    assert_eq!(collector.health().dropped, 1);
}

#[tokio::test]
async fn one_bad_row_holds_up_no_other() {
    let (collector, _worker) = Collector::new();
    let shelf = Shelf {
        refuses: Some(2),
        ..Shelf::default()
    };
    let batch = Batch {
        observations: vec![seen((1..=3).map(|at| step(at, StepKind::Tool)).collect())],
        signals: Vec::new(),
    };
    collector.keep(&shelf, batch).await.unwrap();
    assert_eq!(*shelf.kept.lock().unwrap(), [1, 3]);
    let health = collector.health();
    assert_eq!((health.stored, health.refused), (2, 1));
}

#[test]
fn a_call_without_its_route_is_refused_at_the_door() {
    let (collector, _worker) = Collector::new();
    for kind in [StepKind::Model, StepKind::Judgment] {
        collector.observe(seen(vec![step(1, kind)]));
    }
    let health = collector.health();
    assert_eq!((health.waiting, health.refused), (0, 2));
}
