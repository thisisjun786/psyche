// SPDX-License-Identifier: AGPL-3.0-only
#[path = "random_orders/disk.rs"]
mod disk;
#[path = "random_orders/script.rs"]
mod script;
#[path = "common/session.rs"]
mod session;
#[path = "random_orders/successive.rs"]
mod successive;

use psys_outlets::BoxFuture;
use psys_permission::{Gate, Rules};
use psys_runtime::{Decision, EventKind, How as Open, Icarus, Parts, Reason, Status};
use psys_session_journal::{FileStore, Session};
use psys_types::*;
use std::{fs, path::Path, sync::Arc, time::Duration};

const IDS: [&str; 5] = ["east", "west", "north", "note", "map"];
const WRITE: usize = 3;
const READ: usize = 4;
const GOAL: &str = "inspect the crossings";
const UPDATE: &str = "also check clearance";
const DONE: &str = "survey complete";

struct Ask;
impl Rules for Ask {
    fn may(&self, _: &SessionKey, _: &Call, yes: bool) -> Option<bool> {
        yes.then_some(true)
    }
}

fn parent() -> SessionKey {
    SessionKey {
        owner: Owner::new("atlas", "reader", "guide").unwrap(),
        name: "parent".into(),
    }
}

async fn journal(dir: &Path, key: SessionKey) -> Vec<Item> {
    let file = FileStore::open(dir.join(&key.name)).unwrap();
    Session::open(key, RunId(1), &Gate::new(Box::new(Ask)), file)
        .await
        .unwrap()
        .items()
        .unwrap()
        .to_vec()
}

#[derive(Debug)]
enum Step {
    Decide(usize),
    Release(usize),
    Say,
}

#[derive(Debug)]
struct Plan {
    calls: [usize; 5],
    denied: usize,
    steps: Vec<Step>,
    delivery: Delivery,
    format: Format,
    cut: usize,
}

impl Plan {
    fn new(seed: u64, format: Format) -> Self {
        let mut state = seed;
        let mut pick = |n: usize| {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
            (state >> 32) as usize % n
        };
        let mut calls = [0, 1, 2, 3, 4];
        for i in 1..calls.len() {
            calls.swap(i, pick(i + 1));
        }
        let denied = pick(3);
        let mut ready = Vec::from(calls.map(Step::Decide));
        let mut steps = vec![];
        while !ready.is_empty() {
            let step = ready.swap_remove(pick(ready.len()));
            if let Step::Decide(i) = step
                && i < WRITE
                && i != denied
            {
                ready.push(Step::Release(i));
            }
            steps.push(step);
        }
        let last = steps
            .iter()
            .rposition(|s| matches!(s, Step::Decide(_)))
            .unwrap();
        steps.insert(pick(last + 1), Step::Say);
        let delivery = if seed.is_multiple_of(2) {
            Delivery::Immediate
        } else {
            Delivery::FollowUp
        };
        Self {
            calls,
            denied,
            steps,
            delivery,
            format,
            cut: pick(usize::MAX),
        }
    }

    async fn run(&self, dir: &Path, kill: usize) -> usize {
        let history = if dir.join("parent").exists() {
            journal(dir, parent()).await
        } else {
            vec![]
        };
        let script = Arc::new(script::Script::new(self));
        let disk = disk::Disk::new(dir, kill);
        let count = disk.count.clone();
        let mut parts = Parts::new(script.clone(), Gate::new(Box::new(Ask)), move |key| {
            disk.store(key)
        });
        let note = dir.join("note.txt");
        parts.hands = Some(Arc::new(script::Hands(note.clone())));
        parts.classify = |tool| {
            if tool == "read" {
                Kind::Read
            } else {
                Kind::Outward
            }
        };
        let live = Icarus::new(parts)
            .open(
                parent(),
                script::opening(dir, self.format),
                Open::Either,
                history
                    .is_empty()
                    .then(|| (GOAL.into(), Delivery::Immediate)),
            )
            .await
            .unwrap();
        // Replay the same gates from event zero, skipping durable host commands.
        let mut events = live.events_after(0);
        let mut questions = [None; 5];
        let mut steps = self.steps.iter();
        let mut waiting = None;
        let mut ack = false;
        loop {
            match events.recv().await.expect("driver closed").kind {
                EventKind::Question {
                    id,
                    call_id,
                    reason,
                    ..
                } => {
                    assert_eq!(reason, Reason::Permission);
                    let i = IDS.iter().position(|&s| s == call_id).unwrap();
                    if questions[i].replace(id).is_some() {
                        // A vanished launch with no effect may require a new revision.
                        assert_eq!(i, WRITE);
                        assert!(!note.exists());
                        assert_eq!(live.answer(id, Decision::Yes).await.unwrap(), Status::Taken);
                    }
                }
                EventKind::Used(r) if r.request == 2 => ack = false,
                EventKind::ToolEnded { call_id, how } => {
                    let i = waiting.take().expect("unexpected or duplicate settlement");
                    assert_eq!(call_id, IDS[i]);
                    assert_eq!(
                        how,
                        if i == self.denied {
                            How::Blocked
                        } else {
                            How::Done
                        }
                    );
                }
                EventKind::Ended { answer, why } => {
                    assert_eq!(answer.as_deref(), Some(DONE), "{why}");
                    assert!(steps.next().is_none() && waiting.is_none() && !ack);
                    break;
                }
                EventKind::Failure(e) => panic!("{e}"),
                EventKind::Unread { .. } => panic!("lost update"),
                _ => continue,
            }
            while !ack && waiting.is_none() && questions.iter().all(Option::is_some) {
                match steps.next() {
                    Some(Step::Say) => {
                        if !history
                            .iter()
                            .any(|i| matches!(&i.event, Entry::Words(m) if m.text == UPDATE))
                        {
                            live.say(UPDATE, self.delivery).await.unwrap();
                        }
                        ack = true;
                    }
                    Some(&Step::Decide(i)) => {
                        let q = questions[i].unwrap();
                        if !history.iter().any(|item| matches!(item.event, Entry::QuestionClosed { id, .. } if id == q)) {
                            let decision = if i == self.denied { Decision::No } else { Decision::Yes };
                            assert_eq!(live.answer(q, decision).await.unwrap(), Status::Taken);
                        }
                        if i >= WRITE || i == self.denied {
                            waiting = Some(i);
                        }
                    }
                    Some(&Step::Release(i)) => {
                        script.release[i].notify_one();
                        waiting = Some(i);
                    }
                    None => break,
                }
            }
        }
        live.close().await.unwrap();
        assert_eq!(fs::read_to_string(note).unwrap(), "x\n");
        let items = journal(dir, parent()).await;
        let mut starts = vec![];
        for item in &items {
            if let Entry::ChildStarted(c) = &item.event {
                starts.push(c.call_id.as_str());
                let child = journal(dir, c.child.clone()).await;
                check_end(&child, &format!("{} clear", c.call_id));
            }
        }
        starts.sort_unstable();
        let mut expected = IDS[..3].to_vec();
        expected.remove(self.denied);
        expected.sort_unstable();
        assert_eq!(starts, expected);
        check_end(&items, DONE);
        count.load(std::sync::atomic::Ordering::Relaxed)
    }
}

fn check_end(items: &[Item], expected: &str) {
    let ends: Vec<_> = items
        .iter()
        .filter_map(|i| match &i.event {
            Entry::Ended { answer, .. } => Some(answer.as_deref()),
            _ => None,
        })
        .collect();
    assert_eq!(ends, [Some(expected)]);
}

#[tokio::test]
async fn random_orders() {
    exercise("random_orders", false).await;
}

#[tokio::test]
async fn successive_answers() {
    exercise("successive_answers", true).await;
}

async fn exercise(name: &str, successive: bool) {
    let number = |key, default| std::env::var(key).map_or(default, |s| s.parse::<u64>().unwrap());
    // The default range hits both parent and child journals. Reproduce one
    // schedule with ICARUS_SEED=<seed> ICARUS_SEEDS=1.
    let start = number("ICARUS_SEED", 5);
    let seeds = number("ICARUS_SEEDS", 6);
    assert!(seeds > 0);
    let limit = Duration::from_secs(10);
    if let Ok(point) = std::env::var("ICARUS_RANDOM_APPEND") {
        let format = if std::env::var_os("ICARUS_RESPONSES").is_some() {
            Format::Responses
        } else {
            Format::Messages
        };
        let plan = Plan::new(start, format);
        let dir = std::env::current_dir().unwrap();
        let kill = point.parse().unwrap();
        if successive {
            tokio::time::timeout(limit, plan.successive(&dir, kill, start))
                .await
                .unwrap();
        } else {
            tokio::time::timeout(limit, plan.run(&dir, kill))
                .await
                .unwrap();
        }
        panic!("did not reach append {point}");
    }
    for seed in start..start + seeds {
        for format in [Format::Messages, Format::Responses] {
            let plan = Plan::new(seed, format);
            eprintln!("{name} seed={seed} {plan:?}");
            let control = tempfile::tempdir().unwrap();
            let dir = tempfile::tempdir().unwrap();
            if successive {
                let (writes, overlap) =
                    tokio::time::timeout(limit, plan.successive(control.path(), 0, seed))
                        .await
                        .unwrap();
                assert!((1..writes).contains(&overlap));
                let both_live = seed.is_multiple_of(2);
                let point = if both_live {
                    overlap
                } else {
                    1 + plan.cut % writes
                };
                eprintln!("seed={seed} append={point}/{writes} overlap={overlap}");
                disk::crash(name, dir.path(), seed, format, point);
                if both_live {
                    successive::check_overlap(dir.path()).await;
                }
                tokio::time::timeout(limit, plan.successive(dir.path(), 0, seed))
                    .await
                    .unwrap();
                continue;
            }
            let writes = tokio::time::timeout(limit, plan.run(control.path(), 0))
                .await
                .unwrap();
            let point = 1 + plan.cut % writes;
            eprintln!("seed={seed} append={point}/{writes}");
            disk::crash(name, dir.path(), seed, format, point);
            tokio::time::timeout(limit, plan.run(dir.path(), 0))
                .await
                .unwrap();
        }
    }
}
