// SPDX-License-Identifier: AGPL-3.0-only
//! Rows that came back from a backup do nothing for a second time.
use psys_backend::{
    Error, Restored,
    approval::{Approvers, Ending, Question, Relay, Vote},
    channel::{Channels, Outbound, Place, Sends},
    clock::{Clock, Misfire, Plan, When},
    delivery::{Deliveries, Found, Receipt, Sent, State},
    store::{Change, FileStore, Row, Store},
};
use psys_outlets::{
    BoxFuture,
    commit::Unsure,
    delivery::{Attempts, Stage, Standing},
    rows::{RowError, Settle},
};
use psys_types::{Act, At, Call, Kind, Owner, RunId, SessionKey};
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

const BACKUP: At = At(1_000);
const RESTORE: At = At(10_500);

#[tokio::test]
async fn a_restored_store_sends_nothing_twice_and_wakes_as_its_schedules_say() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileStore::open(dir.path()).unwrap();
    let ledger = Deliveries::new(&store);
    let place = Place {
        channel: "post".into(),
        room: "harbour".into(),
        topic: None,
    };
    for id in ["busy", "flying", "waiting"] {
        let message = Outbound::text(place.clone(), id);
        ledger.enqueue(id, &message, BACKUP).await.unwrap();
    }
    ledger.claim("flying", BACKUP).await.unwrap();
    let attempt = ledger.claim("busy", BACKUP).await.unwrap();
    let later = Sent::Refused {
        reason: "busy".into(),
        retry_after_ms: Some(1 << 50),
    };
    ledger
        .settle("busy", attempt.number, later, BACKUP)
        .await
        .unwrap();
    let clock = Clock::new(&store);
    let every = When::Every {
        every_ms: 1_000,
        from_ms: 0,
    };
    let plan = Plan::new(every, Misfire::CatchUp { most: 9 });
    clock.put("tide", plan.clone(), BACKUP).await.unwrap();
    clock.put("paused", plan, BACKUP).await.unwrap();
    clock.pause("paused").await.unwrap();

    Restored.settle(&store, RESTORE).await.unwrap();

    let open = ledger.open().await.unwrap();
    assert_eq!(open.len(), 3);
    for delivery in open {
        assert!(
            matches!(delivery.state, State::Uncertain { .. }),
            "{delivery:?}"
        );
        let again = ledger.claim(&delivery.id, At(u64::MAX)).await;
        assert_eq!(again, Err(Error::CheckFirst));
    }
    // Nothing polled since the backup, so the misfire rule decides about what passed.
    let woken = clock.poll(RESTORE).await.unwrap();
    let slots: Vec<_> = woken.fires.iter().map(|fire| fire.scheduled_ms).collect();
    assert_eq!(
        slots,
        [2, 3, 4, 5, 6, 7, 8, 9, 10].map(|second| second * 1_000)
    );
    assert!(woken.fires.iter().all(|fire| fire.schedule == "tide"));
    assert_eq!(clock.unfinished().await.unwrap(), woken.fires);
    assert_eq!(clock.next_wake().await.unwrap(), Some(At(11_000)));
}

struct Everyone;

impl Approvers for Everyone {
    fn may(&self, _: &Vote, _: &Question) -> bool {
        true
    }
}

#[tokio::test]
async fn an_approval_from_before_the_restore_still_stands() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(FileStore::open(dir.path()).unwrap());
    let relay = Relay::new(store.clone(), Box::new(Everyone));
    let who = SessionKey {
        owner: Owner::new("harbour", "mara", "clerk").unwrap(),
        name: "main".into(),
    };
    let ask = async |id: u64| {
        let act = Act {
            id,
            rev: 1,
            kind: Kind::Outward,
        };
        let call = Call {
            act,
            tool: "pay".into(),
            args: "{}".into(),
        };
        let late = At(u64::MAX);
        let question = Question::new(&who, RunId(1), &call, "Pay", false, late);
        relay.ask(&question, BACKUP).await.unwrap()
    };
    let (given, open) = (ask(1).await, ask(2).await);
    let vote = Vote::new(&given, true, "terminal", "mara");
    relay.decide(&vote, BACKUP).await.unwrap();

    Restored.settle(store.as_ref(), RESTORE).await.unwrap();

    let ending = async |id: &str| relay.card(id).await.unwrap().unwrap().ending;
    assert_eq!(ending(&given.id).await, Some(Ending::Allowed));
    assert!(relay.answer(&given.id).await.unwrap().is_some());
    assert_eq!(ending(&open.id).await, None);
}

#[tokio::test]
async fn schedules_come_back_exactly_as_the_backup_has_them() {
    let store = Rows::default();
    let clock = Clock::new(&store);
    let once = Plan::new(When::Once { at_ms: 5_000 }, Misfire::CoalesceOne);
    let missed = |misfire| {
        let (every_ms, from_ms) = (1_000, 0);
        Plan {
            grace_ms: 0,
            ..Plan::new(When::Every { every_ms, from_ms }, misfire)
        }
    };
    clock
        .put("handed", missed(Misfire::CoalesceOne), At(0))
        .await
        .unwrap();
    let handed = clock.poll(BACKUP).await.unwrap().fires;
    assert_eq!(handed.len(), 1);
    clock.put("once", once, BACKUP).await.unwrap();
    clock
        .put("skips", missed(Misfire::Skip), BACKUP)
        .await
        .unwrap();
    clock
        .put("joins", missed(Misfire::CoalesceOne), BACKUP)
        .await
        .unwrap();
    let backup = store.rows.lock().unwrap().clone();

    Restored.settle(&store, RESTORE).await.unwrap();

    assert_eq!(*store.rows.lock().unwrap(), backup);
    assert_eq!(clock.unfinished().await.unwrap(), handed);
    let woken = clock.poll(RESTORE).await.unwrap();
    let fires = |id: &str| {
        let own = woken.fires.iter().filter(|fire| fire.schedule == id);
        own.map(|fire| (fire.scheduled_ms, fire.coalesced))
            .collect::<Vec<_>>()
    };
    assert_eq!(fires("once"), [(5_000, 0)]);
    assert_eq!(fires("joins"), [(10_000, 9)]);
    assert_eq!(fires("skips"), []);
    assert_eq!((woken.skipped.len(), woken.skipped[0].count), (1, 10));
}

#[tokio::test]
async fn an_id_from_after_the_backup_never_names_another_message() {
    let store = Rows::default();
    let post = Arc::new(Post::default());
    let mut channels = Channels::default();
    channels.add_sender(post.clone()).unwrap();
    let ledger = Deliveries::new(&store);
    let first = Outbound::text(place(), "Low tide at six");
    let other = Outbound::text(place(), "High tide at noon");
    ledger.enqueue("tide", &first, BACKUP).await.unwrap();
    channels.deliver(&store, "tide", &|| BACKUP).await.unwrap();

    // The backup is from before the message.
    store.rows.lock().unwrap().clear();
    let reused = ledger.enqueue("tide", &other, RESTORE).await;
    assert_eq!(reused, Err(Error::ReusedId));
    assert!(ledger.get("tide").await.unwrap().is_none());
    // The same message has arrived already.
    ledger.enqueue("tide", &first, RESTORE).await.unwrap();
    let sent = channels.deliver(&store, "tide", &|| RESTORE).await.unwrap();
    assert_eq!(sent.state, State::Delivered(receipt("tide")));
    assert_eq!(post.count("tide"), 1);

    // It was recorded while nobody could read the ledger, so it ends unsent.
    store.rows.lock().unwrap().clear();
    store.outside.closed.store(true, Ordering::SeqCst);
    ledger.enqueue("tide", &other, RESTORE).await.unwrap();
    let waits = channels.deliver(&store, "tide", &|| RESTORE).await;
    assert!(matches!(waits, Err(Error::Ledger(_))));
    store.outside.closed.store(false, Ordering::SeqCst);
    let ended = channels.deliver(&store, "tide", &|| RESTORE).await.unwrap();
    assert!(matches!(ended.state, State::Altered { .. }), "{ended:?}");
    assert_eq!(
        ledger.arrived("tide", RESTORE).await.unwrap(),
        Some(receipt("tide"))
    );
    assert_eq!(post.count("tide"), 1);
    // One that was withdrawn does not take over the receipt of the other one.
    store.rows.lock().unwrap().clear();
    store.outside.closed.store(true, Ordering::SeqCst);
    ledger.enqueue("tide", &other, RESTORE).await.unwrap();
    ledger.cancel("tide", RESTORE).await.unwrap();
    store.outside.closed.store(false, Ordering::SeqCst);
    let ended = ledger.caught_up("tide", RESTORE).await.unwrap();
    assert_eq!(ended.state, State::Cancelled);

    // Another program names the ID between the look and the sending.
    *store.outside.rival.lock().unwrap() = Some("0".repeat(64));
    ledger.enqueue("ebb", &first, RESTORE).await.unwrap();
    let refused = channels.deliver(&store, "ebb", &|| RESTORE).await;
    assert!(matches!(refused, Err(Error::Ledger(_))), "{refused:?}");
    let ended = channels.deliver(&store, "ebb", &|| RESTORE).await.unwrap();
    assert!(matches!(ended.state, State::Altered { .. }), "{ended:?}");
    assert_eq!(post.count("ebb"), 0);
}

#[tokio::test]
async fn a_damaged_row_stops_the_settling_under_its_own_name() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileStore::open(dir.path()).unwrap();
    let key = "delivery/item/tide".to_owned();
    let damaged = Change {
        key: key.clone(),
        expect: 0,
        body: Some("{".into()),
    };
    let open = Change::put("delivery/open/tide".into(), 0, &()).unwrap();
    store.commit(vec![damaged, open]).await.unwrap();
    let settled = Restored.settle(&store, RESTORE).await;
    assert_eq!(settled, Err(RowError::Damaged(key)));
}

type Kept = BTreeMap<String, BTreeMap<u32, Stage>>;

/// A ledger that no restore takes back, with the rules of the real one.
#[derive(Default)]
struct Outside {
    attempts: Mutex<Kept>,
    contents: Mutex<BTreeMap<String, String>>,
    /// What another program names an ID right before this one does.
    rival: Mutex<Option<String>>,
    closed: AtomicBool,
}

impl Outside {
    fn open(&self) -> Result<MutexGuard<'_, Kept>, Unsure> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(Unsure("unknown format".into()));
        }
        Ok(self.attempts.lock().unwrap())
    }
}

fn last(all: Option<&BTreeMap<u32, Stage>>) -> Option<Standing> {
    let all = all?;
    let arrived = all.iter().find(|(_, s)| matches!(s, Stage::Delivered(_)));
    arrived
        .or_else(|| all.last_key_value())
        .map(|(n, s)| Standing {
            attempt: *n,
            stage: s.clone(),
        })
}

impl Attempts for Outside {
    fn standing<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<Option<Standing>, Unsure>> {
        Box::pin(async move { Ok(last(self.open()?.get(id))) })
    }
    fn content<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<Option<String>, Unsure>> {
        Box::pin(async move {
            drop(self.open()?);
            Ok(self.contents.lock().unwrap().get(id).cloned())
        })
    }
    fn name<'a>(&'a self, id: &'a str, content: &'a str) -> BoxFuture<'a, Result<(), Unsure>> {
        Box::pin(async move {
            drop(self.open()?);
            let mut contents = self.contents.lock().unwrap();
            if let Some(rival) = self.rival.lock().unwrap().take() {
                contents.entry(id.into()).or_insert(rival);
            }
            contents.entry(id.into()).or_insert(content.into());
            Ok(())
        })
    }
    fn begin<'a>(&'a self, id: &'a str, attempt: u32) -> BoxFuture<'a, Result<(), Unsure>> {
        Box::pin(async move {
            let mut all = self.open()?;
            let free = last(all.get(id)).is_none_or(|last| match last.stage {
                Stage::Failed { retry_ms: Some(_) } => attempt > last.attempt,
                Stage::Planned => attempt >= last.attempt,
                _ => false,
            });
            if !free {
                return Err(Unsure("already started".into()));
            }
            let own = all.entry(id.into()).or_default();
            own.insert(attempt, Stage::Dispatching);
            Ok(())
        })
    }
    fn record<'a>(
        &'a self,
        id: &'a str,
        attempt: u32,
        stage: Stage,
    ) -> BoxFuture<'a, Result<(), Unsure>> {
        Box::pin(async move {
            let mut all = self.open()?;
            let own = all.entry(id.into()).or_default();
            let old = own.get(&attempt);
            let refused = |stage: Option<&Stage>| matches!(stage, Some(Stage::Failed { .. }));
            let again = refused(old) && refused(Some(&stage));
            if !again && !matches!(old, Some(Stage::Delivered(_))) {
                own.insert(attempt, stage);
            }
            Ok(())
        })
    }
}

/// Rows that a test can copy and bring back.
#[derive(Default)]
struct Rows {
    rows: Mutex<BTreeMap<String, Row>>,
    outside: Outside,
}

impl Store for Rows {
    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<Row>, RowError>> {
        Box::pin(async move { Ok(self.rows.lock().unwrap().get(key).cloned()) })
    }
    fn scan<'a>(&'a self, prefix: &'a str) -> BoxFuture<'a, Result<Vec<(String, Row)>, RowError>> {
        Box::pin(async move {
            let rows = self.rows.lock().unwrap().clone().into_iter();
            Ok(rows.filter(|(key, _)| key.starts_with(prefix)).collect())
        })
    }
    fn commit(&self, changes: Vec<Change>) -> BoxFuture<'_, Result<(), RowError>> {
        Box::pin(async move {
            let mut rows = self.rows.lock().unwrap();
            let now = |key: &str| rows.get(key).map_or(0, |row| row.version);
            if changes.iter().any(|new| now(&new.key) != new.expect) {
                return Err(RowError::Conflict);
            }
            for change in changes {
                let version = change.expect + 1;
                match change.body {
                    Some(body) => drop(rows.insert(change.key, Row { version, body })),
                    None => drop(rows.remove(&change.key)),
                }
            }
            Ok(())
        })
    }
    fn durable(&self) -> bool {
        true
    }
    fn attempts(&self) -> Option<&dyn Attempts> {
        Some(&self.outside)
    }
}

const MINUTE: u64 = 60_000;
/// What [`Post`] answers, beside 0 for a receipt, 1 for no answer and 2 for the end
/// of the program.
const REFUSES_ONCE: usize = 3;
const REFUSES: usize = 4;
const REFUSES_A_MINUTE: usize = 5;

/// A messenger that can lose answers, and cannot always say what arrived.
#[derive(Default)]
struct Post {
    arrived: Mutex<Vec<String>>,
    /// Every time it was asked, also if it refused.
    calls: Mutex<Vec<String>>,
    answers: AtomicUsize,
    looks: AtomicBool,
}

impl Post {
    fn count(&self, id: &str) -> usize {
        let arrived = self.arrived.lock().unwrap();
        arrived.iter().filter(|own| *own == id).count()
    }
    fn asked(&self, id: &str) -> usize {
        let calls = self.calls.lock().unwrap();
        calls.iter().filter(|own| *own == id).count()
    }
}

fn receipt(id: &str) -> Receipt {
    Receipt {
        message: format!("post-{id}"),
        at_ms: 5,
    }
}

impl Sends for Post {
    fn name(&self) -> &str {
        "post"
    }
    fn send<'a>(&'a self, id: &'a str, _: &'a Outbound) -> BoxFuture<'a, Sent> {
        Box::pin(async move {
            self.calls.lock().unwrap().push(id.into());
            let answer = self.answers.load(Ordering::SeqCst);
            let reason = "no answer".into();
            if let REFUSES_ONCE | REFUSES | REFUSES_A_MINUTE = answer {
                let retry_after_ms = match answer {
                    REFUSES_ONCE => Some(0),
                    REFUSES => None,
                    _ => Some(MINUTE),
                };
                return Sent::Refused {
                    reason,
                    retry_after_ms,
                };
            }
            self.arrived.lock().unwrap().push(id.into());
            match answer {
                0 => Sent::Delivered(receipt(id)),
                1 => Sent::Unknown { reason },
                // The program ends here.
                _ => std::future::pending().await,
            }
        })
    }
    fn look_up<'a>(&'a self, id: &'a str, _: &'a Outbound) -> BoxFuture<'a, Found> {
        Box::pin(async move {
            match (self.looks.load(Ordering::SeqCst), self.count(id)) {
                (false, _) => Found::Unknown,
                (true, 0) => Found::Absent,
                (true, _) => Found::Delivered(receipt(id)),
            }
        })
    }
}

fn place() -> Place {
    Place {
        channel: "post".into(),
        room: "harbour".into(),
        topic: None,
    }
}

fn post(store: &Rows) -> (Deliveries<'_>, Arc<Post>, Channels) {
    let post = Arc::new(Post::default());
    let mut channels = Channels::default();
    channels.add_sender(post.clone()).unwrap();
    (Deliveries::new(store), post, channels)
}

/// Poll once, then drop the future as the end of the program would.
fn once<T>(future: impl Future<Output = T>) -> Option<T> {
    let mut future = std::pin::pin!(future);
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    match future.as_mut().poll(&mut context) {
        std::task::Poll::Ready(done) => Some(done),
        std::task::Poll::Pending => None,
    }
}

/// Whatever was sent, lost or decided before, no restore of any earlier backup lets
/// a message out more often than a person allowed, or against what the messenger said.
#[test]
fn no_restore_at_any_moment_sends_a_message_twice() {
    let (mut restores, mut proven, mut sent, mut refusals) = (0, 0, 0, 0);
    for seed in 0..2_000_u64 {
        let mut state = seed;
        let mut below = |end: usize| {
            state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut n = state;
            n = (n ^ (n >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            n = (n ^ (n >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            usize::try_from((n ^ (n >> 31)) % end as u64).unwrap()
        };
        let store = Rows::default();
        let (ledger, post, channels) = post(&store);
        let mut backups = vec![BTreeMap::new()];
        let mut allowed = BTreeMap::<&str, usize>::new();
        // Until when the messenger refused it.
        let mut refused = BTreeMap::<&str, u64>::new();
        let mut now = BACKUP;
        for _ in 0..50 {
            now.0 += below(30_000) as u64;
            let id = ["a", "b"][below(2)];
            match below(9) {
                0 | 1 => {
                    let message = Outbound::text(place(), id);
                    once(ledger.enqueue(id, &message, now)).unwrap().unwrap();
                }
                2..=4 => {
                    let answer = below(6);
                    post.answers.store(answer, Ordering::SeqCst);
                    post.looks.store(below(3) == 0, Ordering::SeqCst);
                    let before = post.asked(id);
                    let _ = once(channels.deliver(&store, id, &|| now));
                    if post.asked(id) > before {
                        let until = refused.get(id).copied().unwrap_or(0);
                        assert!(
                            now.0 >= until,
                            "seed {seed}: {id} at {now:?} before {until}"
                        );
                        let until = match answer {
                            REFUSES => u64::MAX,
                            REFUSES_A_MINUTE => now.0 + MINUTE,
                            _ => 0,
                        };
                        refused.insert(id, until);
                    }
                }
                5 => drop(once(ledger.recover(now)).unwrap().unwrap()),
                6 => {
                    if once(ledger.accept_duplicate(id, now)).unwrap().is_ok() {
                        *allowed.entry(id).or_default() += 1;
                    }
                }
                7 => backups.push(store.rows.lock().unwrap().clone()),
                _ => {
                    let backup = backups[below(backups.len())].clone();
                    *store.rows.lock().unwrap() = backup;
                    once(Restored.settle(&store, now)).unwrap().unwrap();
                    restores += 1;
                }
            }
            for id in ["a", "b"] {
                let limit = 1 + allowed.get(id).copied().unwrap_or(0);
                assert!(post.count(id) <= limit, "seed {seed}: {id}");
                let Some(own) = once(ledger.get(id)).unwrap().unwrap() else {
                    continue;
                };
                if matches!(own.state, State::Delivered(_)) {
                    assert!(post.count(id) > 0, "seed {seed}: {id} never arrived");
                    proven += 1;
                }
            }
        }
        sent += post.arrived.lock().unwrap().len();
        refusals += refused.values().filter(|until| **until > 0).count();
    }
    assert!(restores > 1_000 && proven > 1_000 && sent > 1_000 && refusals > 500);
}

#[tokio::test]
async fn the_ledger_outside_knows_what_a_backup_does_not() {
    let store = Rows::default();
    let (ledger, post, channels) = post(&store);
    let message = Outbound::text(place(), "Low tide at six");
    for id in ["before", "refused", "waiting"] {
        ledger.enqueue(id, &message, BACKUP).await.unwrap();
    }
    post.answers.store(REFUSES_ONCE, Ordering::SeqCst);
    channels
        .deliver(&store, "refused", &|| BACKUP)
        .await
        .unwrap();
    let backup = store.rows.lock().unwrap().clone();
    post.answers.store(0, Ordering::SeqCst);
    channels
        .deliver(&store, "before", &|| BACKUP)
        .await
        .unwrap();
    ledger.enqueue("after", &message, BACKUP).await.unwrap();
    channels.deliver(&store, "after", &|| BACKUP).await.unwrap();
    // This one stops between its record and the messenger.
    ledger.enqueue("stopped", &message, BACKUP).await.unwrap();
    ledger.claim("stopped", BACKUP).await.unwrap();

    *store.rows.lock().unwrap() = backup;
    Restored.settle(&store, RESTORE).await.unwrap();
    let state = async |id: &str| ledger.get(id).await.unwrap().unwrap().state;
    assert_eq!(state("before").await, State::Delivered(receipt("before")));
    // It certainly did not arrive, so it may go out now.
    assert!(matches!(state("refused").await, State::Failed { .. }));
    channels
        .deliver(&store, "refused", &|| RESTORE)
        .await
        .unwrap();
    // No attempt at this one ever began, so nobody has to look for it.
    assert_eq!(state("waiting").await, State::Planned);
    channels
        .deliver(&store, "waiting", &|| RESTORE)
        .await
        .unwrap();
    // The product's restored journal asks for these again.
    for id in ["after", "stopped"] {
        ledger.enqueue(id, &message, RESTORE).await.unwrap();
        channels.deliver(&store, id, &|| RESTORE).await.unwrap();
    }
    assert_eq!(state("after").await, State::Delivered(receipt("after")));
    assert!(matches!(state("stopped").await, State::Uncertain { .. }));
    assert_eq!(
        *post.arrived.lock().unwrap(),
        ["before", "after", "refused", "waiting"]
    );
}

/// A backup from before four sends comes back, with their rows or without them.
#[tokio::test]
async fn each_end_of_a_send_holds_after_a_backup_from_before_it() {
    for known in [true, false] {
        let store = Rows::default();
        let (ledger, post, channels) = post(&store);
        let sends = [
            ("refused", REFUSES),
            ("busy", REFUSES_A_MINUTE),
            ("lost", 1),
            ("sent", 0),
        ];
        let message = Outbound::text(place(), "Low tide at six");
        let enqueue = async |now| {
            for (id, _) in sends {
                ledger.enqueue(id, &message, now).await.unwrap();
            }
        };
        let empty = store.rows.lock().unwrap().clone();
        enqueue(BACKUP).await;
        let full = store.rows.lock().unwrap().clone();
        for (id, answer) in sends {
            post.answers.store(answer, Ordering::SeqCst);
            channels.deliver(&store, id, &|| BACKUP).await.unwrap();
        }

        *store.rows.lock().unwrap() = if known { full } else { empty };
        Restored.settle(&store, RESTORE).await.unwrap();
        enqueue(RESTORE).await;
        post.answers.store(0, Ordering::SeqCst);
        let due = BACKUP.0 + MINUTE;
        // However often somebody looks, the time to try again stays where it was.
        for now in [RESTORE, At(RESTORE.0 + 9_000), At(due - 1)] {
            for (id, _) in sends {
                let sent = channels.deliver(&store, id, &|| now).await;
                match id {
                    "busy" => assert_eq!(sent, Err(Error::NotYet(due))),
                    _ => drop(sent.unwrap()),
                }
                assert_eq!(post.asked(id), 1, "{id} at {now:?}");
            }
            let state = async |id: &str| ledger.get(id).await.unwrap().unwrap().state;
            let refused = state("refused").await;
            assert!(matches!(refused, State::Failed { retry_ms: None, .. }));
            let busy = state("busy").await;
            assert!(matches!(busy, State::Failed { retry_ms: Some(at), .. } if at == due));
            assert!(matches!(state("lost").await, State::Uncertain { .. }));
            assert_eq!(state("sent").await, State::Delivered(receipt("sent")));
        }
        assert_eq!(
            ledger.claim("refused", At(u64::MAX)).await,
            Err(Error::Finished)
        );
        // The product hears of the two that are over, and of each once.
        let told = ledger.notices().await.unwrap();
        let keys: Vec<_> = told.iter().map(|notice| notice.key.as_str()).collect();
        assert_eq!(keys, ["refused#failed", "sent#confirmed"]);
        let busy = channels.deliver(&store, "busy", &|| At(due)).await.unwrap();
        assert_eq!(
            (busy.state, busy.attempts),
            (State::Delivered(receipt("busy")), 2)
        );
    }
}

/// The ledger has the refusal, and the program ended before the row had it.
#[tokio::test]
async fn a_refusal_that_only_the_ledger_has_is_no_unknown_outcome() {
    for retry_ms in [None, Some(MINUTE)] {
        let store = Rows::default();
        let (ledger, post, channels) = post(&store);
        let message = Outbound::text(place(), "Low tide at six");
        ledger.enqueue("a", &message, BACKUP).await.unwrap();
        ledger.claim("a", BACKUP).await.unwrap();
        let refused = Stage::Failed { retry_ms };
        store.outside.record("a", 1, refused).await.unwrap();
        ledger.recover(RESTORE).await.unwrap();
        let sent = channels.deliver(&store, "a", &|| RESTORE).await;
        let state = ledger.get("a").await.unwrap().unwrap().state;
        assert!(matches!(state, State::Failed { retry_ms: own, .. } if own == retry_ms));
        match retry_ms {
            None => assert_eq!(sent.unwrap().state, state),
            Some(at) => assert_eq!(sent, Err(Error::NotYet(at))),
        }
        assert_eq!(post.asked("a"), 0);
    }
}

#[tokio::test]
async fn a_ledger_that_cannot_be_read_sends_nothing_and_says_so() {
    let store = Rows::default();
    let (ledger, post, channels) = post(&store);
    let message = Outbound::text(place(), "Low tide at six");
    ledger.enqueue("a", &message, BACKUP).await.unwrap();
    store.outside.closed.store(true, Ordering::SeqCst);
    for _ in 0..2 {
        let sent = channels.deliver(&store, "a", &|| BACKUP).await;
        assert_eq!(sent, Err(Error::Ledger("unknown format".into())));
    }
    assert_eq!(post.count("a"), 0);
    // It waits as it was, and goes out once the ledger is there again.
    let waiting = ledger.get("a").await.unwrap().unwrap();
    assert_eq!((waiting.state, waiting.attempts), (State::Planned, 0));
    store.outside.closed.store(false, Ordering::SeqCst);
    channels.deliver(&store, "a", &|| BACKUP).await.unwrap();
    assert_eq!(post.count("a"), 1);
}

#[tokio::test]
async fn a_receipt_that_came_after_the_backup_corrects_an_end_in_it() {
    let store = Rows::default();
    let (ledger, post, channels) = post(&store);
    let message = Outbound::text(place(), "Low tide at six");
    post.answers.store(1, Ordering::SeqCst);
    for id in ["given up", "cancelled", "silent"] {
        ledger.enqueue(id, &message, BACKUP).await.unwrap();
        channels.deliver(&store, id, &|| BACKUP).await.unwrap();
    }
    ledger.give_up("given up", BACKUP).await.unwrap();
    ledger.give_up("silent", BACKUP).await.unwrap();
    ledger.accept_duplicate("cancelled", BACKUP).await.unwrap();
    ledger.cancel("cancelled", BACKUP).await.unwrap();
    for notice in ledger.notices().await.unwrap() {
        ledger.noted(&notice).await.unwrap();
    }
    let backup = store.rows.lock().unwrap().clone();
    for id in ["given up", "cancelled"] {
        let late = Sent::Delivered(receipt(id));
        ledger.settle(id, 1, late, BACKUP).await.unwrap();
    }

    *store.rows.lock().unwrap() = backup.clone();
    Restored.settle(&store, RESTORE).await.unwrap();
    let told = ledger.notices().await.unwrap();
    let keys: Vec<_> = told.iter().map(|notice| notice.key.as_str()).collect();
    assert_eq!(keys, ["cancelled#confirmed", "given up#confirmed"]);
    let silent = ledger.get("silent").await.unwrap().unwrap().state;
    assert!(matches!(silent, State::Failed { retry_ms: None, .. }));

    // Also without the settling, as soon as somebody wants to deliver it.
    *store.rows.lock().unwrap() = backup;
    let sent = channels
        .deliver(&store, "given up", &|| RESTORE)
        .await
        .unwrap();
    assert_eq!(sent.state, State::Delivered(receipt("given up")));
    assert_eq!(post.count("given up"), 1);
}
