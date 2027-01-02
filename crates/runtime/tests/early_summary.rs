// SPDX-License-Identifier: AGPL-3.0-only
//! A summary prepared while the conversation goes on, against one it waits for.
#[path = "../../record/tests/support/cases.rs"]
mod cases;

use psys_outlets::{
    BoxFuture,
    model::{Answering, Model},
    store::StoreError,
};
use psys_permission::{Gate, Rules};
use psys_runtime::{
    EventKind, Events, How, Icarus, Live, Parts, SummaryModel,
    compact::{
        PREPARED,
        compare::{Probe, Record, record},
    },
    drive::seat::FileSeat,
};
use psys_session_journal::{FileStore, Session};
use psys_types::*;
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{sync::Semaphore, time::timeout};

const WAIT: Duration = Duration::from_secs(20);
/// Leaves 2,000 tokens before a cut and starts to prepare one at 1,500.
const WINDOW: u64 = 18_384;
const CODE: &str = "The gate code is heron-41.";
const PLACE: &str = "We meet at the quayside.";
const HANDOFF: &str = "Write only a concise handoff";

struct Deny;
impl Rules for Deny {
    fn may(&self, _: &SessionKey, _: &Call, _: bool) -> Option<bool> {
        Some(false)
    }
}

/// How one summary call ends.
#[derive(Clone, Copy)]
enum Ending {
    Words,
    Blank,
    Fail,
}

/// Meters every request by its bytes and serves the longest prefix that the
/// same model has seen. Answers only from what the request holds.
struct Meter {
    seen: Mutex<HashMap<String, Vec<Wire>>>,
    sent: Mutex<Vec<(String, String)>>,
    /// A summary call takes one permit before it answers.
    gate: Semaphore,
    delay: Duration,
    endings: Mutex<VecDeque<Ending>>,
    delete_on_reply: Mutex<Option<(Live, MessageId)>>,
    /// Serves nothing from a cache and forgets the place.
    cheap: &'static str,
}

struct Pieces(std::vec::IntoIter<Piece>);
impl Answering for Pieces {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        Box::pin(async { self.0.next().map(Ok) })
    }
}

fn last_words(body: &serde_json::Value) -> String {
    let content = &body["messages"].as_array().unwrap().last().unwrap()["content"];
    let last = content.as_array().unwrap().last().unwrap();
    last["text"].as_str().unwrap_or_default().to_owned()
}

impl Model for Meter {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        psys_outlets::wire::wire(request, Format::Messages, "stable")
    }

    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async move {
            let body: serde_json::Value = serde_json::from_slice(&wire.bytes).unwrap();
            let text = body.to_string();
            let model = body["model"].as_str().unwrap().to_owned();
            let asked = last_words(&body);
            self.sent
                .lock()
                .unwrap()
                .push((asked.clone(), text.clone()));
            let total = wire.plain.len() as u64 / 4;
            let read = {
                let mut seen = self.seen.lock().unwrap();
                let seen = seen.entry(model.clone()).or_default();
                let fronts = seen.iter().filter(|old| old.is_continued_by(wire));
                let read = fronts.map(|old| old.plain.len() as u64 / 4).max();
                seen.push(wire.clone());
                read.filter(|_| model != self.cheap).unwrap_or_default()
            };
            let answer = if asked.starts_with(HANDOFF) {
                tokio::time::sleep(self.delay).await;
                self.gate.acquire().await.unwrap().forget();
                let deletion = self.delete_on_reply.lock().unwrap().take();
                if let Some((live, id)) = deletion {
                    // Enqueue while the model is returning its last piece,
                    // after the writer has already checked the command queue.
                    tokio::select! {
                        biased;
                        _ = live.forget(source(id)) => panic!("unexpected immediate reply"),
                        _ = std::future::ready(()) => {}
                    }
                }
                let ending = self.endings.lock().unwrap().pop_front();
                match ending.unwrap_or(Ending::Words) {
                    Ending::Fail => return Err(ModelError::Later { after_ms: None }),
                    Ending::Blank => " ".into(),
                    Ending::Words => {
                        let place = model != self.cheap && text.contains(PLACE);
                        let mut kept = vec!["HANDOFF"];
                        kept.extend(text.contains(CODE).then_some(CODE));
                        kept.extend(place.then_some(PLACE));
                        kept.join(" ")
                    }
                }
            } else if asked.starts_with("Which code") && text.contains(CODE) {
                "heron-41".into()
            } else if asked.starts_with("Where") && text.contains(PLACE) {
                "At the quayside.".into()
            } else {
                "Noted.".to_owned()
            };
            let written = if model == self.cheap { 0 } else { total - read };
            let usage = Usage {
                input: Some(total - read - written),
                cache_read: Some(read),
                cache_write: Some(written),
                output: Some(answer.len() as u64),
                ..Default::default()
            };
            let pieces = vec![
                Piece::Usage(usage),
                Piece::Text(answer),
                Piece::End(Stop::Done),
            ];
            Ok(Box::new(Pieces(pieces.into_iter())) as Box<dyn Answering>)
        })
    }
}

fn key() -> SessionKey {
    SessionKey {
        owner: Owner::new("atlas", "reader", "guide").unwrap(),
        name: "talk".into(),
    }
}

fn opening(max_output: u32) -> Opening {
    Opening {
        affinity: key(),
        format: Format::Messages,
        model: "chat".into(),
        effort: "low".into(),
        thinking: None,
        max_output,
        lane: Lane("chat".into()),
        fixed: "Answer briefly.".into(),
        tail: String::new(),
        tools: vec![],
        shape: None,
        grant: ChildGrant {
            folder: "/work".into(),
            tools: vec![],
            limits: Limits {
                turns: 6,
                retries: 1,
                deaths: 1,
                all_deaths: 2,
                ms: 60_000,
            },
        },
        parent: None,
    }
}

struct Talk {
    dir: tempfile::TempDir,
    live: Live,
    model: Arc<Meter>,
    events: Events,
}

fn meter(delay: u64, permits: usize) -> Meter {
    Meter {
        seen: Mutex::default(),
        sent: Mutex::default(),
        gate: Semaphore::new(permits),
        delay: Duration::from_millis(delay),
        endings: Mutex::default(),
        delete_on_reply: Mutex::default(),
        cheap: "cheap",
    }
}

async fn open(model: Meter, max_output: u32, fill: impl FnOnce(&mut Parts)) -> Talk {
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(model);
    let path = dir.path().join("talk");
    let mut parts = Parts::new(model.clone(), Gate::new(Box::new(Deny)), move |_| {
        FileStore::open(&path).map_err(|e| StoreError::Unsure(e.to_string()))
    });
    parts.context_window = Some(WINDOW);
    parts.seat = Some(Arc::new(FileSeat::open(dir.path().join("seat")).unwrap()));
    fill(&mut parts);
    let live = Icarus::new(parts)
        .open(key(), opening(max_output), How::Create, None)
        .await
        .unwrap();
    let events = live.events();
    Talk {
        dir,
        live,
        model,
        events,
    }
}

/// Words that cost about this many tokens.
fn long(start: &str, tokens: usize) -> String {
    let rest = (tokens * 4).saturating_sub(start.len());
    format!("{start} {}", "filler ".repeat(rest / 7))
}

impl Talk {
    async fn say(&mut self, text: &str) -> (MessageId, String) {
        let id = self.live.say(text, Delivery::Immediate).await.unwrap();
        (id, self.answer().await)
    }

    async fn answer(&mut self) -> String {
        timeout(WAIT, async {
            loop {
                match self.events.recv().await.unwrap().kind {
                    EventKind::Ended { why, answer } => {
                        assert_eq!(why, "Answer");
                        return answer.unwrap();
                    }
                    EventKind::Failure(cause) => panic!("{cause}"),
                    _ => {}
                }
            }
        })
        .await
        .expect("the conversation waits")
    }

    async fn stopped(&mut self) {
        loop {
            let event = timeout(WAIT, self.events.recv()).await.unwrap();
            if let EventKind::Ended { why, .. } = event.unwrap().kind {
                return assert_eq!(why, "Stopped");
            }
        }
    }

    /// The call beside the conversation has ended and its receipt is saved.
    async fn beside(&mut self) {
        timeout(WAIT, async {
            loop {
                let event = self.events.recv().await.unwrap();
                if matches!(event.kind, EventKind::Used(r) if r.beside()) {
                    return;
                }
            }
        })
        .await
        .expect("no receipt")
    }

    /// A long start with both facts. The second answer starts a summary call.
    async fn begin(&mut self) -> MessageId {
        let (first, _) = self.say(&long(&format!("{CODE} {PLACE}"), 900)).await;
        self.say(&long("second", 750)).await;
        first
    }

    fn summary_calls(&self) -> usize {
        let sent = self.model.sent.lock().unwrap();
        sent.iter()
            .filter(|(asked, _)| asked.starts_with(HANDOFF))
            .count()
    }

    fn last_request(&self) -> String {
        self.model.sent.lock().unwrap().last().unwrap().1.clone()
    }

    /// Read a copy, because the conversation can still hold its journal.
    async fn items(&self) -> Vec<Item> {
        let copy = self.dir.path().join("copy");
        std::fs::copy(self.dir.path().join("talk"), &copy).unwrap();
        let store = FileStore::open(&copy).unwrap();
        let gate = Gate::new(Box::new(Deny));
        let session = Session::open(key(), RunId(1), &gate, store).await.unwrap();
        let items = session.items().unwrap().to_vec();
        drop(session);
        std::fs::remove_file(copy).unwrap();
        items
    }

    async fn cuts(&self) -> Vec<Shortened> {
        let cuts = self.items().await.into_iter();
        let cuts = cuts.filter_map(|item| match item.event {
            Entry::Shortened(cut) => Some(cut),
            _ => None,
        });
        cuts.collect()
    }

    /// No answer comes for a while.
    async fn waits(&mut self) {
        let soon = timeout(Duration::from_millis(300), self.answer()).await;
        assert!(soon.is_err(), "{soon:?}");
    }
}

fn source(id: MessageId) -> SourceRef {
    let owner = key().owner;
    let identity = serde_json::json!({
        "product": owner.product(), "person": owner.person(), "agent": owner.agent(),
        "name": key().name,
    });
    SourceRef {
        id: format!("line/{identity}/{}/0", id.0),
        revision: 1,
    }
}

#[tokio::test]
async fn the_conversation_goes_on_and_the_cut_keeps_every_later_word_in_order() {
    let mut talk = open(meter(0, 0), 64, |_| {}).await;
    talk.begin().await;
    // The summary cannot end yet, and still every message is answered. The
    // last one is past the limit where a cut is due.
    for words in ["third", "fourth"] {
        assert_eq!(talk.say(words).await.1, "Noted.");
    }
    assert_eq!(talk.say(&long("fifth", 350)).await.1, "Noted.");
    assert_eq!(talk.summary_calls(), 1);
    assert!(talk.cuts().await.is_empty());
    talk.model.gate.add_permits(1);
    talk.beside().await;
    assert_eq!(talk.say("Which code?").await.1, "heron-41");
    let request = talk.last_request();
    // What it read is gone, and everything else follows once, in its order.
    assert!(request.contains("HANDOFF"));
    let order = [
        "HANDOFF",
        "second ",
        "third",
        "fourth",
        "fifth ",
        "Which code?",
    ];
    let places: Vec<_> = order
        .iter()
        .map(|part| {
            assert_eq!(request.matches(part).count(), 1, "{part}");
            request.find(part).unwrap()
        })
        .collect();
    assert!(places.is_sorted(), "{places:?}");
    talk.live.close().await.unwrap();
    let cuts = talk.cuts().await;
    assert_eq!(cuts.len(), 1);
    assert_eq!(cuts[0].reason, PREPARED);
    assert_eq!(talk.summary_calls(), 1);
    let found = record(&talk.items().await, &[]);
    assert_eq!((found.prepared, found.discarded.calls), (1, 0));
}

#[tokio::test]
async fn a_withdrawal_at_any_time_keeps_the_prepared_summary_out() {
    // While the call runs, and after it has ended.
    for ended in [false, true] {
        // Words that the summary has read, and words that came later.
        for early in [true, false] {
            let mut talk = open(meter(0, 0), 64, |_| {}).await;
            let first = talk.begin().await;
            let (later, _) = talk.say("The spare code is otter-7.").await;
            if ended {
                talk.model.gate.add_permits(1);
                talk.beside().await;
            }
            let gone = if early { first } else { later };
            talk.live.forget(source(gone)).await.unwrap();
            // Whatever comes next may make its own summary.
            talk.model.gate.add_permits(9);
            talk.say(&long("fourth", 900)).await;
            talk.say(&long("fifth", 900)).await;
            let answer = talk.say("Which code?").await.1;
            assert_eq!(answer, if early { "Noted." } else { "heron-41" });
            talk.live.close().await.unwrap();
            let fact = if early { "heron-41" } else { "otter-7" };
            let sent = talk.model.sent.lock().unwrap().clone();
            let at = sent
                .iter()
                .position(|(asked, _)| asked.starts_with("fourth"));
            for (asked, request) in &sent[at.unwrap()..] {
                assert!(!request.contains(fact), "{ended} {early} {asked}");
            }
            let items = talk.items().await;
            let withdrawn = |i: &Item| matches!(i.event, Entry::Withdrawn { .. });
            let withdrawn = items.iter().position(withdrawn).unwrap();
            for cut in talk.cuts().await {
                assert!(!cut.summary.contains(fact), "{}", cut.summary);
                assert!(!cut.notes.iter().any(|note| note.text.contains(fact)));
            }
            // Its price stays in the record.
            let found = record(&items, &[]);
            assert!(found.cuts > 0);
            assert!(found.discarded.calls > 0, "{ended} {early}");
            assert!(found.discarded.output > 0 || !ended);
            // Nothing was cut before the withdrawal.
            assert!(
                !items[..withdrawn]
                    .iter()
                    .any(|i| matches!(i.event, Entry::Shortened(_)))
            );
        }
    }
}

#[tokio::test]
async fn a_stop_a_close_and_a_newer_cut_each_discard_it_with_its_receipt() {
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum By {
        Stop,
        Close,
        Words,
        Model,
    }
    for ended in [false, true] {
        for by in [By::Stop, By::Close, By::Words, By::Model] {
            let mut talk = open(meter(0, 0), 64, |_| {}).await;
            talk.begin().await;
            if ended {
                talk.model.gate.add_permits(1);
                talk.beside().await;
            }
            match by {
                By::Stop => {
                    timeout(WAIT, talk.live.stop()).await.unwrap().unwrap();
                }
                By::Close => {}
                By::Words => talk.live.shorten("My own words.".into()).await.unwrap(),
                By::Model => {
                    let model = "other".to_owned();
                    let change =
                        talk.live
                            .change_model(Format::Messages, model, "low".into(), None);
                    change.await.unwrap();
                }
            }
            if by != By::Close {
                talk.model.gate.add_permits(9);
                talk.say(&long("third", 400)).await;
            }
            timeout(WAIT, talk.live.close()).await.unwrap().unwrap();
            let context = format!("{by:?} {ended}");
            assert!(
                talk.cuts().await.iter().all(|cut| cut.reason != PREPARED),
                "{context}"
            );
            let items = talk.items().await;
            let beside = |i: &&Item| matches!(&i.event, Entry::Used(r) if r.beside());
            let first = items.iter().find(beside).expect(&context);
            let Entry::Used(receipt) = &first.event else {
                unreachable!()
            };
            assert_eq!(receipt.output.is_some(), ended, "{context}");
            assert!(record(&items, &[]).discarded.calls > 0, "{context}");
        }
    }
}

#[tokio::test]
async fn a_summary_the_person_asks_for_replaces_it_and_is_paid_for_once() {
    let mut talk = open(meter(0, 0), 64, |_| {}).await;
    talk.begin().await;
    talk.live.compact_next("the gate".into()).await.unwrap();
    let said = talk.live.say("Which code?", Delivery::Immediate).await;
    said.unwrap();
    // The one beside the conversation ends while the new one is made.
    talk.beside().await;
    talk.model.gate.add_permits(9);
    assert_eq!(talk.answer().await, "heron-41");
    talk.live.close().await.unwrap();
    let cuts = talk.cuts().await;
    assert_eq!((cuts.len(), talk.summary_calls()), (1, 2));
    assert_ne!(cuts[0].reason, PREPARED);
    let found = record(&talk.items().await, &[]);
    assert_eq!((found.summaries.calls, found.discarded.calls), (1, 1));
}

#[tokio::test]
async fn a_request_without_room_waits_for_the_summary_and_no_longer() {
    // 40,000 with 4,096 kept free and as much for an answer.
    let mut talk = open(meter(0, 0), 8_192, |parts| {
        parts.context_window = Some(40_000)
    })
    .await;
    talk.say(&long(CODE, 16_900)).await;
    talk.say(&long("second", 2_000)).await;
    let id = talk.live.say(long("third", 14_300), Delivery::Immediate);
    id.await.unwrap();
    // The answer cannot come before the summary.
    talk.waits().await;
    assert_eq!(talk.summary_calls(), 1);
    // A stop still ends it at once, and the next message starts over.
    timeout(WAIT, talk.live.stop()).await.unwrap().unwrap();
    talk.model.gate.add_permits(9);
    talk.stopped().await;
    assert_eq!(talk.say("Which code?").await.1, "heron-41");
    talk.live.close().await.unwrap();

    let mut talk = open(meter(0, 0), 8_192, |parts| {
        parts.context_window = Some(40_000)
    })
    .await;
    talk.say(&long(CODE, 16_900)).await;
    talk.say(&long("second", 2_000)).await;
    let id = talk.live.say(long("third", 14_300), Delivery::Immediate);
    id.await.unwrap();
    talk.waits().await;
    talk.model.gate.add_permits(1);
    assert_eq!(talk.answer().await, "Noted.");
    talk.live.close().await.unwrap();
    // The one summary was enough.
    assert_eq!(talk.summary_calls(), 1);
    assert_eq!(talk.cuts().await[0].reason, PREPARED);
}

#[tokio::test]
async fn failures_beside_the_conversation_never_reach_it_and_end_after_two() {
    for ending in [Ending::Fail, Ending::Blank] {
        let mut model = meter(0, 99);
        model.endings = Mutex::new([ending, ending].into());
        let mut talk = open(model, 64, |_| {}).await;
        talk.begin().await;
        talk.beside().await;
        talk.say("third").await;
        talk.beside().await;
        for words in ["fourth", "fifth"] {
            assert_eq!(talk.say(words).await.1, "Noted.");
        }
        assert_eq!(talk.summary_calls(), 2);
        // The cut that is due waits for a summary of its own.
        talk.say(&long("sixth", 400)).await;
        assert_eq!(talk.say("Which code?").await.1, "heron-41");
        talk.live.close().await.unwrap();
        assert_eq!(talk.summary_calls(), 3);
        assert_eq!(talk.cuts().await[0].reason, "context limit");
        assert_eq!(record(&talk.items().await, &[]).discarded.calls, 2);
    }
}

#[tokio::test]
async fn deleting_words_rebuilds_the_cut_on_the_summary_route_once() {
    let mut talk = open(meter(0, 99), 64, |parts| {
        parts.early_summary = false;
        parts.summary_model = Some(SummaryModel::new("rebuild".into(), parts.model.clone()));
    })
    .await;
    let (gone, _) = talk.say(PLACE).await;
    talk.say(CODE).await;
    talk.live.shorten("Stale directions".into()).await.unwrap();
    talk.live.forget(source(gone)).await.unwrap();
    assert_eq!(talk.say("Which code?").await.1, "heron-41");
    assert_eq!(talk.say("Where?").await.1, "Noted.");
    assert_eq!(talk.summary_calls(), 1);
    let items = talk.items().await;
    assert_eq!(record(&items, &[]).summaries.calls, 1);
    let progress = items
        .iter()
        .find_map(|i| match &i.event {
            Entry::RebuildProgress { summary, .. } => Some(summary),
            _ => None,
        })
        .unwrap();
    assert!(progress.contains(CODE));
    assert!(
        items
            .iter()
            .any(|i| matches!(&i.event, Entry::Used(r) if r.beside() && r.model == "rebuild"))
    );
    let sent = talk.model.sent.lock().unwrap().clone();
    for (_, prompt) in &sent[2..] {
        assert!(!prompt.contains("quayside") && !prompt.contains("Stale directions"));
        assert!(prompt.contains(CODE));
    }
    assert!(!sent[2].1.contains("Which code?"));
    talk.live.close().await.unwrap();
}

#[tokio::test]
async fn exact_words_chosen_by_the_host_stand_beside_a_summary_until_withdrawn() {
    for early in [true, false] {
        let mut talk = open(meter(0, 99), 64, |parts| {
            parts.early_summary = early;
            parts.excerpts = Some(Arc::new(|cut| {
                let note = |text: String, from| Note {
                    text,
                    from,
                    seen: Seen::ModelOnly,
                };
                let mut notes = vec![
                    note("without a source".into(), vec![]),
                    note(
                        "x".repeat(cut.chars + 1),
                        vec![(cut.source)(&cut.items[0], 0)],
                    ),
                ];
                for item in cut.items.iter().take_while(|item| item.seq <= cut.cut) {
                    if let Entry::Words(words) = &item.event
                        && words.text.contains(CODE)
                    {
                        let text = format!("They said: {CODE}");
                        notes.push(note(text, vec![(cut.source)(item, 0)]));
                    }
                }
                notes
            }));
        })
        .await;
        let first = talk.begin().await;
        if early {
            talk.beside().await;
        }
        talk.say(&long("third", 400)).await;
        talk.say("fourth").await;
        let request = talk.last_request();
        assert_eq!(request.matches("They said: ").count(), 1, "{early}");
        assert!(!request.contains("without a source") && !request.contains("xxx"));
        assert_eq!(talk.cuts().await.last().unwrap().notes.len(), 1);
        talk.live.forget(source(first)).await.unwrap();
        talk.say("fifth").await;
        assert!(!talk.last_request().contains("heron-41"));
        talk.live.close().await.unwrap();
    }
}

const PROBES: [Probe<'static>; 2] = [
    Probe {
        ask: "Which code?",
        expect: "heron-41",
    },
    Probe {
        ask: "Where?",
        expect: "quayside",
    },
];

/// The same conversation, whatever the arrangement.
async fn play(delay: u64, fill: impl FnOnce(&mut Parts)) -> (Record, Vec<Shortened>) {
    let mut early = false;
    let mut talk = open(meter(delay, 99), 64, |parts| {
        fill(parts);
        early = parts.early_summary;
    })
    .await;
    talk.begin().await;
    talk.say("third").await;
    if early {
        talk.beside().await;
    }
    talk.say(&long("fourth", 400)).await;
    for probe in PROBES {
        talk.say(probe.ask).await;
    }
    talk.live.close().await.unwrap();
    (record(&talk.items().await, &PROBES), talk.cuts().await)
}

/// H-K4. A provider that needs one second for a summary.
#[tokio::test]
async fn preparing_a_summary_removes_the_wait_and_costs_no_more() {
    const DELAY: u64 = 1_000;
    let (waited, _) = play(DELAY, |parts| parts.early_summary = false).await;
    let (early, _) = play(DELAY, |_| {}).await;
    println!("waited {}\nearly  {}", waited.json(), early.json());
    assert_eq!((waited.cuts, waited.prepared), (1, 0));
    assert_eq!((early.cuts, early.prepared), (1, 1));
    // The wait is the whole call in one case and none of it in the other.
    assert!(waited.stall_ms >= DELAY, "{waited:?}");
    assert_eq!((waited.unmeasured, early.unmeasured), (0, 0));
    assert!(early.stall_ms < waited.stall_ms / 2, "{early:?}");
    // Nothing was thrown away, and each summary read the cached prefix.
    for found in [&waited, &early] {
        assert_eq!(found.discarded.calls, 0);
        assert_eq!(found.summaries.calls, 1);
        assert!(found.summaries.read > 0);
        assert_eq!((found.right, found.asked), (2, 2));
        assert_eq!(found.read_after.len(), 1);
        assert_eq!(found.chat.unreported + found.summaries.unreported, 0);
    }
    // Both lose the same cache at the cut: only what stands before the summary.
    assert_eq!(early.read_after, waited.read_after);
    assert_eq!(early.chat.calls, waited.chat.calls);

    // A withdrawal makes the early one pay twice. The record shows the price.
    let mut talk = open(meter(0, 99), 64, |_| {}).await;
    talk.begin().await;
    talk.beside().await;
    let (third, _) = talk.say("third").await;
    talk.live.forget(source(third)).await.unwrap();
    talk.say(&long("fourth", 400)).await;
    talk.live.close().await.unwrap();
    let lost = record(&talk.items().await, &[]).discarded;
    assert_eq!(lost.calls, 1);
    assert!(
        lost.read + lost.written > 1_500 && lost.output > 0,
        "{lost:?}"
    );
}

/// B2. The model of the conversation with its cache, and a cheap one without.
#[tokio::test]
async fn the_record_shows_cache_output_and_quality_of_two_summary_models_together() {
    let (same, kept) = play(0, |parts| parts.early_summary = false).await;
    let (cheap, lost) = play(0, |parts| {
        parts.early_summary = false;
        let model = parts.model.clone();
        parts.summary_model = Some(SummaryModel::new("cheap".into(), model));
    })
    .await;
    println!("same  {}\ncheap {}", same.json(), cheap.json());
    // Reading the cached prefix is most of what the first one takes in.
    assert!(same.summaries.read > same.summaries.written + same.summaries.plain);
    assert_eq!((cheap.summaries.read, cheap.summaries.written), (0, 0));
    assert!(cheap.summaries.plain > same.summaries.plain);
    assert!(same.summaries.output > cheap.summaries.output);
    // The cheaper text is no bargain if the person has to say it again.
    assert_eq!((same.right, same.asked), (2, 2));
    assert_eq!((cheap.right, cheap.asked), (1, 2));
    assert!(kept[0].summary.contains(PLACE) && !lost[0].summary.contains(PLACE));
    let line = cheap.json();
    assert_eq!((&line["right"], &line["asked"]), (&1.into(), &2.into()));
    assert_eq!(line["summaries"]["read"], 0);
}

/// Scores what mentions the word `gate` highest.
#[derive(Default)]
struct Scorer {
    silent: bool,
    /// Never comes to an end.
    stuck: bool,
    asked: Mutex<Vec<psys_outlets::RelevanceRequest>>,
}

impl psys_outlets::Relevance for Scorer {
    fn name(&self) -> &str {
        "scripted"
    }

    fn score<'a>(
        &'a self,
        request: &'a psys_outlets::RelevanceRequest,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Option<Vec<f32>>> {
        self.asked.lock().unwrap().push(request.clone());
        let score = |text: &String| if text.contains("gate") { 1.0 } else { 0.0 };
        let scores = request.items.iter().map(score).collect();
        Box::pin(async move {
            if self.stuck {
                std::future::pending::<()>().await;
            }
            (!self.silent).then_some(scores)
        })
    }
}

#[tokio::test]
async fn scored_turns_stand_beside_a_summary_word_for_word_until_withdrawn() {
    const SAID: &str = "They said: the gate code is heron-41, and the gate is green.";
    for early in [true, false] {
        let scorer = Arc::new(Scorer::default());
        let mut talk = open(meter(0, 99), 64, |parts| {
            parts.early_summary = early;
            parts.relevance = Some(scorer.clone());
        })
        .await;
        let (first, _) = talk.say(SAID).await;
        talk.say(&long("Begin.", 900)).await;
        talk.say(&long("second", 700)).await;
        if early {
            talk.beside().await;
        }
        talk.say(&long("third", 400)).await;
        talk.say("fourth").await;
        let request = talk.last_request();
        assert_eq!(request.matches(SAID).count(), 1, "{early} {request}");
        let cuts = talk.cuts().await;
        let notes = &cuts.last().unwrap().notes;
        assert!(notes.iter().all(|note| !note.from.is_empty()));
        assert!(notes[0].text.ends_with(SAID) && notes[0].from == [source(first)]);
        let size: usize = notes.iter().map(|note| note.text.chars().count()).sum();
        assert!(size <= WINDOW as usize / 8 / 4);
        // One question for each cut, however often its call is repeated.
        assert_eq!(scorer.asked.lock().unwrap().len(), cuts.len());

        talk.live.forget(source(first)).await.unwrap();
        talk.say("fifth").await;
        let request = talk.last_request();
        assert!(!request.contains("green"));
        let left = format!("{:?}", talk.items().await);
        assert!(!left.contains("green"));
        for note in talk.cuts().await.iter().flat_map(|cut| &cut.notes) {
            assert!(note.text.is_empty() || !note.from.contains(&source(first)));
        }
        talk.live.close().await.unwrap();
    }
}

#[tokio::test]
async fn a_scorer_without_an_answer_leaves_the_usual_summary() {
    let cuts = async |scorer: Option<Arc<Scorer>>| {
        let mut talk = open(meter(0, 99), 64, |parts| {
            parts.relevance = scorer.map(|scorer| scorer as _);
        })
        .await;
        talk.begin().await;
        talk.beside().await;
        talk.say(&long("third", 400)).await;
        assert_eq!(talk.say("Which code?").await.1, "heron-41");
        talk.live.close().await.unwrap();
        talk.cuts().await
    };
    let silent = Arc::new(Scorer {
        silent: true,
        ..Scorer::default()
    });
    let usual = cuts(None).await;
    assert_eq!(usual, cuts(Some(silent.clone())).await);
    assert!(!usual.is_empty() && usual.iter().all(|cut| cut.notes.is_empty()));
    assert!(!silent.asked.lock().unwrap().is_empty());
}

/// An answer can repeat withdrawn words in its own way, which nobody can find.
#[tokio::test]
async fn nothing_goes_to_the_scorer_after_a_withdrawal() {
    for early in [true, false] {
        let scorer = Arc::new(Scorer::default());
        let mut talk = open(meter(0, 99), 64, |parts| {
            parts.early_summary = early;
            parts.relevance = Some(scorer.clone());
        })
        .await;
        let (first, _) = talk.say("The gate code is a secret between us.").await;
        talk.live.forget(source(first)).await.unwrap();
        talk.begin().await;
        if early {
            talk.beside().await;
        }
        talk.say(&long("third", 400)).await;
        talk.say("fourth").await;
        let cuts = talk.cuts().await;
        assert!(!cuts.is_empty() && cuts.iter().all(|cut| cut.notes.is_empty()));
        assert!(scorer.asked.lock().unwrap().is_empty(), "{early}");
        talk.live.close().await.unwrap();
    }
}

#[tokio::test]
async fn a_stop_while_scores_are_awaited_keeps_the_receipt_of_the_summary() {
    let scorer = Arc::new(Scorer {
        stuck: true,
        ..Scorer::default()
    });
    let mut talk = open(meter(0, 99), 64, |parts| {
        parts.early_summary = false;
        parts.relevance = Some(scorer.clone());
    })
    .await;
    talk.begin().await;
    let third = long("third", 400);
    talk.live.say(&third, Delivery::Immediate).await.unwrap();
    timeout(WAIT, async {
        while talk.summary_calls() == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    // The summary has ended, and only the scores are missing.
    talk.waits().await;
    timeout(Duration::from_secs(2), talk.live.stop())
        .await
        .unwrap()
        .unwrap();
    talk.live.close().await.unwrap();
    assert!(talk.cuts().await.is_empty());
    let items = talk.items().await;
    let paid = items.iter().filter(|i| matches!(i.event, Entry::Used(_)));
    assert_eq!(paid.count(), talk.model.sent.lock().unwrap().len());
}

/// The live driver, with a summary call that ends at any moment. The other
/// tests hold it at chosen places.
#[test]
fn any_order_of_words_withdrawals_and_summaries_keeps_what_stands_and_nothing_else() {
    let run = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let prepared = std::cell::Cell::new(0);
    cases::check(24, |from| {
        run.block_on(async {
            let mut talk = open(meter(from.pick(12) as u64, 999), 64, |_| {}).await;
            // The marker of each message, its ID and whether it stands.
            let mut said: Vec<(String, MessageId, bool)> = vec![];
            for n in 0..5 + from.pick(8) {
                if from.pick(4) == 0 && !said.is_empty() {
                    let gone = from.pick(said.len());
                    let (_, id, stands) = &mut said[gone];
                    if std::mem::take(stands) {
                        talk.live.forget(source(*id)).await.unwrap();
                    }
                }
                // The first one holds a fact that the summary repeats.
                let marker = if n == 0 {
                    CODE.into()
                } else {
                    format!("mark-{n};")
                };
                let size = [20, 350, 750][from.pick(3)];
                let (id, _) = talk.say(&long(&marker, size)).await;
                said.push((marker.clone(), id, true));
                // The call for a summary can come after it, and reads less.
                let sent = talk.model.sent.lock().unwrap().clone();
                let request = sent.iter().rfind(|(asked, _)| asked.starts_with(&marker));
                let request = &request.expect("no request with the newest message").1;
                let mut last = 0;
                for (marker, _, stands) in &said {
                    let found: Vec<_> = request.match_indices(marker.as_str()).collect();
                    if !stands {
                        assert_eq!(found, [], "{marker} came back");
                    }
                    // A cut leaves out the earliest messages and no others. The
                    // fact can be in the summary, so it says nothing of the rest.
                    if marker == CODE {
                        continue;
                    }
                    if let Some((at, _)) = found.last() {
                        assert!(last <= *at, "{marker} is out of order");
                        last = *at;
                    } else {
                        assert!(!stands || last == 0, "{marker} is lost");
                    }
                }
            }
            talk.live.close().await.unwrap();
            for cut in talk.cuts().await {
                prepared.set(prepared.get() + usize::from(cut.reason == PREPARED));
                for (marker, _, stands) in &said {
                    let notes = cut.notes.iter().map(|note| &note.text);
                    let kept = notes
                        .chain([&cut.summary])
                        .any(|text| text.contains(marker));
                    assert!(*stands || !kept, "{marker} stays in a summary");
                }
            }
        });
    });
    assert!(prepared.get() > 0);
}
async fn wait_for_piece(talk: &Talk, count: usize) {
    timeout(WAIT, async {
        while talk.summary_calls() < count {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("no rebuild request");
}

#[tokio::test]
async fn another_deletion_cancels_the_waiting_piece_before_the_next_send() {
    let mut talk = open(meter(0, 0), 64, |parts| parts.early_summary = false).await;
    let (first, _) = talk.say(PLACE).await;
    let (second, _) = talk.say(CODE).await;
    talk.live.shorten("Stale directions".into()).await.unwrap();
    talk.live.forget(source(first)).await.unwrap();
    talk.live
        .say("Which code?", Delivery::Immediate)
        .await
        .unwrap();
    wait_for_piece(&talk, 1).await;
    assert!(talk.last_request().contains(CODE));
    // Fill every ordinary queue slot while the model holds the request.
    for _ in 0..64 {
        tokio::select! {
            biased;
            _ = talk.live.compact_next(String::new()) => panic!("unexpected command reply"),
            _ = std::future::ready(()) => {}
        }
    }
    timeout(Duration::from_secs(2), talk.live.forget(source(second)))
        .await
        .expect("forget waited for the model")
        .unwrap();
    talk.model.gate.add_permits(2);
    assert_eq!(talk.answer().await, "Noted.");
    assert_eq!(talk.summary_calls(), 2);
    for (_, prompt) in &talk.model.sent.lock().unwrap()[3..] {
        assert!(!prompt.contains(CODE) && !prompt.contains(PLACE));
    }
    talk.live.close().await.unwrap();
}

#[tokio::test]
async fn a_new_summary_model_starts_at_the_first_piece_after_a_stop() {
    let mut talk = open(meter(0, 1), 64, |parts| {
        parts.early_summary = false;
        parts.context_window = None;
        let mut model = SummaryModel::new("first".into(), parts.model.clone());
        model.window = Some(16);
        parts.summary_model = Some(model);
    })
    .await;
    talk.say(CODE).await;
    let (gone, _) = talk.say(PLACE).await;
    talk.live.shorten("Stale directions".into()).await.unwrap();
    talk.live.forget(source(gone)).await.unwrap();
    talk.live
        .say("Continue", Delivery::Immediate)
        .await
        .unwrap();
    wait_for_piece(&talk, 2).await;
    talk.live.stop().await.unwrap();
    talk.stopped().await;
    talk.live.close().await.unwrap();
    let path = talk.dir.path().join("talk");
    let mut parts = Parts::new(talk.model.clone(), Gate::new(Box::new(Deny)), move |_| {
        FileStore::open(&path).map_err(|e| StoreError::Unsure(e.to_string()))
    });
    parts.seat = Some(Arc::new(
        FileSeat::open(talk.dir.path().join("seat")).unwrap(),
    ));
    parts.summary_model = Some(SummaryModel::new("second".into(), parts.model.clone()));
    parts.early_summary = false;
    talk.live = Icarus::new(parts)
        .open(key(), opening(64), How::Resume, None)
        .await
        .unwrap();
    talk.events = talk.live.events();
    let before = talk.model.sent.lock().unwrap().len();
    talk.model.gate.add_permits(4);
    talk.say("Which code?").await;
    let first = talk.model.sent.lock().unwrap()[before].1.clone();
    assert!(
        first.contains(CODE) && !first.contains("HANDOFF"),
        "{first}"
    );
    talk.live.close().await.unwrap();
}

#[tokio::test]
async fn a_deletion_queued_with_the_final_piece_precedes_the_next_chat() {
    let mut talk = open(meter(0, 4), 64, |parts| parts.early_summary = false).await;
    let (first, _) = talk.say(PLACE).await;
    let (second, _) = talk.say(CODE).await;
    talk.live.shorten("Stale directions".into()).await.unwrap();
    talk.live.forget(source(first)).await.unwrap();
    *talk.model.delete_on_reply.lock().unwrap() = Some((talk.live.clone(), second));
    assert_eq!(talk.say("Which code?").await.1, "Noted.");
    assert_eq!(talk.summary_calls(), 2);
    for (_, prompt) in &talk.model.sent.lock().unwrap()[3..] {
        assert!(!prompt.contains(CODE) && !prompt.contains(PLACE));
    }
    talk.live.close().await.unwrap();
}
