// SPDX-License-Identifier: AGPL-3.0-only
//! `look_back` in a live session of a core without Psyche Core: what the
//! provider has read stays byte for byte, and a withdrawal in the middle of a
//! run reaches the results, the calls and the events that repeated the words.
use psys_kit::look_back::delete::{self, Refresh};
use psys_kit::{hands, look_back};
use psys_outlets::{
    BoxFuture,
    model::{Answering, Model},
    store::StoreError,
    wire,
};
use psys_runtime::{EventKind, Events, How as Open, Icarus, Live, Parts, drive::seat::FileSeat};
use psys_session_journal::Sessions;
use psys_types::*;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::sync::Notify;

const SAID: &str = "Mind the step. The gate answers to periwinkle-nine after dusk. Good night.";

struct Reply(std::vec::IntoIter<Piece>);
impl Answering for Reply {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        Box::pin(async { self.0.next().map(Ok) })
    }
}

enum Turn {
    Say(&'static str),
    Look(Value),
    Delete(Value),
    /// Report that the request arrived, and look only once told to.
    Wait(Value),
}

struct Script {
    format: Format,
    turns: Mutex<VecDeque<Turn>>,
    sent: Mutex<Vec<Value>>,
    waiting: Notify,
    go: Notify,
    /// Whether the provider gives every call the same ID.
    same: AtomicBool,
}

impl Script {
    fn next(&self, turns: impl IntoIterator<Item = Turn>) {
        let mut waiting = self.turns.lock().unwrap();
        assert!(waiting.is_empty());
        waiting.extend(turns);
    }
    fn sent(&self) -> Vec<Value> {
        self.sent.lock().unwrap().clone()
    }
}

impl Model for Script {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        wire::wire(request, self.format, "harbor")
    }
    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async move {
            let body = serde_json::from_slice(&wire.bytes).unwrap();
            let count = {
                let mut sent = self.sent.lock().unwrap();
                sent.push(body);
                sent.len()
            };
            let turn = self.turns.lock().unwrap().pop_front();
            let mut turn = turn.expect("a request without a scripted answer");
            if let Turn::Wait(args) = turn {
                self.waiting.notify_one();
                self.go.notified().await;
                turn = Turn::Look(args);
            }
            let pieces = match turn {
                Turn::Say(text) => vec![Piece::Text(text.into()), Piece::End(Stop::Done)],
                Turn::Look(ref args) | Turn::Delete(ref args) => vec![
                    Piece::Block(Block::Call {
                        id: match self.same.load(Ordering::Relaxed) {
                            true => "look".into(),
                            false => format!("look-{count}"),
                        },
                        item_id: None,
                        tool: match turn {
                            Turn::Delete(_) => delete::DELETE_MESSAGES.into(),
                            _ => look_back::LOOK_BACK.into(),
                        },
                        args: Json(args.to_string()),
                    }),
                    Piece::End(Stop::Calls),
                ],
                Turn::Wait(_) => unreachable!(),
            };
            Ok(Box::new(Reply(pieces.into_iter())) as Box<dyn Answering>)
        })
    }
}

fn key() -> SessionKey {
    SessionKey {
        owner: Owner::new("harbor", "keeper", "captain").unwrap(),
        name: "watch".into(),
    }
}

async fn open(dir: &Path, format: Format, how: Open) -> (Live, Arc<Script>, Sessions) {
    open_with(dir, format, how, key(), None).await
}

/// `served` is the session that the tool was made for.
async fn open_with(
    dir: &Path,
    format: Format,
    how: Open,
    served: SessionKey,
    refresh: Option<Refresh>,
) -> (Live, Arc<Script>, Sessions) {
    let script = Arc::new(Script {
        format,
        turns: Mutex::default(),
        sent: Mutex::default(),
        waiting: Notify::new(),
        go: Notify::new(),
        same: AtomicBool::new(false),
    });
    let db = Sessions::at(dir.join("sessions"));
    let sessions = db.clone();
    let mut parts = Parts::new(script.clone(), hands::gate(), move |key| {
        match sessions.resume(key) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => sessions.create(key),
            other => other,
        }
        .map_err(|e| StoreError::Unsure(e.to_string()))
    });
    let look = look_back::alone(db.clone(), served.clone());
    parts.hands = Some(delete::wrap(look, db.clone(), served, refresh));
    parts.classify = hands::classify;
    parts.seat = Some(Arc::new(FileSeat::open(dir.join("seat")).unwrap()));
    let opening = Opening {
        affinity: key(),
        format,
        model: "captain".into(),
        effort: "low".into(),
        thinking: None,
        max_output: 128,
        lane: Lane("harbor".into()),
        fixed: "Keep the harbor.".into(),
        tail: String::new(),
        shape: None,
        parent: None,
        grant: ChildGrant {
            folder: dir.canonicalize().unwrap().to_str().unwrap().into(),
            tools: vec![look_back::LOOK_BACK.into(), delete::DELETE_MESSAGES.into()],
            limits: Limits {
                turns: 10,
                retries: 1,
                deaths: 2,
                all_deaths: 3,
                ms: 60_000,
            },
        },
        tools: vec![look_back::tool(), delete::tool()],
    };
    let live = Icarus::new(parts)
        .open(key(), opening, how, None)
        .await
        .unwrap();
    (live, script, db)
}

async fn within<T>(future: impl Future<Output = T>) -> T {
    let limit = Duration::from_secs(20);
    tokio::time::timeout(limit, future).await.expect("stalled")
}

async fn ended(events: &mut Events) {
    within(async {
        loop {
            match events.recv().await.unwrap().kind {
                EventKind::Ended { .. } => break,
                EventKind::Failure(cause) => panic!("{cause}"),
                _ => {}
            }
        }
    })
    .await;
}

async fn say(live: &Live, events: &mut Events, words: &str) -> u64 {
    let id = live.say(words, Delivery::Immediate).await.unwrap();
    ended(events).await;
    id.0
}

/// The parts of a request without the marks that move with its end.
fn parts(sent: &Value) -> (String, Vec<String>) {
    fn unmarked(value: &mut Value) {
        match value {
            Value::Object(map) => {
                map.remove("cache_control");
                map.values_mut().for_each(unmarked);
            }
            Value::Array(all) => all.iter_mut().for_each(unmarked),
            _ => {}
        }
    }
    let mut sent = sent.clone();
    unmarked(&mut sent);
    let mut messages = Vec::new();
    for name in ["messages", "input"] {
        if let Some(Value::Array(all)) = sent.as_object_mut().unwrap().remove(name) {
            messages = all.iter().map(Value::to_string).collect();
        }
    }
    (sent.to_string(), messages)
}

#[tokio::test]
async fn calls_only_append_to_what_the_provider_has_read() {
    for format in [Format::Messages, Format::Responses] {
        let dir = tempfile::tempdir().unwrap();
        let (live, script, db) = open(dir.path(), format, Open::Create).await;
        let mut events = live.events();
        script.next([Turn::Say("Noted.")]);
        say(&live, &mut events, SAID).await;
        live.shorten("They spoke of a gate.".into()).await.unwrap();
        script.next([
            Turn::Look(json!({"query":"PERIWINKLE"})),
            Turn::Look(json!({"seq":2,"offset":15,"limit":30})),
            Turn::Say("It was periwinkle."),
        ]);
        say(&live, &mut events, "Which word was it?").await;
        live.close().await.unwrap();
        let before = db.entries(&key()).unwrap().items;

        // A process that starts later sends the same bytes again.
        let (live, again, _) = open(dir.path(), format, Open::Resume).await;
        let mut events = live.events();
        again.next([Turn::Say("Yes.")]);
        say(&live, &mut events, "Sure?").await;
        live.close().await.unwrap();
        assert_eq!(db.entries(&key()).unwrap().items[..before.len()], before);

        let mut sent = script.sent().split_off(1);
        sent.extend(again.sent());
        assert_eq!(sent.len(), 4);
        assert!(!sent[0].to_string().contains("periwinkle"));
        assert!(sent[2].to_string().contains("The gate answers to per"));
        for pair in sent.windows(2) {
            let ((front, earlier), (next, later)) = (parts(&pair[0]), parts(&pair[1]));
            assert_eq!(front, next);
            assert!(later.len() > earlier.len() && later.starts_with(&earlier));
        }
    }
}

#[tokio::test]
async fn a_withdrawal_during_the_run_reaches_results_calls_and_events() {
    // The answer that comes after it can still search for a part of the words.
    let late = [json!({"seq":2}), json!({"query":"to periwinkle-n"})];
    for (format, late) in [
        (Format::Messages, &late[0]),
        (Format::Messages, &late[1]),
        (Format::Responses, &late[1]),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let (live, script, db) = open(dir.path(), format, Open::Create).await;
        let mut events = live.events();
        script.next([Turn::Say("Noted.")]);
        let said = say(&live, &mut events, SAID).await;
        live.shorten("They spoke of a gate.".into()).await.unwrap();
        // The middle of the sentence is in a result that the model reads now.
        script.next([
            Turn::Look(json!({"query":"periwinkle-n"})),
            Turn::Look(json!({"seq":said,"offset":34,"limit":17})),
            Turn::Wait(late.clone()),
            Turn::Say("Only the acknowledgement remains."),
            Turn::Say("I cannot say."),
        ]);
        let id = live.say("Which word was it?", Delivery::Immediate).await;
        id.unwrap();
        within(script.waiting.notified()).await;
        assert!(script.sent()[3].to_string().contains("periwinkle-n"));

        let entries = db.entries(&key()).unwrap();
        let source = psys_kit::forget::user_source(&key(), &entries, said).unwrap();
        within(live.forget(source)).await.unwrap();
        script.go.notify_one();
        ended(&mut events).await;
        let sent = script.sent();
        assert_eq!(sent.len(), 6);
        assert!(!format!("{:?}", &sent[4..]).contains("eriwinkle"));
        assert!(
            sent[5]
                .to_string()
                .contains("Only the acknowledgement remains.")
        );
        // A screen that connects now is told nothing of it either.
        let mut seen = live.events_after(0);
        let mut results = 0;
        loop {
            let event = within(seen.recv()).await.unwrap();
            assert!(!format!("{event:?}").contains("eriwinkle"), "{event:?}");
            match event.kind {
                EventKind::ToolOutput { .. } => results += 1,
                EventKind::Ended {
                    answer: Some(answer),
                    ..
                } if answer == "I cannot say." => break,
                _ => {}
            }
        }
        assert_eq!(results, 3);
        live.close().await.unwrap();

        let (live, again, _) = open(dir.path(), format, Open::Resume).await;
        let mut events = live.events();
        again.next([
            Turn::Look(json!({"query":"gate"})),
            Turn::Look(json!({"seq":said})),
            Turn::Say("Gone."),
        ]);
        say(&live, &mut events, "Look once more.").await;
        live.close().await.unwrap();
        assert!(!format!("{:?}", again.sent()).contains("eriwinkle"));
        for file in std::fs::read_dir(dir.path().join("sessions")).unwrap() {
            for file in std::fs::read_dir(file.unwrap().path()).unwrap() {
                let raw = std::fs::read(file.unwrap().path()).unwrap();
                assert!(!String::from_utf8_lossy(&raw).contains("eriwinkle"));
            }
        }
    }
}

#[tokio::test]
async fn a_tool_made_for_another_session_answers_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (live, script, db) = open(dir.path(), Format::Messages, Open::Create).await;
    let mut events = live.events();
    script.next([Turn::Say("Noted.")]);
    say(&live, &mut events, SAID).await;
    live.shorten("They spoke of a gate.".into()).await.unwrap();
    live.close().await.unwrap();
    let end = db.entries(&key()).unwrap().items.last().unwrap().seq;
    let served = db.fork(&key(), end, "copy").await.unwrap();

    let (live, script, _) =
        open_with(dir.path(), Format::Messages, Open::Resume, served, None).await;
    let mut events = live.events();
    script.next([
        Turn::Look(json!({"query":"answers to"})),
        Turn::Look(json!({"seq":2})),
        Turn::Say("Nothing."),
    ]);
    say(&live, &mut events, "Which word was it?").await;
    live.close().await.unwrap();
    let sent = script.sent();
    assert_eq!(sent.len(), 3);
    assert!(
        sent[2]
            .to_string()
            .contains("has no record to look back at")
    );
    assert!(!sent[2].to_string().contains("eriwinkle"));
}

#[tokio::test]
async fn a_withdrawal_leaves_a_later_result_with_the_same_call_id_in_the_events() {
    let dir = tempfile::tempdir().unwrap();
    let (live, script, db) = open(dir.path(), Format::Messages, Open::Create).await;
    script.same.store(true, Ordering::Relaxed);
    let mut events = live.events();
    script.next([Turn::Say("Noted.")]);
    let said = say(&live, &mut events, SAID).await;
    script.next([Turn::Say("Noted.")]);
    say(&live, &mut events, "The lamp is green.").await;
    live.shorten("They spoke of a gate.".into()).await.unwrap();
    script.next([
        Turn::Look(json!({"query":"periwinkle"})),
        Turn::Look(json!({"query":"lamp"})),
        Turn::Say("Found both."),
    ]);
    say(&live, &mut events, "Which were they?").await;
    let entries = db.entries(&key()).unwrap();
    let source = psys_kit::forget::user_source(&key(), &entries, said).unwrap();
    within(live.forget(source)).await.unwrap();

    let mut seen = live.events_after(0);
    let mut results = Vec::new();
    let mut calls = Vec::new();
    loop {
        match within(seen.recv()).await.unwrap().kind {
            EventKind::ToolOutput { text, .. } => results.push(text),
            EventKind::ToolStarted { call, .. } => calls.push(call.args),
            EventKind::Ended {
                answer: Some(answer),
                ..
            } if answer == "Found both." => break,
            _ => {}
        }
    }
    assert_eq!(results[0], psys_session_journal::WITHDRAWN);
    assert!(results[1].contains("The lamp is green."), "{results:?}");
    assert_eq!(calls[0], psys_session_journal::MASKED_ARGUMENTS);
    assert_eq!(calls[1], r#"{"query":"lamp"}"#);
    live.close().await.unwrap();
}

#[tokio::test]
async fn a_withdrawal_that_stopped_before_this_file_is_finished_before_the_next_search() {
    let dir = tempfile::tempdir().unwrap();
    let (live, script, db) = open(dir.path(), Format::Messages, Open::Create).await;
    let mut events = live.events();
    script.next([Turn::Say("Noted.")]);
    let said = say(&live, &mut events, SAID).await;
    live.shorten("They spoke of a gate.".into()).await.unwrap();
    live.close().await.unwrap();
    // A fork took it to the seat and ended there, so no journal says so.
    let entries = db.entries(&key()).unwrap();
    let source = psys_kit::forget::user_source(&key(), &entries, said).unwrap();
    let seat = FileSeat::open(dir.path().join("seat")).unwrap();
    seat.withdraw(&source.id).unwrap();
    drop(seat);

    let (live, script, _) = open(dir.path(), Format::Messages, Open::Resume).await;
    let mut events = live.events();
    script.next([
        Turn::Look(json!({"query":"gate"})),
        Turn::Look(json!({"seq":said})),
        Turn::Say("Gone."),
    ]);
    say(&live, &mut events, "Look again.").await;
    live.close().await.unwrap();
    assert!(!format!("{:?}", script.sent()).contains("eriwinkle"));
}

#[tokio::test]
async fn a_deletion_brings_the_search_index_along_before_it_reports_success() {
    for works in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        // What the index would still read from the journal when it is told.
        let left: Arc<Mutex<Vec<bool>>> = Arc::default();
        let refresh: Refresh = Arc::new({
            let (left, past) = (left.clone(), Sessions::at(dir.path().join("sessions")));
            move |lines| {
                // One line of the person, at the revision that outdates its text.
                assert_eq!(lines.len(), 1);
                assert_eq!(lines[0].revision, 2);
                let entries = past.entries(&key()).unwrap();
                let held = format!("{entries:?}").contains("eriwinkle");
                left.lock().unwrap().push(held);
                Box::pin(async move { works })
            }
        });
        let (live, script, db) = open_with(
            dir.path(),
            Format::Messages,
            Open::Create,
            key(),
            Some(refresh),
        )
        .await;
        let mut events = live.events();
        script.next([Turn::Say("Noted.")]);
        say(&live, &mut events, SAID).await;
        let items = db.entries(&key()).unwrap().items;
        let said = items
            .iter()
            .find(|item| matches!(&item.event, Entry::Words(words) if words.text == SAID));
        // Neither a search nor a deletion of nothing needs the index.
        script.next([
            Turn::Delete(json!({"find":"no such words"})),
            Turn::Delete(json!({"delete":[{"seq":999}]})),
            Turn::Delete(json!({"delete":[{"seq":said.unwrap().seq}]})),
            Turn::Say("Gone."),
        ]);
        say(&live, &mut events, "Drop what I said about the gate.").await;
        live.close().await.unwrap();
        assert_eq!(*left.lock().unwrap(), [false]);
        let last = script.sent().pop().unwrap().to_string();
        assert!(last.contains("Deleted the text"), "{last}");
        assert_eq!(last.contains("could not follow now"), !works, "{last}");
    }
}
