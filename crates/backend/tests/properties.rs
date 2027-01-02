// SPDX-License-Identifier: AGPL-3.0-only
//! What holds however sends, crashes, late replies and restarts interleave.
use proptest::{collection::vec, option, prelude::*};
use psys_backend::{
    Error,
    channel::{self, Author, Batch, Channels, Inbound, Outbound, Place, Receives, Sends},
    clock::{Clock, Misfire, Plan, When},
    delivery::{Deliveries, Found, Receipt, Sent, State},
    store::{Change, FileStore, Row, RowError, Store},
};
use psys_outlets::BoxFuture;
use psys_types::At;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
    task::{Context, Poll, Waker},
};

const POST: &str = "post";

fn run<T>(work: impl Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(work)
}

fn conflict(rows: &BTreeMap<String, Row>, changes: &[Change]) -> bool {
    let mut keys = BTreeSet::new();
    changes.iter().any(|change| {
        let now = rows.get(&change.key).map_or(0, |row| row.version);
        now != change.expect || !keys.insert(&change.key)
    })
}

fn apply(rows: &mut BTreeMap<String, Row>, changes: Vec<Change>) {
    for change in changes {
        let version = change.expect + 1;
        match change.body {
            Some(body) => rows.insert(change.key, Row { version, body }),
            None => rows.remove(&change.key),
        };
    }
}

/// A disk that outlives the program. The commit counted down to is not
/// confirmed, whether or not it was saved.
#[derive(Default)]
struct Disk {
    rows: Mutex<BTreeMap<String, Row>>,
    fault: Mutex<Option<(u8, bool)>>,
}

impl Store for Disk {
    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<Row>, RowError>> {
        Box::pin(async move { Ok(self.rows.lock().unwrap().get(key).cloned()) })
    }
    fn scan<'a>(&'a self, prefix: &'a str) -> BoxFuture<'a, Result<Vec<(String, Row)>, RowError>> {
        Box::pin(async move {
            let rows = self.rows.lock().unwrap();
            let found = rows.iter().filter(|(key, _)| key.starts_with(prefix));
            Ok(found.map(|(key, row)| (key.clone(), row.clone())).collect())
        })
    }
    fn commit(&self, changes: Vec<Change>) -> BoxFuture<'_, Result<(), RowError>> {
        Box::pin(async move {
            let mut rows = self.rows.lock().unwrap();
            if conflict(&rows, &changes) {
                return Err(RowError::Conflict);
            }
            let mut fault = self.fault.lock().unwrap();
            let (now, saved) = match fault.take() {
                Some((0, saved)) => (true, saved),
                later => {
                    *fault = later.map(|(left, saved)| (left - 1, saved));
                    (false, true)
                }
            };
            if saved {
                apply(&mut rows, changes);
            }
            if now {
                return Err(RowError::Unsure("no answer".into()));
            }
            Ok(())
        })
    }
    fn durable(&self) -> bool {
        true
    }
}

#[derive(Clone, Copy, Debug)]
enum Line {
    Good,
    LosesReply,
    LosesMessage,
    Busy,
    Refuses,
    /// The program ends during the call, after or before the message left.
    Hangs(bool),
}

struct Post {
    line: Mutex<Line>,
    arrived: Mutex<BTreeMap<String, u32>>,
    can_look: bool,
}

fn receipt() -> Receipt {
    Receipt {
        message: "post-1".into(),
        at_ms: 5,
    }
}

impl Sends for Post {
    fn name(&self) -> &str {
        POST
    }
    fn send<'a>(&'a self, id: &'a str, _: &'a Outbound) -> BoxFuture<'a, Sent> {
        Box::pin(async move {
            let line = *self.line.lock().unwrap();
            if matches!(line, Line::Good | Line::LosesReply | Line::Hangs(true)) {
                *self.arrived.lock().unwrap().entry(id.into()).or_default() += 1;
            }
            let reason = String::from("scripted");
            match line {
                Line::Good => Sent::Delivered(receipt()),
                Line::LosesReply | Line::LosesMessage => Sent::Unknown { reason },
                Line::Busy => Sent::Refused {
                    reason,
                    retry_after_ms: Some(50),
                },
                Line::Refuses => Sent::Refused {
                    reason,
                    retry_after_ms: None,
                },
                Line::Hangs(_) => std::future::pending().await,
            }
        })
    }
    fn look_up<'a>(&'a self, id: &'a str, _: &'a Outbound) -> BoxFuture<'a, Found> {
        Box::pin(async move {
            match (self.can_look, self.arrived.lock().unwrap().contains_key(id)) {
                (false, _) => Found::Unknown,
                (true, true) => Found::Delivered(receipt()),
                (true, false) => Found::Absent,
            }
        })
    }
}

#[derive(Clone, Debug)]
enum Step {
    Enqueue(usize),
    Deliver(usize, Line, Option<(u8, bool)>),
    /// The result of an attempt is reported again, late or twice.
    Late(usize, u32, bool),
    /// An old look showed that an attempt never arrived, and is told again.
    Absent(usize, u32),
    Restart,
    Wait(u64),
    GiveUp(usize),
    Accept(usize),
}

const IDS: [&str; 2] = ["a", "b"];

fn step() -> impl Strategy<Value = Step> {
    let id = || 0..IDS.len();
    let line = prop_oneof![
        3 => Just(Line::Good),
        2 => Just(Line::LosesReply),
        2 => Just(Line::LosesMessage),
        1 => Just(Line::Busy),
        1 => Just(Line::Refuses),
        2 => any::<bool>().prop_map(Line::Hangs),
    ];
    prop_oneof![
        2 => id().prop_map(Step::Enqueue),
        6 => (id(), line, option::weighted(0.3, (0_u8..4, any::<bool>())))
            .prop_map(|(id, line, fault)| Step::Deliver(id, line, fault)),
        1 => (id(), 0_u32..4, any::<bool>()).prop_map(|(id, n, known)| Step::Late(id, n, known)),
        2 => (id(), 1_u32..4).prop_map(|(id, n)| Step::Absent(id, n)),
        3 => Just(Step::Restart),
        2 => (1_u64..100).prop_map(Step::Wait),
        1 => id().prop_map(Step::GiveUp),
        1 => id().prop_map(Step::Accept),
    ]
}

fn message() -> Outbound {
    let place = Place {
        channel: POST.into(),
        room: "harbour".into(),
        topic: None,
    };
    Outbound::text(place, "The tide turns at six.")
}

/// Drive a future until it waits for the outside, then drop it like a crash.
fn until_it_hangs<T>(work: impl Future<Output = T>) -> Option<T> {
    let mut work = std::pin::pin!(work);
    match work.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(done) => Some(done),
        Poll::Pending => None,
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(1024))]

    /// A message arrives at most once, plus once for each time that a person
    /// accepted a duplicate. No crash, lost answer or restart adds another.
    #[test]
    fn a_message_arrives_at_most_once(
        steps in vec(step(), 1..40),
        can_look in any::<bool>(),
    ) {
        let disk = Disk::default();
        let post = Arc::new(Post {
            line: Mutex::new(Line::Good),
            arrived: Mutex::default(),
            can_look,
        });
        let mut channels = Channels::default();
        channels.add_sender(post.clone()).unwrap();
        let ledger = Deliveries::new(&disk);
        let mut now = 1_000;
        let mut accepted = [0; IDS.len()];
        let mut told = BTreeMap::new();
        let (mut absent, mut arrived_with) = (BTreeSet::new(), BTreeSet::new());
        for step in steps {
            match step {
                Step::Enqueue(id) => {
                    run(ledger.enqueue(IDS[id], &message(), At(now))).unwrap();
                }
                Step::Deliver(id, line, fault) => {
                    let arrived = || post.arrived.lock().unwrap().get(IDS[id]).copied();
                    let before = arrived();
                    *post.line.lock().unwrap() = line;
                    *disk.fault.lock().unwrap() = fault;
                    let _ = until_it_hangs(channels.deliver(&disk, IDS[id], &|| At(now)));
                    *disk.fault.lock().unwrap() = None;
                    if let Some(delivery) = run(ledger.get(IDS[id])).unwrap()
                        && arrived() == before
                        && !arrived_with.contains(&(id, delivery.attempts))
                    {
                        absent.insert((id, delivery.attempts));
                    } else if let Some(delivery) = run(ledger.get(IDS[id])).unwrap() {
                        arrived_with.insert((id, delivery.attempts));
                    }
                }
                Step::Absent(id, attempt) => {
                    if absent.contains(&(id, attempt)) {
                        run(ledger.resolve(IDS[id], attempt, Found::Absent, At(now))).unwrap();
                    }
                }
                Step::Late(id, attempt, known) => {
                    // Only a message that arrived can have a receipt.
                    let sent = if post.arrived.lock().unwrap().contains_key(IDS[id]) {
                        Sent::Delivered(receipt())
                    } else if known {
                        Sent::Unknown { reason: "late".into() }
                    } else {
                        continue;
                    };
                    let _ = run(ledger.settle(IDS[id], attempt, sent, At(now)));
                }
                Step::Restart => {
                    let unknown = run(ledger.recover(At(now))).unwrap();
                    for delivery in unknown {
                        let claim = run(ledger.claim(&delivery.id, At(now)));
                        prop_assert_eq!(claim, Err(Error::CheckFirst));
                    }
                }
                Step::Wait(ms) => now += ms,
                Step::GiveUp(id) => drop(run(ledger.give_up(IDS[id], At(now)))),
                Step::Accept(id) => {
                    accepted[id] += u32::from(run(ledger.accept_duplicate(IDS[id], At(now))).is_ok());
                }
            }
            for (id, accepted) in IDS.iter().zip(accepted) {
                let arrived = post.arrived.lock().unwrap().get(*id).copied().unwrap_or(0);
                prop_assert!(arrived <= 1 + accepted, "{id} arrived {arrived} times");
                let state = run(ledger.get(id)).unwrap().map(|delivery| delivery.state);
                if matches!(state, Some(State::Delivered(_))) {
                    prop_assert!(arrived >= 1, "confirmed without arriving");
                }
            }
            // One notice key names one end for good.
            for notice in run(ledger.notices()).unwrap() {
                let first = told.entry(notice.key.clone()).or_insert_with(|| notice.clone());
                prop_assert_eq!(&*first, &notice);
            }
        }
    }

    /// Every slot is handed out, folded into another wake or reported as left
    /// out, and none of them twice, also if the wall clock jumps back.
    #[test]
    fn every_slot_counts_once(
        every_ms in 1_u64..50,
        from_ms in 1_u64..200,
        misfire in prop_oneof![
            Just(Misfire::Skip),
            Just(Misfire::CoalesceOne),
            (1_u32..6).prop_map(|most| Misfire::CatchUp { most }),
        ],
        grace_ms in 0_u64..100,
        polls in vec((1_u64..1_000, option::weighted(0.2, any::<bool>())), 1..12),
    ) {
        let disk = Disk::default();
        let clock = Clock::new(&disk);
        let plan = Plan { grace_ms, ..Plan::new(When::Every { every_ms, from_ms }, misfire) };
        run(clock.put("tide", plan.clone(), At(0))).unwrap();
        let (mut counted, mut last, mut ids) = (0, 0, BTreeSet::new());
        for (now, fault) in polls {
            *disk.fault.lock().unwrap() = fault.map(|saved| (0, saved));
            let woken = run(clock.poll(At(now)));
            *disk.fault.lock().unwrap() = None;
            // Declared again at every start, and that changes nothing.
            run(clock.put("tide", plan.clone(), At(now))).unwrap();
            let Ok(woken) = woken else {
                // What was saved all the same is found among the unfinished.
                let saved = run(clock.unfinished()).unwrap();
                let schedule = run(clock.schedules()).unwrap().remove(0);
                if schedule.last_ms.is_some_and(|at| at > last) {
                    last = schedule.last_ms.unwrap();
                    counted = (last - from_ms) / every_ms + 1;
                    ids.extend(saved.into_iter().map(|fire| fire.id));
                }
                continue;
            };
            for fire in &woken.fires {
                prop_assert!(ids.insert(fire.id.clone()), "{} came twice", fire.id);
                prop_assert!(fire.scheduled_ms > last && fire.scheduled_ms <= now);
            }
            let folded: u64 = woken.fires.iter().map(|fire| 1 + fire.coalesced).sum();
            counted += folded + woken.skipped.iter().map(|skipped| skipped.count).sum::<u64>();
            last = last.max(run(clock.schedules()).unwrap()[0].last_ms.unwrap_or(0));
            let due = if last < from_ms { 0 } else { (last - from_ms) / every_ms + 1 };
            prop_assert_eq!(counted, due);
        }
    }

    /// A message is taken in once, however often and in whatever batches the
    /// provider repeats it, also after the product has dealt with it.
    #[test]
    fn a_message_comes_in_once(batches in vec((vec(0_u8..6, 0..5), any::<bool>()), 1..10)) {
        let disk = Disk::default();
        let channels = Channels::default();
        let mut taken = BTreeSet::new();
        for (ids, handle) in batches {
            let messages = ids.iter().map(|id| said(*id)).collect();
            let batch = Batch { messages, cursor: None };
            let count = run(channels.accept(&disk, POST, &batch, At(1))).unwrap();
            let fresh = ids.into_iter().filter(|id| taken.insert(*id)).count();
            prop_assert_eq!(count, fresh);
            for message in run(channel::waiting(&disk)).unwrap() {
                if handle {
                    run(channel::handled(&disk, POST, &message.id)).unwrap();
                    run(channel::handled(&disk, POST, &message.id)).unwrap();
                }
            }
        }
    }
}

fn said(id: u8) -> Inbound {
    Inbound {
        id: id.to_string(),
        place: message().place,
        author: Author {
            id: "mara".into(),
            name: "mara".into(),
            automated: false,
        },
        text: "Is the ferry in?".into(),
        attachments: vec![],
        reply_to: None,
        sent_ms: 1,
    }
}

/// A messenger whose reply to one pull waits while a second one overtakes it.
struct Slow {
    first: Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
    cursors: Mutex<Vec<u64>>,
}

impl Receives for Slow {
    fn name(&self) -> &str {
        POST
    }
    fn receive<'a>(&'a self, _: Option<&'a str>) -> BoxFuture<'a, Result<Batch, String>> {
        let cursor = self.cursors.lock().unwrap().remove(0).to_string();
        let gate = self.first.lock().unwrap().take();
        Box::pin(async move {
            if let Some(gate) = gate {
                let _ = gate.await;
            }
            Ok(Batch {
                messages: vec![],
                cursor: Some(cursor),
            })
        })
    }
}

proptest! {
    #[test]
    fn a_late_reply_never_moves_a_cursor(late in 0_u64..100, new in 0_u64..100) {
        let disk = Disk::default();
        let (open, gate) = tokio::sync::oneshot::channel();
        let mut channels = Channels::default();
        channels
            .add_receiver(Arc::new(Slow {
                first: Mutex::new(Some(gate)),
                cursors: Mutex::new(vec![late, new]),
            }))
            .unwrap();
        run(async {
            tokio::join!(channels.pull(&disk, POST, At(1)), async {
                channels.pull(&disk, POST, At(1)).await.unwrap();
                open.send(()).unwrap();
            })
            .0
            .unwrap();
        });
        let rows = disk.rows.lock().unwrap();
        prop_assert_eq!(&rows["channel/cursor/post"].body, &format!("\"{new}\""));
    }
}

#[derive(Clone, Debug)]
enum Write {
    Commit(Vec<(u8, i8, Option<u8>)>),
    Reopen(Vec<u8>),
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    /// The file store against a plain map, with a last line cut short by a crash
    /// before some of the openings.
    #[test]
    fn the_file_store_is_a_map_that_survives(writes in vec(
        prop_oneof![
            4 => vec((0_u8..4, prop_oneof![8 => Just(0_i8), 1 => -1_i8..2], option::of(any::<u8>())), 0..3)
                .prop_map(Write::Commit),
            1 => vec(b' '..b'~', 0..8).prop_map(Write::Reopen),
        ],
        1..20,
    )) {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Some(FileStore::open(dir.path()).unwrap());
        let mut model = BTreeMap::new();
        for write in writes {
            match write {
                Write::Commit(changes) => {
                    let changes: Vec<_> = changes
                        .into_iter()
                        .map(|(key, off, body)| {
                            let key = key.to_string();
                            let version = model.get(&key).map_or(0, |row: &Row| row.version);
                            let expect = version.saturating_add_signed(off.into());
                            Change { key, expect, body: body.map(|body| body.to_string()) }
                        })
                        .collect();
                    let result = run(store.as_ref().unwrap().commit(changes.clone()));
                    if conflict(&model, &changes) {
                        prop_assert_eq!(result, Err(RowError::Conflict));
                    } else {
                        prop_assert_eq!(result, Ok(()));
                        apply(&mut model, changes);
                    }
                }
                Write::Reopen(cut) => {
                    drop(store.take());
                    let log = dir.path().join("log.jsonl");
                    let mut bytes = std::fs::read(&log).unwrap();
                    bytes.extend(cut);
                    std::fs::write(&log, bytes).unwrap();
                    store = Some(FileStore::open(dir.path()).unwrap());
                }
            }
            let rows: BTreeMap<_, _> =
                run(store.as_ref().unwrap().scan("")).unwrap().into_iter().collect();
            prop_assert_eq!(&rows, &model);
        }
    }
}
