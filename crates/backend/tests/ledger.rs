// SPDX-License-Identifier: AGPL-3.0-only
//! What holds for the delivery ledger whatever happens: references instead of
//! words, cancelling, and content that is not what was recorded.
use psys_backend::{
    Error,
    channel::{Channels, Outbound, Payload, Payloads, Place, Sends},
    delivery::{Deliveries, Delivery, Found, Receipt, Sent, State},
    store::{Change, Row, RowError, Store},
};
use psys_outlets::{BoxFuture, seat_test::block};
use psys_types::At;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
};

const NOW: At = At(1_000);

/// The contract of a store and nothing else. It outlives every restart.
#[derive(Default)]
struct Rows(Mutex<BTreeMap<String, Row>>);

impl Store for Rows {
    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<Row>, RowError>> {
        Box::pin(async move { Ok(self.0.lock().unwrap().get(key).cloned()) })
    }
    fn scan<'a>(&'a self, prefix: &'a str) -> BoxFuture<'a, Result<Vec<(String, Row)>, RowError>> {
        Box::pin(async move {
            let rows = self.0.lock().unwrap().clone().into_iter();
            Ok(rows.filter(|(key, _)| key.starts_with(prefix)).collect())
        })
    }
    fn commit(&self, changes: Vec<Change>) -> BoxFuture<'_, Result<(), RowError>> {
        Box::pin(async move {
            let mut rows = self.0.lock().unwrap();
            let now = |key: &str| rows.get(key).map_or(0, |row| row.version);
            if changes
                .iter()
                .any(|change| now(&change.key) != change.expect)
            {
                return Err(RowError::Conflict);
            }
            for change in changes {
                match change.body {
                    Some(body) => {
                        let version = change.expect + 1;
                        rows.insert(change.key, Row { version, body });
                    }
                    None => drop(rows.remove(&change.key)),
                }
            }
            Ok(())
        })
    }
    fn durable(&self) -> bool {
        true
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Line {
    Good,
    LosesReply,
    LosesMessage,
    Busy,
    Refuses,
    /// The program ends during the call, after the message arrived.
    Ends,
}

/// A messenger and the product's own store of words.
struct World {
    line: Mutex<Line>,
    can_look: Mutex<bool>,
    /// What people there see, by the ID of the delivery.
    arrived: Mutex<Vec<(String, String)>>,
    /// Someone wrote over these messages there.
    overwritten: Mutex<BTreeSet<String>>,
    words: Mutex<BTreeMap<String, String>>,
    /// What the product does while the messenger looks.
    meanwhile: Mutex<Option<fn(&World)>>,
}

impl World {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            line: Mutex::new(Line::Good),
            can_look: Mutex::new(true),
            arrived: Mutex::default(),
            overwritten: Mutex::default(),
            words: Mutex::default(),
            meanwhile: Mutex::default(),
        })
    }
    fn channels(self: &Arc<Self>) -> Channels {
        let mut channels = Channels::default();
        channels.add_sender(self.clone()).unwrap();
        channels.set_payloads(self.clone());
        channels
    }
    fn count(&self, id: &str) -> usize {
        let arrived = self.arrived.lock().unwrap();
        arrived.iter().filter(|(own, _)| own == id).count()
    }
    fn keep(&self, handle: &str, words: &str) {
        let mut all = self.words.lock().unwrap();
        all.insert(handle.into(), words.into());
    }
}

fn receipt(id: &str) -> Receipt {
    Receipt {
        message: format!("post-{id}"),
        at_ms: 5,
    }
}

impl Sends for World {
    fn name(&self) -> &str {
        "post"
    }
    fn send<'a>(&'a self, id: &'a str, message: &'a Outbound) -> BoxFuture<'a, Sent> {
        Box::pin(async move {
            assert!(!message.text.is_empty(), "a channel gets the words");
            let line = *self.line.lock().unwrap();
            if matches!(line, Line::Good | Line::LosesReply | Line::Ends) {
                let item = (id.to_owned(), message.text.clone());
                self.arrived.lock().unwrap().push(item);
            }
            let reason = "no answer".into();
            match line {
                Line::Good => Sent::Delivered(receipt(id)),
                Line::LosesReply | Line::LosesMessage => Sent::Unknown { reason },
                Line::Busy => Sent::Refused {
                    reason,
                    retry_after_ms: Some(0),
                },
                Line::Refuses => Sent::Refused {
                    reason,
                    retry_after_ms: None,
                },
                Line::Ends => std::future::pending().await,
            }
        })
    }
    fn look_up<'a>(&'a self, id: &'a str, _: &'a Outbound) -> BoxFuture<'a, Found> {
        Box::pin(async move {
            if let Some(happens) = *self.meanwhile.lock().unwrap() {
                happens(self);
            }
            if !*self.can_look.lock().unwrap() {
                Found::Unknown
            } else if self.count(id) == 0 {
                Found::Absent
            } else if self.overwritten.lock().unwrap().contains(id) {
                Found::Altered
            } else {
                Found::Delivered(receipt(id))
            }
        })
    }
}

impl Payloads for World {
    fn open<'a>(&'a self, handle: &'a str) -> BoxFuture<'a, Result<Option<String>, String>> {
        Box::pin(async move { Ok(self.words.lock().unwrap().get(handle).cloned()) })
    }
}

fn place() -> Place {
    Place {
        channel: "post".into(),
        room: "harbour".into(),
        topic: None,
    }
}

/// Poll once, then drop the future as the end of the program would.
fn once<T>(mut future: BoxFuture<'_, T>) -> Option<T> {
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    match future.as_mut().poll(&mut context) {
        std::task::Poll::Ready(done) => Some(done),
        std::task::Poll::Pending => None,
    }
}

/// The same numbers for the same seed on every machine (SplitMix64).
struct Random(u64);

impl Random {
    fn below(&mut self, end: u64) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut n = self.0;
        n = (n ^ (n >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        n = (n ^ (n >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        (n ^ (n >> 31)) % end
    }
    fn pick<T: Copy>(&mut self, of: &[T]) -> T {
        of[usize::try_from(self.below(of.len() as u64)).unwrap()]
    }
}

#[test]
fn no_order_of_events_sends_twice_or_after_a_cancel_or_changed_words() {
    let mut ends = BTreeMap::<&str, usize>::new();
    for seed in 0..3_000 {
        let mut random = Random(seed);
        let (store, world) = (Rows::default(), World::new());
        let (ledger, channels) = (Deliveries::new(&store), world.channels());
        // How often a person allowed a second copy, and what a dead delivery had sent.
        let mut allowed = BTreeMap::<&str, usize>::new();
        let mut dead = BTreeMap::<&str, usize>::new();
        let mut told = BTreeMap::<String, Result<Receipt, String>>::new();
        for _ in 0..60 {
            let id = random.pick(&["a", "b", "c"]);
            let secret = format!("the words of {id}");
            let refers = id != "a";
            let message = if refers {
                Outbound::referring(place(), Payload::of(id, &secret)).with_subject("Harbour")
            } else {
                Outbound::text(place(), &secret)
            };
            match random.below(18) {
                0 | 1 => {
                    if random.below(6) > 0 {
                        world.keep(id, &secret);
                    }
                    block(ledger.enqueue(id, &message, NOW)).unwrap();
                }
                2..=6 => {
                    let lines = [
                        Line::Good,
                        Line::LosesReply,
                        Line::LosesMessage,
                        Line::Busy,
                        Line::Refuses,
                        Line::Ends,
                    ];
                    *world.line.lock().unwrap() = random.pick(&lines);
                    let _ = once(Box::pin(channels.deliver(&store, id, &|| NOW)));
                }
                7 => drop(block(ledger.recover(NOW)).unwrap()),
                8 | 9 => {
                    let before = block(ledger.get(id)).unwrap().map(|own| own.state);
                    let done = block(ledger.cancel(id, NOW));
                    let expected = match before {
                        None => Err(Error::NoSuch),
                        Some(State::Dispatching) => Err(Error::InFlight),
                        Some(State::Uncertain { .. }) => Err(Error::CheckFirst),
                        Some(State::Planned | State::Cancelled) => Ok(State::Cancelled),
                        Some(State::Failed { retry_ms, .. }) if retry_ms.is_some() => {
                            Ok(State::Cancelled)
                        }
                        Some(_) => Err(Error::Finished),
                    };
                    assert_eq!(done.map(|own| own.state), expected, "seed {seed}");
                }
                10 => {
                    if block(ledger.accept_duplicate(id, NOW)).is_ok() {
                        *allowed.entry(id).or_default() += 1;
                    }
                }
                11 => drop(block(ledger.give_up(id, NOW))),
                12 => {
                    world.words.lock().unwrap().remove(id);
                }
                13 => world.keep(id, "someone changed this"),
                14 => {
                    world.overwritten.lock().unwrap().insert(id.into());
                    *world.can_look.lock().unwrap() = random.below(2) == 0;
                }
                15 | 16 => {
                    // A product that sends by itself, and may end before the result.
                    if let Ok(attempt) = block(ledger.claim(id, NOW)) {
                        let item = (id.to_owned(), secret.clone());
                        world.arrived.lock().unwrap().push(item);
                        if random.below(2) == 0 {
                            let sent = Sent::Delivered(receipt(id));
                            block(ledger.settle(id, attempt.number, sent, NOW)).unwrap();
                        }
                    }
                }
                _ => {
                    // A receipt that comes late, for an attempt that arrived.
                    let sent = world.count(id);
                    if sent > 0 && random.below(3) == 0 {
                        let late = Sent::Delivered(receipt(id));
                        block(ledger.settle(id, 1, late, NOW)).unwrap();
                    }
                }
            }
            for notice in block(ledger.notices()).unwrap() {
                let old = told.insert(notice.key.clone(), notice.end.clone());
                assert!(old.is_none_or(|old| old == notice.end), "seed {seed}");
                if random.below(2) == 0 {
                    block(ledger.noted(&notice)).unwrap();
                }
            }
            let open = block(ledger.open()).unwrap();
            let open: BTreeSet<_> = open.iter().map(|own| own.id.as_str()).collect();
            for id in ["a", "b", "c"] {
                let sent = world.count(id);
                let limit = 1 + allowed.get(id).copied().unwrap_or(0);
                assert!(sent <= limit, "seed {seed}: {id} arrived {sent} times");
                let Some(own) = block(ledger.get(id)).unwrap() else {
                    continue;
                };
                assert_eq!(own.message.is_some(), open.contains(id), "seed {seed}");
                let ended = matches!(own.state, State::Cancelled | State::Altered { .. });
                if ended || dead.contains_key(id) {
                    assert_eq!(*dead.entry(id).or_insert(sent), sent, "seed {seed}: {id}");
                }
                if matches!(own.state, State::Delivered(_)) {
                    assert!(sent > 0, "seed {seed}: a receipt without a message");
                }
            }
            for (id, words) in world.arrived.lock().unwrap().iter() {
                assert_eq!(*words, format!("the words of {id}"), "seed {seed}");
            }
            let saved = store.0.lock().unwrap();
            let leaks = saved.values().any(|row| {
                row.body.contains("the words of b") || row.body.contains("the words of c")
            });
            assert!(
                !leaks,
                "seed {seed}: the ledger holds words it only refers to"
            );
        }
        for id in ["a", "b", "c"] {
            let name = match block(ledger.get(id)).unwrap().map(|own| own.state) {
                Some(State::Delivered(_)) => "confirmed",
                Some(State::Cancelled) => "cancelled",
                Some(State::Altered { .. }) => "altered",
                Some(State::Failed { .. }) => "failed",
                _ => "open",
            };
            *ends.entry(name).or_default() += 1;
        }
    }
    // Every kind of end came up, so the rules above were really tried.
    for end in ["confirmed", "cancelled", "altered", "failed", "open"] {
        assert!(ends.get(end).is_some_and(|n| *n > 50), "{end}: {ends:?}");
    }
}

fn state(done: Result<Delivery, Error>) -> State {
    done.unwrap().state
}

#[test]
fn a_cancelled_delivery_leaves_no_words_and_keeps_its_id() {
    let (store, world) = (Rows::default(), World::new());
    let (ledger, channels) = (Deliveries::new(&store), world.channels());
    let message = Outbound::text(place(), "Low tide at six");
    block(ledger.enqueue("a", &message, NOW)).unwrap();
    for _ in 0..2 {
        assert_eq!(state(block(ledger.cancel("a", NOW))), State::Cancelled);
    }
    let left = store
        .0
        .lock()
        .unwrap()
        .values()
        .any(|row| row.body.contains("tide"));
    assert!(!left);
    assert_eq!(
        state(block(ledger.enqueue("a", &message, NOW))),
        State::Cancelled
    );
    assert_eq!(
        state(block(channels.deliver(&store, "a", &|| NOW))),
        State::Cancelled
    );
    assert_eq!(block(ledger.claim("a", NOW)), Err(Error::Finished));
    assert_eq!(world.count("a"), 0);
    let notices = block(ledger.notices()).unwrap();
    assert_eq!(notices.len(), 1);
    assert_eq!(
        (notices[0].key.as_str(), &notices[0].end),
        ("a#cancelled", &Err("cancelled".into()))
    );

    // A copy may still be under way from before. Its receipt is the truth.
    *world.line.lock().unwrap() = Line::LosesReply;
    block(ledger.enqueue("b", &message, NOW)).unwrap();
    block(channels.deliver(&store, "b", &|| NOW)).unwrap();
    assert_eq!(block(ledger.cancel("b", NOW)), Err(Error::CheckFirst));
    block(ledger.accept_duplicate("b", NOW)).unwrap();
    block(ledger.cancel("b", NOW)).unwrap();
    let late = Sent::Delivered(receipt("b"));
    let end = state(block(ledger.settle("b", 1, late, NOW)));
    assert_eq!(end, State::Delivered(receipt("b")));
    assert_eq!(world.count("b"), 1);
}

#[test]
fn other_content_under_the_id_ends_the_delivery_for_good() {
    let (store, world) = (Rows::default(), World::new());
    let (ledger, channels) = (Deliveries::new(&store), world.channels());
    let message = Outbound::text(place(), "Low tide at six");
    *world.line.lock().unwrap() = Line::LosesReply;
    block(ledger.enqueue("a", &message, NOW)).unwrap();
    block(channels.deliver(&store, "a", &|| NOW)).unwrap();
    world.overwritten.lock().unwrap().insert("a".into());
    *world.line.lock().unwrap() = Line::Good;
    let end = state(block(channels.deliver(&store, "a", &|| NOW)));
    assert!(matches!(end, State::Altered { .. }), "{end:?}");
    assert_eq!(state(block(channels.deliver(&store, "a", &|| NOW))), end);
    let late = Sent::Delivered(receipt("a"));
    assert_eq!(state(block(ledger.settle("a", 1, late, NOW))), end);
    assert_eq!(block(ledger.cancel("a", NOW)), Err(Error::Finished));
    assert_eq!(world.count("a"), 1);
    assert_eq!(block(ledger.notices()).unwrap()[0].key, "a#altered");
}

#[test]
fn the_ledger_can_refer_to_words_it_never_holds() {
    let (store, world) = (Rows::default(), World::new());
    let (ledger, channels) = (Deliveries::new(&store), world.channels());
    let words = "Rin asked about the pier";
    let message =
        Outbound::referring(place(), Payload::of("note-1", words)).with_subject("Harbour");
    for id in ["sent", "changed", "withdrawn"] {
        block(ledger.enqueue(id, &message, NOW)).unwrap();
        assert_eq!(block(ledger.enqueue(id, &message, NOW)).unwrap().id, id);
    }
    // Without its store of words a message waits.
    let mut bare = Channels::default();
    bare.add_sender(world.clone()).unwrap();
    assert!(matches!(
        block(bare.deliver(&store, "sent", &|| NOW)),
        Err(Error::Invalid(_))
    ));

    world.keep("note-1", words);
    let done = state(block(channels.deliver(&store, "sent", &|| NOW)));
    assert_eq!(done, State::Delivered(receipt("sent")));
    assert_eq!(world.arrived.lock().unwrap()[0].1, words);
    world.keep("note-1", "Rin asked about nothing");
    let done = state(block(channels.deliver(&store, "changed", &|| NOW)));
    assert!(matches!(done, State::Altered { .. }));
    world.words.lock().unwrap().clear();
    let done = state(block(channels.deliver(&store, "withdrawn", &|| NOW)));
    assert_eq!(done, State::Cancelled);
    assert_eq!(world.arrived.lock().unwrap().len(), 1);

    let both = Outbound {
        text: words.into(),
        ..message.clone()
    };
    let digest = Outbound::referring(
        place(),
        Payload {
            handle: "note-1".into(),
            sha256: "ABC".into(),
        },
    );
    let lines = Outbound::text(place(), "x").with_subject("Harbour\r\nBcc: all");
    for wrong in [both, digest, lines] {
        let refused = block(ledger.enqueue("wrong", &wrong, NOW));
        assert!(matches!(refused, Err(Error::Invalid(_))), "{refused:?}");
    }
}

#[test]
fn words_withdrawn_or_changed_during_a_look_up_are_not_sent_again() {
    let withdraw: fn(&World) = |world| world.words.lock().unwrap().clear();
    let change: fn(&World) = |world| world.keep("note-1", "Rin asked about nothing");
    for (happens, cancelled) in [(withdraw, true), (change, false)] {
        let (store, world) = (Rows::default(), World::new());
        let (ledger, channels) = (Deliveries::new(&store), world.channels());
        let words = "Rin asked about the pier";
        world.keep("note-1", words);
        let message = Outbound::referring(place(), Payload::of("note-1", words));
        block(ledger.enqueue("a", &message, NOW)).unwrap();
        *world.line.lock().unwrap() = Line::LosesMessage;
        let lost = state(block(channels.deliver(&store, "a", &|| NOW)));
        assert!(matches!(lost, State::Uncertain { .. }));
        *world.line.lock().unwrap() = Line::Good;
        *world.meanwhile.lock().unwrap() = Some(happens);
        let end = state(block(channels.deliver(&store, "a", &|| NOW)));
        assert_eq!(world.count("a"), 0);
        assert_eq!(end == State::Cancelled, cancelled);
        assert_eq!(matches!(end, State::Altered { .. }), !cancelled);
    }
}

#[test]
fn a_message_recorded_by_an_earlier_version_keeps_its_digest() {
    let store = Rows::default();
    let ledger = Deliveries::new(&store);
    let message = Outbound::text(place(), "Low tide at six");
    // As version 0.0.1-alpha.1 wrote it.
    let old = r#"{"id":"a","digest":"991f8ebe496a9a65eb54b3e7206b1b4df441f7152c0a4b78ac0d5fa2d9e8bb8e","message":{"place":{"channel":"post","room":"harbour","topic":null},"text":"Low tide at six","attachments":[],"reply_to":null,"silent":false},"state":"pending","attempts":0,"changed_ms":1000}"#;
    let row = |body: &str| Change {
        key: "delivery/item/a".into(),
        expect: 0,
        body: Some(body.into()),
    };
    block(store.commit(vec![row(old)])).unwrap();
    let same = block(ledger.enqueue("a", &message, NOW)).unwrap();
    assert_eq!(serde_json::to_string(&same).unwrap(), old);
}
