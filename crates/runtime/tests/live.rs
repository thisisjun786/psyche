// SPDX-License-Identifier: AGPL-3.0-only
#[path = "live/clock.rs"]
mod clock;
mod common;
#[path = "live/compact_excerpt.rs"]
mod compact_excerpt;
#[path = "live/compact_small.rs"]
mod compact_small;
#[path = "live/deferred.rs"]
mod deferred;
#[path = "live/instructions.rs"]
mod instructions;
#[path = "live/interactive.rs"]
mod interactive;
#[path = "live/interrupt.rs"]
mod interrupt;
#[path = "common/paused.rs"]
mod paused;
#[path = "live/rebuild_excerpt.rs"]
mod rebuild_excerpt;
#[path = "live/stop.rs"]
mod stop;

use psys_outlets::commit::RecordReader;
use psys_outlets::{
    BoxFuture,
    model::{Answering, Diagnostic, Model},
    store::StoreError,
};
use psys_permission::{Gate, Rules};
use psys_runtime::{
    Error, Event, EventKind, Events, How, Icarus, Live, Parts, Status, Stopped,
    drive::seat::FileSeat,
};
use psys_session_journal::FileStore;
use psys_types::*;
use std::sync::{Arc, Mutex};
use tokio::sync::Notify;
use tokio::time::{Duration, timeout};

struct Deny;
impl Rules for Deny {
    fn may(&self, _: &SessionKey, _: &Call, _: bool) -> Option<bool> {
        Some(false)
    }
}

type Responses = fn(usize) -> Vec<Result<Piece, ModelError>>;

#[derive(Default)]
struct Script {
    format: Option<Format>,
    reader: Arc<Notify>,
    dropped: Option<interrupt::DropTime>,
    wait_for_end: bool,
    sent: Mutex<Vec<Wire>>,
    responses: Option<Responses>,
    /// The fixed text this model knows for its errors.
    known: Option<Diagnostic>,
}

struct Pieces {
    reader: Option<Arc<Notify>>,
    dropped: Option<interrupt::DropTime>,
    wait_for_end: bool,
    pieces: std::vec::IntoIter<Result<Piece, ModelError>>,
}

impl Answering for Pieces {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        Box::pin(async move {
            // The reader must see each delta before the model can finish.
            if let Some(reader) = &self.reader
                && (!self.wait_for_end || matches!(self.pieces.as_slice(), [Ok(Piece::End(_))]))
            {
                reader.notified().await;
            }
            self.pieces.next()
        })
    }
}

impl Model for Script {
    fn wire_after(&self, request: &Request, prior: Option<&Receipt>) -> Result<Wire, ModelError> {
        match self.format {
            Some(format) => psys_outlets::wire::wire_after(request, format, "stable", prior),
            None => self.wire(request),
        }
    }
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        if let Some(format) = self.format {
            return psys_outlets::wire::wire(request, format, "stable");
        }
        common::render(request)
    }

    fn diagnostic(&self, _: &ModelError) -> Option<Diagnostic> {
        self.known
    }

    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async move {
            let turn = {
                let mut sent = self.sent.lock().unwrap();
                sent.push(wire.clone());
                sent.len()
            };
            let pieces = self.responses.unwrap_or(reply)(turn);
            Ok(Box::new(Pieces {
                reader: (self.responses.is_none() || self.wait_for_end)
                    .then(|| self.reader.clone()),
                wait_for_end: self.wait_for_end,
                dropped: self.dropped.clone(),
                pieces: pieces.into_iter(),
            }) as Box<dyn Answering>)
        })
    }
}

fn reply(turn: usize) -> Vec<Result<Piece, ModelError>> {
    vec![
        Ok(Piece::Text("reply ".into())),
        Ok(Piece::Text(turn.to_string())),
        Ok(Piece::End(Stop::Done)),
    ]
}

fn automatic(responses: Responses) -> Arc<Script> {
    Arc::new(Script {
        responses: Some(responses),
        ..Script::default()
    })
}

async fn two_requests(format: Format, restart: bool) -> (Vec<Wire>, Vec<Receipt>) {
    second_run(format, restart, Delivery::Immediate).await
}

#[tokio::test]
async fn a_follow_up_after_end_opens_the_next_run() {
    for format in [Format::Responses, Format::Messages] {
        for restart in [false, true] {
            let (sent, _) = second_run(format, restart, Delivery::FollowUp).await;
            assert_eq!(sent.len(), 2);
            assert!(sent[0].is_continued_by(&sent[1]));
            let text = std::str::from_utf8(&sent[1].plain).unwrap();
            assert_eq!(text.matches("continue").count(), 1);
        }
    }
}

async fn second_run(
    format: Format,
    restart: bool,
    delivery: Delivery,
) -> (Vec<Wire>, Vec<Receipt>) {
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(Script {
        format: Some(format),
        responses: Some(|_| {
            vec![
                Ok(Piece::Usage(Usage {
                    input: Some(4096),
                    cache_read: Some(0),
                    cache_write: Some(0),
                    ..Usage::default()
                })),
                Ok(Piece::Text("answer".into())),
                Ok(Piece::End(Stop::Done)),
            ]
        }),
        ..Script::default()
    });
    let mut settings = opening();
    settings.format = format;
    let mut live = runtime(&dir, model.clone())
        .open(key(), settings.clone(), How::Create, None)
        .await
        .unwrap();
    let mut receipts = Vec::new();
    let mut events = live.events();
    for words in ["start", "continue"] {
        if restart && words == "continue" {
            live.close().await.unwrap();
            live = runtime(&dir, model.clone())
                .open(key(), settings.clone(), How::Resume, None)
                .await
                .unwrap();
            events = live.events();
        }
        let mode = if words == "start" {
            Delivery::Immediate
        } else {
            delivery
        };
        live.say(words, mode).await.unwrap();
        for event in through_end(&mut events).await {
            if let EventKind::Used(r) = event.kind {
                receipts.push(*r);
            }
        }
    }
    live.close().await.unwrap();
    let sent = model.sent.lock().unwrap().clone();
    (sent, receipts)
}

#[tokio::test]
async fn restart_preserves_previous_mark_and_real_miss() {
    for format in [Format::Responses, Format::Messages] {
        let (continuous, baseline) = two_requests(format, false).await;
        let (reopened, receipts) = two_requests(format, true).await;
        assert_eq!(reopened.len(), 2);
        assert_eq!(reopened, continuous);
        assert!(reopened[0].is_continued_by(&reopened[1]));
        for pair in [&baseline, &receipts] {
            assert_eq!(pair.len(), 2);
            assert_eq!(pair[0].miss_reason.as_deref(), Some("first"));
            assert_eq!(pair[1].miss_reason.as_deref(), Some("unknown"));
        }
        if format == Format::Messages {
            assert_eq!(reopened[1].marks.len(), reopened[0].marks.len() + 1);
        } else {
            assert!(reopened[1].marks.is_empty());
        }
    }
}

async fn through_end(events: &mut Events) -> Vec<Event> {
    timeout(Duration::from_secs(5), async {
        let mut seen = Vec::new();
        loop {
            let event = events.recv().await.expect("stream closed before Ended");
            let ended = matches!(event.kind, EventKind::Ended { .. });
            if matches!(event.kind, EventKind::Text(_)) {
                assert_eq!(event.seq, None);
            } else {
                seen.push(event);
            }
            if ended {
                return seen;
            }
        }
    })
    .await
    .expect("no Ended event")
}

fn parts(dir: &tempfile::TempDir, model: Arc<Script>) -> Parts {
    parts_with_store(dir, model, std::convert::identity)
}

fn parts_with_store<S: psys_outlets::Store + 'static>(
    dir: &tempfile::TempDir,
    model: Arc<Script>,
    wrap: fn(FileStore) -> S,
) -> Parts {
    let folder = dir.path().to_owned();
    let store = move |key: &SessionKey| {
        FileStore::open(folder.join(&key.name))
            .map(wrap)
            .map_err(|e| StoreError::Unsure(e.to_string()))
    };
    Parts::new(model, Gate::new(Box::new(Deny)), store)
}

fn runtime(dir: &tempfile::TempDir, model: Arc<Script>) -> Icarus {
    Icarus::new(parts(dir, model))
}

fn paused_runtime(dir: &tempfile::TempDir, model: Arc<Script>) -> Icarus {
    Icarus::new(parts_with_store(dir, model, paused::PausedStore))
}

fn key() -> SessionKey {
    SessionKey {
        owner: Owner::new("app", "reader", "guide").unwrap(),
        name: "chat".into(),
    }
}

fn opening() -> Opening {
    Opening {
        affinity: key(),
        format: Format::Messages,
        model: "script".into(),
        effort: "low".into(),
        thinking: None,
        max_output: 64,
        lane: Lane("chat".into()),
        fixed: "Answer briefly.".into(),
        tail: String::new(),
        tools: vec![],
        shape: None,
        grant: ChildGrant {
            folder: "/work".into(),
            tools: vec![],
            limits: Limits {
                turns: 4,
                retries: 1,
                deaths: 1,
                all_deaths: 2,
                ms: 5000,
            },
        },
        parent: None,
    }
}

#[tokio::test(flavor = "current_thread")]
async fn opening_the_file_handle_runs_off_the_executor() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(key().name);
    let executor = std::thread::current().id();
    let parts = Parts::new(automatic(reply), Gate::new(Box::new(Deny)), move |_| {
        assert_ne!(std::thread::current().id(), executor);
        FileStore::open(&path).map_err(|e| StoreError::Unsure(e.to_string()))
    });
    let live = Icarus::new(parts)
        .open(key(), opening(), How::Create, None)
        .await
        .unwrap();
    live.close().await.unwrap();
}

#[tokio::test]
async fn a_missing_journal_reports_the_loss_before_sending_any_words() {
    let dir = tempfile::tempdir().unwrap();
    let model = automatic(reply);
    let live = runtime(&dir, model.clone())
        .open(key(), opening(), How::Create, None)
        .await
        .unwrap();
    let path = dir.path().join(key().name);
    std::fs::remove_file(&path).unwrap();
    let error = live.say("hello", Delivery::Immediate).await.unwrap_err();
    assert!(matches!(error, Error::Store(StoreError::Unsure(_))));
    assert!(error.to_string().contains("deleted or moved"));
    assert_eq!(live.close().await, Err(error));
    assert_eq!(live.health().cause(), Some(psys_runtime::Module::Mnemosyne));
    assert!(model.sent.lock().unwrap().is_empty());
    assert!(!path.exists());
}

#[tokio::test]
async fn opening_words_stream_and_resume_with_the_same_prefix() {
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(Script::default());
    for (how, words, number) in [(How::Create, "first", "1"), (How::Resume, "second", "2")] {
        let app = runtime(&dir, model.clone());
        let first = Some((words.into(), Delivery::Immediate));
        let live = app.open(key(), opening(), how, first).await.unwrap();
        assert_eq!(live.opened_at() == 0, number == "1");
        let mut events = live.events();
        model.reader.notify_one();
        timeout(Duration::from_secs(5), async {
            let mut pieces = Vec::new();
            loop {
                let event = events.recv().await.expect("stream closed before Ended");
                match event.kind {
                    EventKind::Text(text) => {
                        pieces.push(text);
                        model.reader.notify_one();
                    }
                    EventKind::Ended { answer, .. } => {
                        assert_eq!(pieces, ["reply ", number]);
                        assert_eq!(answer, Some(format!("reply {number}")));
                        break;
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("no finished answer");
        live.close().await.unwrap();
    }

    let sent = model.sent.lock().unwrap();
    assert_eq!(sent.len(), 2);
    assert_eq!(common::input(&sent[0]), "first");
    assert!(sent[0].is_continued_by(&sent[1]));
    let body: serde_json::Value = serde_json::from_slice(&sent[1].bytes).unwrap();
    let messages = body["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 3);
    assert_eq!(messages[1]["role"], "assistant");
    assert_eq!(messages[1]["content"][0]["text"], "reply 1");
    assert_eq!(messages[2]["role"], "user");
    assert_eq!(messages[2]["content"][0]["text"], "second");
}

#[tokio::test]
async fn refused_openings_leave_the_recorded_settings_intact() {
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(Script::default());
    let app = runtime(&dir, model.clone());
    assert!(matches!(
        app.open(key(), opening(), How::Resume, None).await,
        Err(Error::Missing)
    ));
    let live = app.open(key(), opening(), How::Create, None).await.unwrap();
    live.close().await.unwrap();
    let before = std::fs::read(dir.path().join(key().name)).unwrap();

    assert!(matches!(
        app.open(key(), opening(), How::Create, None).await,
        Err(Error::Exists)
    ));
    for how in [How::Resume, How::Either] {
        let mut changed = opening();
        changed.effort = "high".into();
        let words = Some(("must not arrive".into(), Delivery::Immediate));
        assert!(matches!(
            app.open(key(), changed, how, words).await,
            Err(Error::Setting("effort"))
        ));
    }
    assert_eq!(std::fs::read(dir.path().join(key().name)).unwrap(), before);
    let live = app.open(key(), opening(), How::Either, None).await.unwrap();
    assert!(live.opened_at() > 0);
    live.close().await.unwrap();
    assert!(model.sent.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_broken_tool_stream_retries_without_replaying_or_running_the_call() {
    let dir = tempfile::tempdir().unwrap();
    let model = automatic(|turn| {
        if turn == 1 {
            vec![
                Ok(Piece::Block(Block::Text("incomplete reply".into()))),
                Ok(Piece::Block(Block::Call {
                    id: "unfinished".into(),
                    item_id: None,
                    tool: "lookup".into(),
                    args: Json("{}".into()),
                })),
                Err(ModelError::Later { after_ms: Some(1) }),
            ]
        } else {
            reply(turn)
        }
    });
    let app = runtime(&dir, model.clone());
    let words = Some(("first".into(), Delivery::Immediate));
    let live = app
        .open(key(), opening(), How::Create, words)
        .await
        .unwrap();
    let seen = through_end(&mut live.events()).await;
    live.close().await.unwrap();

    let mut retries = 0;
    let mut reasons = Vec::new();
    for event in seen {
        match event.kind {
            EventKind::Retrying { .. } => retries += 1,
            EventKind::Used(receipt) => reasons.push(receipt.miss_reason),
            EventKind::Ended { answer, .. } => assert_eq!(answer.as_deref(), Some("reply 2")),
            other => panic!("unexpected event after incomplete call: {other:?}"),
        }
    }
    assert_eq!(retries, 1);
    assert_eq!(reasons, [Some("first".into()), None]);
    let saved = std::fs::read_to_string(dir.path().join(key().name)).unwrap();
    assert!(!saved.contains("incomplete reply") && !saved.contains("unfinished"));
    let sent = model.sent.lock().unwrap();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0], sent[1]);
}

#[tokio::test]
async fn live_previews_show_every_piece_unchanged_before_the_end() {
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(Script {
        wait_for_end: true,
        responses: Some(|_| {
            let mut pieces = vec![Ok(Piece::Text("Summary: ".into()))];
            pieces.extend((0..64).map(|_| Ok(Piece::Text("ordinary prose ".into()))));
            pieces.extend([
                Ok(Piece::Text("safe vio".into())),
                Ok(Piece::Text("let \t me".into())),
                Ok(Piece::Text("adow and gh".into())),
                Ok(Piece::Text("p_1234".into())),
                Ok(Piece::Text("5678901234 next! gh".into())),
                Ok(Piece::End(Stop::Done)),
            ]);
            pieces
        }),
        ..Script::default()
    });
    let prose = "ordinary prose ".repeat(64);
    let expected = format!("Summary: {prose}safe violet \t meadow and ghp_12345678901234 next! gh");
    let live = runtime(&dir, model.clone())
        .open(key(), opening(), How::Create, None)
        .await
        .unwrap();
    let mut events = live.events();
    live.say("first", Delivery::Immediate).await.unwrap();
    let mut preview = String::new();
    timeout(Duration::from_secs(3), async {
        while preview != expected {
            let EventKind::Text(piece) = events.recv().await.unwrap().kind else {
                panic!("expected live text while End is blocked")
            };
            assert!(!piece.is_empty());
            preview.push_str(&piece);
            assert!(expected.starts_with(&preview), "{preview:?}");
        }
        model.reader.notify_one();
        loop {
            match events.recv().await.unwrap().kind {
                EventKind::Text(piece) => preview.push_str(&piece),
                EventKind::Used(_) => {}
                EventKind::Ended { answer, .. } => {
                    assert_eq!(preview, expected);
                    assert_eq!(answer.as_deref(), Some(preview.as_str()));
                    break;
                }
                other => panic!("unexpected event {other:?}"),
            }
        }
    })
    .await
    .expect("the text must arrive before End");
    live.close().await.unwrap();
    let journal = std::fs::read_to_string(dir.path().join(key().name)).unwrap();
    assert!(journal.contains("ghp_12345678901234"));
}

#[tokio::test]
async fn an_answer_without_deltas_is_previewed_once() {
    let dir = tempfile::tempdir().unwrap();
    let model = automatic(|turn| {
        let text = format!("reply {turn}");
        let mut pieces = vec![Ok(Piece::Block(Block::Text(text.clone())))];
        // The second answer has both. Its deltas already show the whole text.
        if turn == 2 {
            pieces.insert(0, Ok(Piece::Text(text)));
        }
        pieces.push(Ok(Piece::End(Stop::Done)));
        pieces
    });
    let live = runtime(&dir, model)
        .open(key(), opening(), How::Create, None)
        .await
        .unwrap();
    let mut events = live.events();
    for turn in 1..=2 {
        live.say("go", Delivery::Immediate).await.unwrap();
        let mut previews = vec![];
        timeout(Duration::from_secs(5), async {
            loop {
                match events.recv().await.unwrap().kind {
                    EventKind::Text(text) => previews.push(text),
                    EventKind::Ended { .. } => break,
                    _ => {}
                }
            }
        })
        .await
        .expect("no Ended event");
        assert_eq!(previews, [format!("reply {turn}")]);
    }
    live.close().await.unwrap();
}

async fn next_retry(events: &mut Events) -> u64 {
    loop {
        match events.recv().await.unwrap().kind {
            EventKind::Retrying { after_ms, .. } => return after_ms,
            EventKind::Ended { .. } => panic!("run ended before retry"),
            _ => {}
        }
    }
}

#[tokio::test(start_paused = true)]
async fn retry_schedule_doubles_caps_and_honors_provider_hints() {
    let dir = tempfile::tempdir().unwrap();
    let model = automatic(|turn| {
        let after_ms = match turn {
            1..=7 => None,
            8 => Some(17),
            9 => Some(u64::MAX),
            _ => return reply(turn),
        };
        vec![Err(ModelError::Later { after_ms })]
    });
    let mut settings = opening();
    settings.grant.limits.retries = 9;
    let live = paused_runtime(&dir, model.clone())
        .open(key(), settings, How::Create, None)
        .await
        .unwrap();
    let mut events = live.events();
    live.say("first", Delivery::Immediate).await.unwrap();
    let mut since = tokio::time::Instant::now();
    for (index, delay) in [2000, 4000, 8000, 16000, 32000, 60000, 60000, 17, 300000]
        .into_iter()
        .enumerate()
    {
        assert_eq!(next_retry(&mut events).await, delay);
        assert_eq!(since.elapsed(), Duration::ZERO);
        tokio::time::advance(Duration::from_millis(delay - 1)).await;
        tokio::task::yield_now().await;
        assert_eq!(model.sent.lock().unwrap().len(), index + 1);
        tokio::time::advance(Duration::from_millis(1)).await;
        since = tokio::time::Instant::now();
    }
    let seen = through_end(&mut events).await;
    assert_eq!(since.elapsed(), Duration::ZERO);
    assert!(matches!(
        &seen.last().unwrap().kind,
        EventKind::Ended {
            answer: Some(_),
            ..
        }
    ));
    live.close().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn retry_wait_stops_without_advancing_time() {
    let dir = tempfile::tempdir().unwrap();
    let model = automatic(|_| {
        vec![Err(ModelError::Later {
            after_ms: Some(300_000),
        })]
    });
    let live = paused_runtime(&dir, model.clone())
        .open(key(), opening(), How::Create, None)
        .await
        .unwrap();
    let mut events = live.events();
    live.say("first", Delivery::Immediate).await.unwrap();
    assert_eq!(next_retry(&mut events).await, 300_000);
    let start = tokio::time::Instant::now();
    assert_eq!(live.stop().await.unwrap(), Stopped::Stopped);
    through_end(&mut events).await;
    assert_eq!(start.elapsed(), Duration::ZERO);
    tokio::time::advance(Duration::from_secs(301)).await;
    live.close().await.unwrap();
    assert_eq!(model.sent.lock().unwrap().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn reopen_retry_waits_only_the_remaining_time() {
    use psys_loop::{Event as Input, ModelError as Failure};
    use std::time::{SystemTime, UNIX_EPOCH};

    for stored in [Some(7000), None] {
        let dir = tempfile::tempdir().unwrap();
        let gate = Gate::new(Box::new(Deny));
        let mut session = psys_session_journal::Session::open(
            key(),
            RunId(1),
            &gate,
            FileStore::open(dir.path().join(key().name)).unwrap(),
        )
        .await
        .unwrap();
        let mut settings = opening();
        settings.grant.limits.retries = 3;
        let mut entries = vec![
            Entry::Opened(Box::new(settings.clone())),
            Entry::Words(Message {
                id: MessageId(2),
                text: "first".into(),
                delivery: Delivery::Immediate,
                files: vec![],
                speaker: None,
            }),
            Entry::Loop(Input::Go),
            Entry::Placed(MessageId(2)),
            Entry::Loop(Input::Ready { attempt: 1 }),
            Entry::Loop(Input::Failed {
                attempt: 1,
                error: Failure::Later,
            }),
            Entry::Retrying {
                after_ms: 2000,
                reason: "first".into(),
            },
            Entry::Loop(Input::Wake { attempt: 1 }),
            Entry::Loop(Input::Ready { attempt: 2 }),
            Entry::Loop(Input::Failed {
                attempt: 2,
                error: Failure::Later,
            }),
        ];
        if let Some(after_ms) = stored {
            entries.push(Entry::Retrying {
                after_ms,
                reason: "second".into(),
            });
        }
        // The journal uses Unix time, while the live wait uses Tokio time.
        let now = || {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_millis() as u64
        };
        let failed = now() - 1500;
        session.record_batch_at(At(failed), entries).await.unwrap();
        drop(session);
        let model = automatic(|turn| {
            if turn == 1 {
                vec![Err(ModelError::Later { after_ms: None })]
            } else {
                reply(turn)
            }
        });
        let start = tokio::time::Instant::now();
        let live = paused_runtime(&dir, model.clone())
            .open(key(), settings, How::Resume, None)
            .await
            .unwrap();
        let mut events = live.events();
        let next = next_retry(&mut events).await;
        let delay = stored.unwrap_or(4000);
        let elapsed = start.elapsed().as_millis() as u64;
        assert!(
            (delay.saturating_sub(now() - failed)..=delay - 1500).contains(&elapsed),
            "waited {elapsed} ms"
        );
        assert_eq!(next, 8000);
        assert_eq!(model.sent.lock().unwrap().len(), 1);
        live.stop().await.unwrap();
        live.close().await.unwrap();
    }
}

#[tokio::test(start_paused = true)]
async fn provider_backoff_survives_a_cut_at_the_failed_reply() {
    let dir = tempfile::tempdir().unwrap();
    let model = automatic(|turn| match turn {
        1 => vec![Err(ModelError::Later {
            after_ms: Some(500),
        })],
        _ => reply(turn),
    });
    let app = paused_runtime(&dir, model.clone());
    let live = app.open(key(), opening(), How::Create, None).await.unwrap();
    let mut events = live.events();
    live.say("first", Delivery::Immediate).await.unwrap();
    timeout(Duration::from_secs(5), async {
        while let Some(event) = events.recv().await {
            if let EventKind::Retrying { after_ms, .. } = event.kind {
                assert_eq!(after_ms, 500);
                return;
            }
        }
        panic!("no retry scheduled");
    })
    .await
    .unwrap();
    live.close().await.unwrap();

    let path = dir.path().join(key().name);
    let journal = std::fs::read_to_string(&path).unwrap();
    let mut prefix = String::new();
    for batch in journal.split_inclusive('\n') {
        prefix.push_str(batch);
        if batch.contains(r#"\"event\":\"failed\""#) {
            break;
        }
    }
    assert!(prefix.contains(r#"\"event\":\"failed\""#));
    std::fs::write(&path, &prefix).unwrap();
    let gate = Gate::new(Box::new(Deny));
    let saved = psys_session_journal::Session::open(
        key(),
        RunId(1),
        &gate,
        FileStore::open(&path).unwrap(),
    )
    .await
    .unwrap();
    let at = saved.items().unwrap().last().unwrap().at.0;
    drop(saved);
    let remaining = || {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        Duration::from_millis(500_u64.saturating_sub(now.saturating_sub(at)))
    };
    let upper = remaining();
    let start = tokio::time::Instant::now();
    let resumed = app.open(key(), opening(), How::Resume, None).await.unwrap();
    let lower = remaining();
    let seen = through_end(&mut resumed.events()).await;
    assert!((lower..=upper).contains(&start.elapsed()));
    assert!(matches!(
        &seen.last().unwrap().kind,
        EventKind::Ended {
            answer: Some(_),
            ..
        }
    ));
    resumed.close().await.unwrap();
    assert_eq!(model.sent.lock().unwrap().len(), 2);
    assert!(prefix.contains(r#"\"after_ms\":500"#));
    assert_eq!(
        std::fs::read_to_string(path)
            .unwrap()
            .matches(r#"\"kind\":\"retrying\""#)
            .count(),
        1
    );
}

#[tokio::test]
async fn unshortenable_request_fails_once_and_keeps_the_handle_open() {
    let dir = tempfile::tempdir().unwrap();
    let model = automatic(|turn| match turn {
        1 => vec![
            Ok(Piece::Usage(Usage {
                input: Some(1920000),
                ..Usage::default()
            })),
            Err(ModelError::TooLong),
        ],
        _ => reply(turn),
    });
    let app = runtime(&dir, model.clone());
    let live = app.open(key(), opening(), How::Create, None).await.unwrap();
    let mut events = live.events();
    live.say("first", Delivery::Immediate).await.unwrap();
    let failed = through_end(&mut events).await;
    assert!(
        failed
            .iter()
            .any(|e| matches!(&e.kind, EventKind::Failure(s) if s.contains("current request")))
    );
    assert!(
        matches!(&failed.last().unwrap().kind, EventKind::Ended { why, answer: None } if why == "ModelFailed")
    );
    assert_eq!(model.sent.lock().unwrap().len(), 1);
    live.say("second", Delivery::Immediate).await.unwrap();
    let reply = through_end(&mut events).await;
    assert!(matches!(
        &reply.last().unwrap().kind,
        EventKind::Ended {
            answer: Some(_),
            ..
        }
    ));
    assert!(
        failed.iter().any(
            |e| matches!(&e.kind, EventKind::Used(r) if r.rejected && r.plain == Some(1920000))
        )
    );
    assert!(reply.iter().any(|e| matches!(&e.kind, EventKind::Used(r) if !r.rejected && r.miss_reason.as_deref() == Some("first"))));
    live.close().await.unwrap();
    assert_eq!(model.sent.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn refusal_reports_the_provider_reason_without_retrying() {
    let dir = tempfile::tempdir().unwrap();
    let model = automatic(|_| vec![Err(ModelError::Refused("input rejected".into()))]);
    let app = runtime(&dir, model.clone());
    let live = app.open(key(), opening(), How::Create, None).await.unwrap();
    let mut events = live.events();
    live.say("first", Delivery::Immediate).await.unwrap();
    let seen = through_end(&mut events).await;
    live.close().await.unwrap();
    assert!(seen.iter().any(|e| matches!(
        &e.kind, EventKind::Failure(reason) if reason == "input rejected"
    )));
    assert!(
        !seen
            .iter()
            .any(|e| matches!(e.kind, EventKind::Retrying { .. }))
    );
    assert!(matches!(
        &seen.last().unwrap().kind,
        EventKind::Ended { why, answer: None } if why == "ModelFailed"
    ));
    assert_eq!(model.sent.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn say_after_ended_starts_a_new_run_on_the_same_handle() {
    let dir = tempfile::tempdir().unwrap();
    let model = automatic(reply);
    let app = runtime(&dir, model.clone());
    let live = app.open(key(), opening(), How::Create, None).await.unwrap();
    let mut events = live.events();
    let first = live.say("first", Delivery::Immediate).await.unwrap();
    let one = through_end(&mut events).await.pop().unwrap();
    let second = live.say("second", Delivery::Immediate).await.unwrap();
    let two = through_end(&mut events).await.pop().unwrap();
    live.close().await.unwrap();

    assert_ne!(first, second);
    assert_ne!(one.run, two.run);
    for (end, expected) in [(one, "reply 1"), (two, "reply 2")] {
        assert!(matches!(
            end.kind, EventKind::Ended { answer: Some(text), .. } if text == expected
        ));
    }
    let sent = model.sent.lock().unwrap();
    assert_eq!(sent.len(), 2);
    assert!(sent[0].is_continued_by(&sent[1]));
    let body: serde_json::Value = serde_json::from_slice(&sent[1].bytes).unwrap();
    assert_eq!(body["messages"][2]["content"][0]["text"], "second");
}

#[tokio::test]
async fn slow_reader_recovers_durable_events_after_its_cursor_across_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let model = automatic(|_| {
        let mut pieces = vec![Ok(Piece::Text("x".into())); 1024];
        pieces.push(Ok(Piece::End(Stop::Done)));
        pieces
    });
    let app = runtime(&dir, model);
    let live = app.open(key(), opening(), How::Create, None).await.unwrap();
    let mut slow = live.events();
    let mut fast = live.events();
    live.say("first", Delivery::Immediate).await.unwrap();
    let durable = through_end(&mut fast).await;
    assert_eq!(through_end(&mut slow).await, durable);
    let [used, ended] = durable.as_slice() else {
        panic!("expected receipt and finished answer, got {durable:?}");
    };
    assert!(matches!(used.kind, EventKind::Used(_)));
    let cursor = used.seq.unwrap();
    assert!(ended.seq.unwrap() > cursor);
    assert!(matches!(
        &ended.kind, EventKind::Ended { answer: Some(text), .. } if text == &"x".repeat(1024)
    ));
    live.close().await.unwrap();

    let resumed = app.open(key(), opening(), How::Resume, None).await.unwrap();
    let mut after = resumed.events_after(cursor);
    resumed.close().await.unwrap();
    assert_eq!(after.recv().await.as_ref(), Some(ended));
    assert_eq!(after.recv().await, None);
}

async fn pending_stream(app: &Icarus, model: &Script) -> (Live, Events, Event) {
    let words = Some(("first".into(), Delivery::Immediate));
    let live = app
        .open(key(), opening(), How::Create, words)
        .await
        .unwrap();
    let mut events = live.events();
    model.reader.notify_one();
    let first = timeout(Duration::from_secs(2), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first.kind, EventKind::Text("reply ".into()));
    (live, events, first)
}

#[tokio::test]
async fn stop_waits_for_the_pending_stream_to_drop() {
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(Script::default());
    let app = runtime(&dir, model.clone());
    let (live, mut events, first) = pending_stream(&app, &model).await;
    // Never release the next piece. Only cancellation can finish this stream.
    let stopped = timeout(Duration::from_secs(2), live.stop()).await.unwrap();
    assert_eq!(stopped, Ok(Stopped::Stopped));
    assert_eq!(Arc::strong_count(&model.reader), 1, "stream still alive");
    let end = through_end(&mut events).await.pop().unwrap();
    assert_eq!(end.run, first.run);
    assert!(matches!(
        end.kind, EventKind::Ended { why, answer: None } if why == "Stopped"
    ));
    live.close().await.unwrap();
}

#[tokio::test]
async fn resume_retries_the_exact_request_before_consuming_boundary_words() {
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(Script::default());
    let (live, _, first) = pending_stream(&runtime(&dir, model.clone()), &model).await;
    timeout(Duration::from_secs(2), live.close())
        .await
        .expect("close did not cancel the stream")
        .unwrap();

    let resumed_model = automatic(reply);
    let app = runtime(&dir, resumed_model.clone());
    let words = Some(("fresh".into(), Delivery::Boundary));
    let resumed = app
        .open(key(), opening(), How::Resume, words)
        .await
        .unwrap();
    let end = through_end(&mut resumed.events()).await.pop().unwrap();
    resumed.close().await.unwrap();

    assert_eq!(end.run, first.run);
    assert!(matches!(
        end.kind, EventKind::Ended { answer: Some(text), .. } if text == "reply 2"
    ));
    let sent = resumed_model.sent.lock().unwrap();
    assert_eq!(sent.len(), 2);
    assert_eq!(model.sent.lock().unwrap().as_slice(), &sent[..1]);
    assert!(sent[0].is_continued_by(&sent[1]));
    let body: serde_json::Value = serde_json::from_slice(&sent[1].bytes).unwrap();
    assert_eq!(
        body["messages"],
        serde_json::json!([
            {"role":"user","content":[{"type":"text","text":"first"}]},
            {"role":"assistant","content":[{"type":"text","text":"reply 1"}]},
            {"role":"user","content":[{"type":"text","text":"fresh"}]}
        ])
    );
}

#[tokio::test]
async fn an_active_follow_up_waits_for_the_complete_answer() {
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(Script::default());
    let (live, mut events, first) = pending_stream(&runtime(&dir, model.clone()), &model).await;
    live.say("later", Delivery::FollowUp).await.unwrap();
    timeout(Duration::from_secs(5), async {
        model.reader.notify_one();
        let mut pieces = vec![];
        loop {
            let event = events.recv().await.unwrap();
            assert_eq!(event.run, first.run);
            match event.kind {
                EventKind::Text(text) => {
                    pieces.push(text);
                    model.reader.notify_one();
                }
                EventKind::Used(r) if r.request == 1 => model.reader.notify_one(),
                EventKind::Ended { answer, .. } => {
                    assert_eq!(answer.as_deref(), Some("reply 2"));
                    break;
                }
                _ => {}
            }
        }
        assert_eq!(pieces, ["1", "reply ", "2"]);
    })
    .await
    .unwrap();
    live.close().await.unwrap();
    let sent = model.sent.lock().unwrap();
    assert_eq!(sent.len(), 2);
    assert!(sent[0].is_continued_by(&sent[1]));
    let body: serde_json::Value = serde_json::from_slice(&sent[1].bytes).unwrap();
    assert_eq!(body["messages"][1]["content"][0]["text"], "reply 1");
    assert_eq!(body["messages"][2]["content"][0]["text"], "later");
}

#[tokio::test]
async fn follow_up_taken_back_before_close_stays_withdrawn_on_resume() {
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(Script::default());
    let (live, _, _) = pending_stream(&runtime(&dir, model.clone()), &model).await;
    let withdrawn = live.say("withdraw", Delivery::FollowUp).await.unwrap();
    let queued = live.say("keep", Delivery::FollowUp).await.unwrap();
    assert_eq!(live.take_back(withdrawn).await, Ok(Status::Taken));
    live.close().await.unwrap();

    let resumed_model = automatic(reply);
    let app = runtime(&dir, resumed_model.clone());
    let resumed = app.open(key(), opening(), How::Resume, None).await.unwrap();
    through_end(&mut resumed.events()).await;
    assert_eq!(resumed.take_back(queued).await, Ok(Status::Late));
    resumed.close().await.unwrap();

    let sent = resumed_model.sent.lock().unwrap();
    assert_eq!(sent.len(), 2);
    let body: serde_json::Value = serde_json::from_slice(&sent[1].bytes).unwrap();
    assert_eq!(body["messages"][2]["content"][0]["text"], "keep");
}

#[tokio::test]
async fn too_long_retries_with_a_shorter_completed_exchange_and_the_same_request() {
    let dir = tempfile::tempdir().unwrap();
    let model = automatic(|turn| match turn {
        2 => vec![Err(ModelError::TooLong)],
        _ => reply(turn),
    });
    let app = runtime(&dir, model.clone());
    let live = app.open(key(), opening(), How::Create, None).await.unwrap();
    let mut events = live.events();
    live.say("earlier 🪴".repeat(500), Delivery::Immediate)
        .await
        .unwrap();
    through_end(&mut events).await;

    live.say("keep this question", Delivery::Immediate)
        .await
        .unwrap();
    let seen = through_end(&mut events).await;
    live.close().await.unwrap();

    assert!(matches!(
        &seen.last().unwrap().kind,
        EventKind::Ended { answer: Some(text), .. } if text == "reply 4"
    ));
    assert!(seen.iter().any(|e| matches!(
        &e.kind, EventKind::Used(r) if r.reset == Some(Reset::Shortened)
    )));
    let sent = model.sent.lock().unwrap();
    assert_eq!(sent.len(), 4);
    assert!(sent[0].is_continued_by(&sent[2]));
    assert!(String::from_utf8_lossy(&sent[2].plain).contains("Summarize the accepted history"));
    assert!(sent[3].bytes.len() < sent[1].bytes.len());
    let body: serde_json::Value = serde_json::from_slice(&sent[3].bytes).unwrap();
    assert_eq!(body["messages"].as_array().unwrap().len(), 3);
    assert_eq!(common::input(&sent[3]), "reply 3");
    assert_eq!(body["messages"][1]["content"][0]["text"], "reply 1");
    assert_eq!(
        body["messages"][2]["content"][0]["text"],
        "keep this question"
    );
}

#[tokio::test]
async fn idle_shorten_replaces_the_finished_exchange_on_the_next_send() {
    let dir = tempfile::tempdir().unwrap();
    let model = automatic(reply);
    let app = runtime(&dir, model.clone());
    let live = app.open(key(), opening(), How::Create, None).await.unwrap();
    let mut events = live.events();
    live.say("first", Delivery::Immediate).await.unwrap();
    through_end(&mut events).await;

    live.shorten("summary".into()).await.unwrap();
    live.say("next", Delivery::Immediate).await.unwrap();
    let seen = through_end(&mut events).await;
    live.close().await.unwrap();

    assert!(matches!(seen[0].kind, EventKind::Shortened { .. }));
    assert!(matches!(&seen[1].kind, EventKind::Used(r) if r.reset == Some(Reset::Shortened)));
    let sent = model.sent.lock().unwrap();
    let body: serde_json::Value = serde_json::from_slice(&sent[1].bytes).unwrap();
    assert_eq!(
        body["messages"],
        serde_json::json!([
            {"role":"user","content":[{"type":"text","text":"summary"}]},
            {"role":"user","content":[{"type":"text","text":"next"}]}
        ])
    );
}

#[tokio::test]
async fn idle_model_change_controls_resume_settings_and_the_next_send() {
    let dir = tempfile::tempdir().unwrap();
    let model = automatic(reply);
    let app = runtime(&dir, model.clone());
    let live = app.open(key(), opening(), How::Create, None).await.unwrap();
    let changed = Opening {
        model: "replacement".into(),
        effort: "high".into(),
        thinking: Some(Json(r#"{"type":"adaptive"}"#.into())),
        ..opening()
    };
    live.change_model(
        changed.format,
        changed.model.clone(),
        changed.effort.clone(),
        changed.thinking.clone(),
    )
    .await
    .unwrap();
    live.close().await.unwrap();

    assert!(matches!(
        app.open(key(), opening(), How::Resume, None).await,
        Err(Error::Setting("model"))
    ));
    let words = Some(("first".into(), Delivery::Immediate));
    let resumed = app.open(key(), changed, How::Resume, words).await.unwrap();
    let seen = through_end(&mut resumed.events()).await;
    resumed.close().await.unwrap();
    assert!(matches!(&seen[0].kind, EventKind::Used(r) if r.reset == Some(Reset::ModelChanged)));
    let sent = model.sent.lock().unwrap();
    let body: serde_json::Value = serde_json::from_slice(&sent[0].bytes).unwrap();
    assert_eq!(body["model"], "replacement");
    assert_eq!(body["output_config"]["effort"], "high");
    assert_eq!(body["thinking"]["type"], "adaptive");
}

async fn committed_note(seat: &FileSeat) -> Note {
    committed_note_from(seat, vec![]).await
}

async fn committed_note_from(seat: &FileSeat, sources: Vec<SourceRef>) -> Note {
    use psys_outlets::commit::{Claimed, Commit};
    seat.start("garden").await.unwrap();
    let step = Step {
        engine: "garden".into(),
        owner: key().owner,
        key: StepKey("first".into()),
        basis: sources.clone(),
        seen: None,
    };
    let Claimed::Yours(claim) = seat.claim(step, At(1), 10, 1).await.unwrap() else {
        panic!("claim refused")
    };
    let mut note = sourced_note();
    let proposal = Proposal {
        kind: "note".into(),
        at: At(1),
        body: Json(serde_json::to_string(&note.text).unwrap()),
        made_from: sources,
    };
    let Committed::Written(seqs) = seat.commit(claim, vec![proposal]).await.unwrap() else {
        panic!("missing record")
    };
    let [seq] = seqs.as_slice() else {
        panic!("expected one note record")
    };
    note.from[0].id = format!("record:{seq}");
    note
}

async fn open_with_past_line(
    dir: &tempfile::TempDir,
    model: Arc<Script>,
    seat: Arc<FileSeat>,
) -> (Live, Events, psys_outlets::past::Stretch, SourceRef) {
    use psys_outlets::past::{Past, What};
    use psys_session_journal::Sessions;
    let db = Sessions::at(dir.path().join("sessions"));
    let store = db.clone();
    let mut parts = Parts::new(model, Gate::new(Box::new(Deny)), move |k| {
        store
            .create(k)
            .map_err(|e| StoreError::Unsure(e.to_string()))
    });
    parts.seat = Some(seat);
    let app = Icarus::new(parts);
    let live = app
        .open(
            key(),
            opening(),
            How::Create,
            Some(("sample line".into(), Delivery::Boundary)),
        )
        .await
        .unwrap();
    let mut events = live.events();
    through_end(&mut events).await;
    let owner = key().owner;
    let past: &dyn Past = &db;
    let (before, _) = past.ended(&owner).await.unwrap().remove(0);
    let old = past.stretch(&owner, &before).await.unwrap().unwrap();
    let line = old
        .lines
        .iter()
        .find(|l| matches!(&l.what, What::Said{text,..} if text=="sample line"))
        .unwrap()
        .source
        .clone();
    assert_eq!(old.source, before);
    (live, events, old, line)
}

#[tokio::test]
async fn forget_original_past_line_changes_the_stretch_and_fences_learning() {
    use psys_outlets::{
        commit::{Claimed, Commit},
        past::Past,
    };
    use psys_session_journal::Sessions;
    let dir = tempfile::tempdir().unwrap();
    let seat = Arc::new(FileSeat::open(dir.path().join("seat")).unwrap());
    seat.start("reader").await.unwrap();
    let (live, _, old, line) = open_with_past_line(&dir, automatic(reply), seat.clone()).await;
    let owner = key().owner;
    let before = old.source.clone();
    // Withdraw before any claim introduces this line to the seat.
    live.forget(line.clone()).await.unwrap();
    live.forget(line.clone()).await.unwrap();
    live.close().await.unwrap();
    let reopened = Sessions::at(dir.path().join("sessions"));
    assert!(reopened.stretch(&owner, &before).await.unwrap().is_none());
    let (after, _) = reopened.ended(&owner).await.unwrap().remove(0);
    assert_eq!(after.id, before.id);
    // The line and the reply that answered it.
    assert_eq!(after.revision, before.revision + 2);
    let surviving = reopened.stretch(&owner, &after).await.unwrap().unwrap();
    assert_eq!(surviving.lines.len() + 2, old.lines.len());
    let kept = |l: &psys_outlets::past::Line| {
        l.source != line
            && !matches!(
                &l.what,
                psys_outlets::past::What::Said {
                    by: psys_outlets::past::By::Agent,
                    ..
                }
            )
    };
    assert!(surviving.lines.iter().all(kept));
    assert!(
        surviving
            .lines
            .iter()
            .eq(old.lines.iter().filter(|l| kept(l)))
    );
    for revision in [line.revision, line.revision + 1] {
        let step = Step {
            engine: "reader".into(),
            owner: owner.clone(),
            key: StepKey(format!("learn-{revision}")),
            basis: vec![SourceRef {
                id: line.id.clone(),
                revision,
            }],
            seen: None,
        };
        assert_eq!(
            seat.claim(step, At(9), 1000, 3).await.unwrap(),
            Claimed::No(Refusal::Withdrawn)
        );
    }
}

#[tokio::test]
async fn forgetting_a_past_line_retracts_its_record_and_dependent_note() {
    use psys_outlets::commit::{Claimed, Commit};
    let dir = tempfile::tempdir().unwrap();
    let model = automatic(reply);
    let seat = Arc::new(FileSeat::open(dir.path().join("seat")).unwrap());
    let (live, mut events, _, line) = open_with_past_line(&dir, model.clone(), seat.clone()).await;
    let owner = key().owner;

    // The claim introduces the Past line. Only the record backs the note.
    let note = committed_note_from(&seat, vec![line.clone()]).await;
    let records = seat.read("garden", &owner, 0, 10).await.unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].proposal.made_from, vec![line.clone()]);
    assert_eq!(note.from[0].id, format!("record:{}", records[0].seq));
    live.add_note("garden".into(), note.clone()).await.unwrap();
    live.say("before forgetting", Delivery::Immediate)
        .await
        .unwrap();
    through_end(&mut events).await;
    assert!(
        std::str::from_utf8(&model.sent.lock().unwrap()[1].bytes)
            .unwrap()
            .contains(&note.text)
    );

    live.forget(line.clone()).await.unwrap();
    assert!(seat.read("garden", &owner, 0, 10).await.unwrap().is_empty());
    let next = Step {
        engine: "garden".into(),
        owner,
        key: StepKey("learn-again".into()),
        basis: vec![line],
        seen: None,
    };
    assert_eq!(
        seat.claim(next, At(2), 10, 1).await.unwrap(),
        Claimed::No(Refusal::Withdrawn)
    );
    live.say("after forgetting", Delivery::Immediate)
        .await
        .unwrap();
    through_end(&mut events).await;
    live.close().await.unwrap();
    let sent = model.sent.lock().unwrap();
    assert_eq!(sent.len(), 3);
    let request = std::str::from_utf8(&sent[2].bytes).unwrap();
    assert!(request.contains("after forgetting"));
    assert!(!request.contains(&note.text));
}

fn sourced_note() -> Note {
    Note {
        text: "Orchids bloom in May".into(),
        from: vec![SourceRef {
            id: "garden".into(),
            revision: 1,
        }],
        seen: Seen::ModelOnly,
    }
}

#[tokio::test]
async fn withdrawing_a_source_removes_its_note_from_the_next_send() {
    let dir = tempfile::tempdir().unwrap();
    let model = automatic(reply);
    let seat = Arc::new(FileSeat::open(dir.path().join("seat.json")).unwrap());
    let note = committed_note(&seat).await;
    let source = note.from[0].clone();
    let mut parts = parts(&dir, model.clone());
    parts.seat = Some(seat.clone());
    let app = Icarus::new(parts);
    let live = app.open(key(), opening(), How::Create, None).await.unwrap();
    let mut events = live.events();
    live.add_note("garden".into(), note.clone()).await.unwrap();
    live.say("first", Delivery::Immediate).await.unwrap();
    through_end(&mut events).await;
    assert_eq!(common::input(&model.sent.lock().unwrap()[0]), note.text);

    seat.withdraw(&source.id).unwrap();
    live.say("second", Delivery::Immediate).await.unwrap();
    through_end(&mut events).await;
    live.close().await.unwrap();
    let sent = model.sent.lock().unwrap();
    assert_eq!(sent.len(), 2);
    assert_eq!(common::input(&sent[1]), "first");
    assert!(
        !std::str::from_utf8(&sent[1].bytes)
            .unwrap()
            .contains(&note.text)
    );
}

#[tokio::test]
async fn withdrawal_after_manual_shortening_rebuilds_from_surviving_history() {
    let dir = tempfile::tempdir().unwrap();
    let model = automatic(reply);
    let seat = Arc::new(FileSeat::open(dir.path().join("seat.json")).unwrap());
    let note = committed_note(&seat).await;
    let mut parts = parts(&dir, model.clone());
    parts.seat = Some(seat.clone());
    let app = Icarus::new(parts);
    let live = app.open(key(), opening(), How::Create, None).await.unwrap();
    let mut events = live.events();
    live.add_note("garden".into(), note.clone()).await.unwrap();
    live.say("original question", Delivery::Immediate)
        .await
        .unwrap();
    through_end(&mut events).await;
    live.shorten("tainted handoff".into()).await.unwrap();

    live.forget(note.from[0].clone()).await.unwrap();
    live.say("next", Delivery::Immediate).await.unwrap();
    let seen = through_end(&mut events).await;
    live.close().await.unwrap();

    assert!(seen.iter().any(|e| matches!(
        &e.kind, EventKind::Used(r) if r.reset == Some(Reset::Withdrawn)
    )));
    let sent = model.sent.lock().unwrap();
    assert_eq!(sent.len(), 3);
    for wire in &sent[1..] {
        let text = std::str::from_utf8(&wire.bytes).unwrap();
        assert!(!text.contains("tainted handoff"));
        assert!(!text.contains(&note.text));
    }
    let prompt = std::str::from_utf8(&sent[1].bytes).unwrap();
    assert!(prompt.contains("original question"));
    assert!(prompt.contains("reply 1"));
    assert!(!prompt.contains(r#""next""#));
    assert_eq!(common::input(&sent[2]), "reply 2");
    assert!(
        std::str::from_utf8(&sent[2].bytes)
            .unwrap()
            .contains("next")
    );
}

#[tokio::test]
async fn a_sourced_note_without_a_seat_fails_before_sending() {
    let dir = tempfile::tempdir().unwrap();
    let model = automatic(reply);
    let app = runtime(&dir, model.clone());
    let live = app.open(key(), opening(), How::Create, None).await.unwrap();
    let mut events = live.events();
    live.add_note("garden".into(), sourced_note())
        .await
        .unwrap();
    live.say("first", Delivery::Immediate).await.unwrap();
    let event = timeout(Duration::from_secs(5), events.recv())
        .await
        .unwrap()
        .expect("missing source failure");
    assert!(matches!(event.kind, EventKind::Failure(_)));
    assert_eq!(
        live.close().await,
        Err(Error::Unavailable(psys_runtime::Module::Mnemosyne))
    );
    assert!(model.sent.lock().unwrap().is_empty());
}

#[tokio::test]
async fn compaction_preserves_original_outcomes_and_sourced_notes_without_plugs() {
    use psys_outlets::replay::replay;
    use psys_types::How;
    let dir = tempfile::tempdir().unwrap();
    let gate = Gate::new(Box::new(Deny));
    let reopen = || {
        psys_session_journal::Session::open(
            key(),
            RunId(1),
            &gate,
            FileStore::open(dir.path().join("history")).unwrap(),
        )
    };
    let mut session = reopen().await.unwrap();
    session
        .record(Entry::Opened(Box::new(opening())))
        .await
        .unwrap();
    session
        .record(Entry::Words(Message {
            id: MessageId(1),
            text: "check".into(),
            delivery: Delivery::Boundary,
            files: vec![],
            speaker: None,
        }))
        .await
        .unwrap();
    session.record(Entry::Placed(MessageId(1))).await.unwrap();
    let outcomes = [
        ("a", How::Done),
        ("b", How::Failed),
        ("c", How::Blocked),
        ("d", How::Unknown),
        ("e", How::Cut),
    ];
    let calls = outcomes
        .iter()
        .map(|(id, _)| Block::Call {
            id: (*id).into(),
            item_id: None,
            tool: "read".into(),
            args: Json("{}".into()),
        })
        .collect();
    session
        .record(Entry::Answer {
            request: 1,
            attempt: 1,
            answer: Answer {
                blocks: calls,
                end: Some(Stop::Calls),
                native_stop: None,
            },
        })
        .await
        .unwrap();
    let mut originals = vec![];
    for (id, how) in outcomes {
        let text = format!("result {id}");
        originals.push(Entry::ToolResult {
            id: id.into(),
            how,
            view: 0..text.len(),
            text,
            from: vec![],
            gaps: Vec::new(),
            repeats: Vec::new(),
            files: Vec::new(),
        });
    }
    let sources = vec![
        SourceRef {
            id: "first".into(),
            revision: 7,
        },
        SourceRef {
            id: "second".into(),
            revision: 12,
        },
    ];
    for (plug, seen) in [("opening", Seen::ModelOnly), ("heard", Seen::Everyone)] {
        originals.push(Entry::Note(
            plug.into(),
            Note {
                text: format!("note from {plug}"),
                from: sources.clone(),
                seen,
            },
        ));
    }
    session.record_batch(originals.clone()).await.unwrap();
    for entry in &mut originals {
        if let Entry::ToolResult { how, text, .. } = entry {
            match how {
                How::Cut => text.push_str("\n[tool stopped]"),
                How::Unknown => text.push_str("\n[tool outcome unknown]"),
                _ => {}
            }
        }
    }
    drop(session);
    for compacted in [false, true] {
        let mut session = reopen().await.unwrap();
        let items = session.items().unwrap();
        let retained: Vec<_> = items
            .iter()
            .filter_map(|item| match &item.event {
                e @ (Entry::ToolResult { .. } | Entry::Note(_, _)) => Some(e.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(retained, originals);
        let seq = items
            .iter()
            .find(|item| matches!(&item.event, Entry::ToolResult { id, .. } if id == "d"))
            .unwrap()
            .seq;
        if compacted {
            let Entry::Shortened(summary) = &items.last().unwrap().event else {
                panic!("missing summary after reopen")
            };
            assert_eq!(summary.views, [(seq, 0..6)]);
            assert!(summary.valid_views(&items[..items.len() - 1], &[]));
            let (_, request, reset) = replay(session.key(), items).unwrap();
            assert_eq!(reset, Some(Reset::Shortened));
            assert_eq!(request.messages[0].blocks, [Block::Text("summary".into())]);
            assert!(request.messages.iter().flat_map(|m| &m.blocks).any(|block| {
                matches!(block, Block::Result { id, text, .. } if id == "d" && text == "result")
            }));
        } else {
            session
                .record(Entry::Shortened(Shortened {
                    views: vec![(seq, 0..6)],
                    cut: items.last().unwrap().seq,
                    summary: "summary".into(),
                    from: sources.clone(),
                    notes: vec![],
                    anchors: Anchors {
                        unknown_outcomes: vec!["d".into()],
                        ..Anchors::default()
                    },
                    marked: false,
                    reason: "limit".into(),
                }))
                .await
                .unwrap();
        }
    }
}

#[tokio::test]
async fn interrupted_boundary_is_acknowledged_with_the_replacement_request() {
    interrupted_prompt(Delivery::Boundary).await;
}

#[tokio::test]
async fn immediate_during_the_initial_prompt_is_in_the_replacement_request() {
    interrupted_prompt(Delivery::Immediate).await;
}

async fn interrupted_prompt(delivery: Delivery) {
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(Script::default());
    let app = runtime(&dir, model.clone());
    let live = app.open(key(), opening(), How::Create, None).await.unwrap();
    let mut events = live.events();
    let old = live.say("earlier", delivery).await.unwrap();
    model.reader.notify_one();
    assert!(matches!(
        events.recv().await.unwrap().kind,
        EventKind::Text(_)
    ));
    let newer = live.say("newer", Delivery::Immediate).await.unwrap();
    loop {
        if let EventKind::Used(_) = events.recv().await.unwrap().kind {
            break;
        }
    }
    assert_eq!(live.take_back(old).await.unwrap(), Status::Late);
    // Only the message that arrived during the run is announced, before its answer begins.
    assert_eq!(
        events.recv().await.unwrap().kind,
        EventKind::Placed { id: newer }
    );
    for _ in 0..2 {
        model.reader.notify_one();
        assert!(matches!(
            events.recv().await.unwrap().kind,
            EventKind::Text(_)
        ));
    }
    model.reader.notify_one();
    let last = through_end(&mut events).await.pop().unwrap();
    assert!(matches!(last.kind,EventKind::Ended{answer:Some(ref a),..} if a=="reply 2"));
    live.close().await.unwrap();
    let sent = model.sent.lock().unwrap();
    assert_eq!(sent.len(), 2);
    assert!(sent[0].is_continued_by(&sent[1]));
    let body: serde_json::Value = serde_json::from_slice(&sent[1].bytes).unwrap();
    assert_eq!(body["messages"][1]["content"][0]["text"], "newer");
}

#[tokio::test]
async fn stop_returns_queued_ids_on_live_and_replay() {
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(Script::default());
    let app = runtime(&dir, model.clone());
    let (live, mut events, _) = pending_stream(&app, &model).await;
    let queued = live.say("later", Delivery::FollowUp).await.unwrap();
    let retracted = live.say("retracted", Delivery::FollowUp).await.unwrap();
    assert_eq!(live.take_back(retracted).await.unwrap(), Status::Taken);
    assert_eq!(live.stop().await.unwrap(), Stopped::Stopped);
    let seen = through_end(&mut events).await;
    live.close().await.unwrap();
    let reopened = app.open(key(), opening(), How::Resume, None).await.unwrap();
    let replay = through_end(&mut reopened.events_after(0)).await;
    assert_eq!(seen, replay);
    reopened.close().await.unwrap();
    // Unread and Ended share one journal cursor. Check each complete
    // position, including the last, where there must be nothing left.
    assert!(seen.first().unwrap().seq < seen.last().unwrap().seq);
    for group in seen.chunk_by(|a, b| a.seq == b.seq) {
        let cursor = group[0].seq.unwrap();
        let mut resumed = reopened.events_after(cursor);
        for expected in seen.iter().filter(|e| e.seq > Some(cursor)) {
            assert_eq!(resumed.recv().await.as_ref(), Some(expected));
        }
        assert_eq!(resumed.recv().await, None);
    }
    let ids: Vec<_> = seen
        .iter()
        .filter_map(|e| match e.kind {
            EventKind::Unread { id, .. } => Some(id),
            _ => None,
        })
        .collect();
    let placement: Vec<_> = seen
        .iter()
        .filter_map(|e| match e.kind {
            EventKind::Unread { placed, .. } => Some(placed),
            _ => None,
        })
        .collect();
    assert_eq!(placement, [true, false]);
    assert_eq!(ids.len(), 2);
    assert_eq!(ids[1], queued);
    assert!(!ids.contains(&retracted));
}

#[tokio::test]
async fn repeated_clean_parks_do_not_exhaust_the_crash_budget() {
    let dir = tempfile::tempdir().unwrap();
    for part in 0..4 {
        let model = Arc::new(Script::default());
        let app = runtime(&dir, model.clone());
        let first = (part == 0).then(|| ("question".into(), Delivery::Boundary));
        let live = app
            .open(key(), opening(), How::Either, first)
            .await
            .unwrap();
        let mut events = live.events();
        model.reader.notify_one();
        assert!(matches!(
            timeout(Duration::from_secs(2), events.recv())
                .await
                .unwrap()
                .unwrap()
                .kind,
            EventKind::Text(_)
        ));
        live.close().await.unwrap();
    }
    let live = runtime(&dir, automatic(reply))
        .open(key(), opening(), How::Resume, None)
        .await
        .unwrap();
    let end = through_end(&mut live.events()).await.pop().unwrap();
    assert!(matches!(
        end.kind,
        EventKind::Ended {
            answer: Some(_),
            ..
        }
    ));
    live.close().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn only_the_models_own_fixed_text_explains_a_failure() {
    let text = "The sample account is full.";
    let known = Diagnostic {
        text,
        resumes: Some(At(7)),
    };
    for known in [Some(known), None] {
        // A fatal error ends the run and a broken stream is journaled.
        let fatal: Responses = |_| vec![Err(ModelError::Fatal("raw provider text".into()))];
        let broken: Responses = |turn| match turn {
            1 => vec![Err(ModelError::MalformedStream("raw provider text"))],
            _ => reply(turn),
        };
        for (responses, stops) in [(fatal, true), (broken, false)] {
            let dir = tempfile::tempdir().unwrap();
            let model = Arc::new(Script {
                responses: Some(responses),
                known,
                ..Script::default()
            });
            let first = Some(("go".into(), Delivery::Immediate));
            let live = runtime(&dir, model)
                .open(key(), opening(), How::Create, first)
                .await
                .unwrap();
            let mut events = live.events();
            let mut seen = String::new();
            while let Some(event) = events.recv().await {
                seen.push_str(&format!("{:?}", event.kind));
                if matches!(event.kind, EventKind::Ended { .. }) {
                    break;
                }
            }
            let health = live.health();
            let _ = live.close().await;
            let journal: String = std::fs::read_dir(dir.path())
                .unwrap()
                .map(|file| std::fs::read_to_string(file.unwrap().path()).unwrap())
                .collect();
            if stops {
                assert_eq!(health.gateway_diagnostic(), known.map(|k| k.text));
                assert_eq!(health.gateway_resumes(), known.and_then(|k| k.resumes));
            } else {
                assert_eq!(journal.contains(text), known.is_some(), "{journal}");
            }
            assert!(!seen.contains("raw provider") && !journal.contains("raw provider"));
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_provider_item_that_is_not_json_is_retried_as_a_broken_stream() {
    let responses: Responses = |turn| match turn {
        1 => vec![
            Ok(Piece::Block(Block::Opaque {
                model: "model".into(),
                provider: Format::Messages.name().into(),
                raw: Json(r#"{"type":"thinking","signature":"cut"#.into()),
            })),
            Ok(Piece::Block(Block::Text("half an answer".into()))),
            Ok(Piece::End(Stop::Done)),
        ],
        _ => vec![
            Ok(Piece::Block(Block::Text("recovered".into()))),
            Ok(Piece::End(Stop::Done)),
        ],
    };
    let dir = tempfile::tempdir().unwrap();
    let live = runtime(&dir, automatic(responses))
        .open(
            key(),
            opening(),
            How::Create,
            Some(("go".into(), Delivery::Immediate)),
        )
        .await
        .unwrap();
    let mut events = live.events();
    let end = loop {
        let event = events.recv().await.unwrap();
        if matches!(event.kind, EventKind::Ended { .. }) {
            break event.kind;
        }
    };
    assert!(
        matches!(&end, EventKind::Ended { answer: Some(text), .. } if text == "recovered"),
        "{end:?}"
    );
    live.close().await.unwrap();
    let journal: String = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|file| std::fs::read_to_string(file.unwrap().path()).unwrap())
        .collect();
    assert!(journal.contains("malformed_stream") && !journal.contains("local_policy_block"));
    assert!(!journal.contains("half an answer"));
}

#[tokio::test]
async fn a_local_policy_block_is_sent_once_recorded_and_leaves_the_session_usable() {
    let dir = tempfile::tempdir().unwrap();
    let model = automatic(|turn| match turn {
        1 => vec![Err(ModelError::LocalPolicyBlock)],
        _ => reply(turn),
    });
    let first = Some(("first".into(), Delivery::Immediate));
    let live = runtime(&dir, model.clone())
        .open(key(), opening(), How::Create, first)
        .await
        .unwrap();
    let seen = through_end(&mut live.events()).await;
    assert!(
        matches!(&seen.last().unwrap().kind,
            EventKind::Ended { why, answer: None } if why == "LocalPolicyBlock"),
        "{seen:?}"
    );
    assert!(
        !seen
            .iter()
            .any(|event| matches!(event.kind, EventKind::Retrying { .. }))
    );
    assert_eq!(model.sent.lock().unwrap().len(), 1);
    // Unlike a lost gateway, this is no failure of the session.
    assert_eq!(live.health().cause(), None);
    live.close().await.unwrap();
    let journal = || -> String {
        std::fs::read_dir(dir.path())
            .unwrap()
            .map(|file| std::fs::read_to_string(file.unwrap().path()).unwrap())
            .collect()
    };
    let blocked = |text: &str| text.matches("local_policy_block").count();
    let recorded = journal();
    assert_eq!(blocked(&recorded), 1, "{recorded}");
    assert!(!recorded.contains("malformed_stream"));

    // Opening again neither repeats the blocked request nor refuses new words.
    let live = runtime(&dir, model.clone())
        .open(key(), opening(), How::Resume, None)
        .await
        .unwrap();
    let mut events = live.events();
    live.say("second", Delivery::Immediate).await.unwrap();
    let end = loop {
        match events.recv().await.unwrap().kind {
            EventKind::Ended { why, answer } if why != "LocalPolicyBlock" => break (why, answer),
            _ => {}
        }
    };
    assert_eq!(end, ("Answer".into(), Some("reply 2".into())));
    assert_eq!(model.sent.lock().unwrap().len(), 2);
    live.close().await.unwrap();
    assert_eq!(blocked(&journal()), 1);
}

#[tokio::test]
async fn a_lost_gateway_or_crashed_model_worker_stops_until_the_original_request_can_resume() {
    for (responses, cause) in [
        (
            (|_| vec![Err(ModelError::Fatal("private diagnostic".into()))]) as Responses,
            "model gateway",
        ),
        ((|_| panic!("worker failed")) as Responses, "Icarus"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let model = automatic(responses);
        let live = runtime(&dir, model.clone())
            .open(
                key(),
                opening(),
                How::Create,
                Some(("original".into(), Delivery::Immediate)),
            )
            .await
            .unwrap();
        let mut events = live.events();
        let mut seen = vec![];
        while let Some(e) = timeout(Duration::from_secs(3), events.recv())
            .await
            .unwrap()
        {
            let end = matches!(e.kind, EventKind::Ended { .. });
            seen.push(e.kind);
            if end {
                break;
            }
        }
        assert!(
            matches!(seen.last(), Some(EventKind::Failure(reason)) if reason.contains(cause)),
            "{seen:?}"
        );
        assert!(!format!("{seen:?}").contains("private diagnostic"));
        assert!(live.close().await.is_err());
        assert_eq!(model.sent.lock().unwrap().len(), 1);
        let fixed = automatic(reply);
        let mut wrong = opening();
        wrong.model = "replacement".into();
        assert!(matches!(
            runtime(&dir, fixed.clone())
                .open(key(), wrong, How::Resume, None)
                .await,
            Err(Error::Setting("model"))
        ));
        assert!(fixed.sent.lock().unwrap().is_empty());
        let live = runtime(&dir, fixed.clone())
            .open(key(), opening(), How::Resume, None)
            .await
            .unwrap();
        through_end(&mut live.events()).await;
        live.close().await.unwrap();
        let sent = fixed.sent.lock().unwrap();
        assert_eq!(sent.len(), 1);
        assert_eq!(common::input(&sent[0]), "original");
    }
}

#[tokio::test]
async fn a_session_that_outlives_an_outage_ends_the_run_and_takes_the_next_message() {
    let limit = Diagnostic {
        text: "The sample account is full.",
        resumes: Some(At(7)),
    };
    let full: Responses = |turn| match turn {
        1 => vec![Err(ModelError::Fatal("private diagnostic".into()))],
        _ => reply(turn),
    };
    let busy: Responses = |turn| match turn {
        1 | 2 => vec![Err(ModelError::Later { after_ms: Some(1) })],
        _ => reply(turn),
    };
    let retries = "The model retry limit was reached.";
    for (responses, text, resumes) in [(full, limit.text, limit.resumes), (busy, retries, None)] {
        let dir = tempfile::tempdir().unwrap();
        let model = Arc::new(Script {
            responses: Some(responses),
            known: Some(limit),
            ..Script::default()
        });
        let mut parts = parts(&dir, model.clone());
        parts.outlive_outage = true;
        let first = Some(("original".into(), Delivery::Immediate));
        let live = Icarus::new(parts)
            .open(key(), opening(), How::Create, first)
            .await
            .unwrap();
        let mut events = live.events();
        let mut seen = Vec::new();
        while !matches!(seen.last(), Some(EventKind::Ended { .. })) {
            seen.push(events.recv().await.unwrap().kind);
        }
        assert!(!format!("{seen:?}").contains("private diagnostic"));
        assert!(
            seen.iter().any(|kind| matches!(kind,
                EventKind::ModelUnavailable { reason, resumes: at }
                    if *reason == Some(text) && *at == resumes)),
            "{seen:?}"
        );
        assert!(
            matches!(seen.last(), Some(EventKind::Ended { why, answer: None }) if why == "ModelFailed")
        );
        assert_eq!(live.health().cause(), None);

        live.say("again", Delivery::Immediate).await.unwrap();
        let end = through_end(&mut events).await.pop().unwrap();
        assert!(matches!(
            end.kind,
            EventKind::Ended {
                answer: Some(_),
                ..
            }
        ));
        live.close().await.unwrap();
        let sent = model.sent.lock().unwrap();
        let last = String::from_utf8_lossy(&sent.last().unwrap().bytes).into_owned();
        assert!(last.contains("original") && last.contains("again"));
    }
}

#[tokio::test]
async fn an_http_status_explains_what_the_model_itself_cannot() {
    fn failing<const STATUS: u16>(_: usize) -> Vec<Result<Piece, ModelError>> {
        let failure = psys_types::HttpFailure {
            status: STATUS,
            retry_after_ms: None,
            declined: true,
        };
        let usage = Usage {
            failure: Some(failure),
            ..Usage::default()
        };
        let error = match STATUS {
            429 | 500.. => ModelError::Later { after_ms: Some(1) },
            _ => ModelError::Fatal("private diagnostic".into()),
        };
        vec![Ok(Piece::Usage(usage)), Err(error)]
    }
    let cases: [(Responses, &str); 6] = [
        (failing::<401>, "did not accept the key"),
        (failing::<402>, "no credits or balance left"),
        (failing::<403>, "does not allow this account"),
        (failing::<404>, "does not know this address or model"),
        (failing::<429>, "usage or rate limit"),
        (failing::<503>, "a problem of its own"),
    ];
    for (responses, told) in cases {
        let dir = tempfile::tempdir().unwrap();
        let first = Some(("go".into(), Delivery::Immediate));
        let live = runtime(&dir, automatic(responses))
            .open(key(), opening(), How::Create, first)
            .await
            .unwrap();
        let mut events = live.events();
        while timeout(Duration::from_secs(3), events.recv())
            .await
            .unwrap()
            .is_some()
        {}
        let health = live.health();
        assert!(live.close().await.is_err());
        let why = health.gateway_diagnostic().unwrap();
        assert!(why.contains(told) && !why.contains("private"), "{why}");
    }
}

#[tokio::test]
async fn an_exhausted_gateway_gets_only_one_repair_probe_after_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let model = automatic(|_| vec![Err(ModelError::Later { after_ms: Some(1) })]);
    for (how, expected) in [(How::Create, 2), (How::Resume, 3)] {
        let first = (how == How::Create).then(|| ("original".into(), Delivery::Immediate));
        let live = runtime(&dir, model.clone())
            .open(key(), opening(), how, first)
            .await
            .unwrap();
        let mut events = live.events();
        while let Some(event) = timeout(Duration::from_secs(3), events.recv())
            .await
            .unwrap()
        {
            assert!(!matches!(
                event.kind,
                EventKind::Ended { .. } | EventKind::Text(_)
            ));
        }
        assert_eq!(
            live.close().await,
            Err(Error::Unavailable(psys_runtime::Module::Gateway))
        );
        let sent = model.sent.lock().unwrap();
        assert_eq!(sent.len(), expected);
        assert!(sent.iter().all(|req| *req == sent[0]));
    }
}

#[tokio::test]
async fn consecutive_background_failures_survive_reopen_and_clear_only_after_success() {
    use psys_runtime::Module;
    let dir = tempfile::tempdir().unwrap();
    for how in [How::Create, How::Resume] {
        let mut parts = parts(&dir, automatic(reply));
        parts.world = true;
        let live = Icarus::new(parts)
            .open(key(), opening(), how, None)
            .await
            .unwrap();
        let count = live
            .worker_progress(Module::CRADLE, Err(Module::CRADLE))
            .await
            .unwrap();
        if how == How::Create {
            assert_eq!(count, 1);
        } else {
            assert_eq!(count, 2);
            assert_eq!(live.worker_progress(Module::CRADLE, Ok(())).await, Ok(0));
            assert_eq!(
                live.worker_progress(Module::CRADLE, Err(Module::CRADLE))
                    .await,
                Ok(1)
            );
        }
        live.close().await.unwrap();
    }
}

#[tokio::test]
async fn a_reopened_run_waits_for_a_successful_worker_probe() {
    use psys_runtime::Module;
    let dir = tempfile::tempdir().unwrap();
    let model = automatic(reply);
    let mut parts = parts(&dir, model.clone());
    parts.world = true;
    let app = Icarus::new(parts);
    let live = app.open(key(), opening(), How::Create, None).await.unwrap();
    for i in 1..=3 {
        assert_eq!(
            live.worker_progress(Module::CRADLE, Err(Module::CRADLE))
                .await,
            Ok(i)
        );
    }
    assert_eq!(live.close().await, Err(Error::Unavailable(Module::CRADLE)));
    let live = app
        .open(
            key(),
            opening(),
            How::Resume,
            Some(("probe".into(), Delivery::Immediate)),
        )
        .await
        .unwrap();
    assert!(live.pending_repair(Module::CRADLE));
    let mut events = live.events();
    assert!(
        timeout(Duration::from_millis(100), events.recv())
            .await
            .is_err()
    );
    assert!(model.sent.lock().unwrap().is_empty());
    assert_eq!(live.worker_progress(Module::CRADLE, Ok(())).await, Ok(0));
    through_end(&mut events).await;
    live.close().await.unwrap();
    assert_eq!(model.sent.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_session_cannot_open_or_replay_another_owners_record_without_plugs() {
    for missing in [
        ("", "reader", "guide"),
        ("app", " ", "guide"),
        ("app", "reader", ""),
    ] {
        assert!(Owner::new(missing.0, missing.1, missing.2).is_none());
    }
    let d = tempfile::tempdir().unwrap();
    let model = automatic(reply);
    let app = runtime(&d, model.clone());
    let live = app.open(key(), opening(), How::Create, None).await.unwrap();
    live.close().await.unwrap();
    let path = d.path().join(key().name);
    let before = std::fs::read(&path).unwrap();
    for (app_name, person, agent) in [
        ("other", "reader", "guide"),
        ("app", "other", "guide"),
        ("app", "reader", "other"),
    ] {
        let mut other = key();
        other.owner = Owner::new(app_name, person, agent).unwrap();
        let mut settings = opening();
        settings.affinity = other.clone();
        // The store deliberately maps all three identities to the same file.
        for (who, supplied) in [(other, settings.clone()), (key(), settings)] {
            let words = Some(("must not arrive".into(), Delivery::Immediate));
            assert!(app.open(who, supplied, How::Resume, words).await.is_err());
        }
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }
    assert!(model.sent.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn only_a_declined_send_is_recorded_as_free() {
    use psys_types::HttpFailure;
    let model = automatic(|turn| {
        let failure = |status, declined| {
            Some(HttpFailure {
                status,
                retry_after_ms: Some(7000),
                declined,
            })
        };
        let count = (turn == 1).then_some(0);
        let usage = Usage {
            input: count,
            cache_read: count,
            cache_write: count,
            output: count,
            account: Some("one".into()),
            failure: match turn {
                1 => failure(429, true),
                2 => failure(503, false),
                _ => None,
            },
            ..Usage::default()
        };
        let mut pieces = vec![Ok(Piece::Usage(usage))];
        match turn {
            1 | 2 => {}
            // A stream that breaks off after its first text.
            3 => pieces.push(Ok(Piece::Text("half".into()))),
            _ => return reply(turn),
        }
        pieces.push(Err(ModelError::Later { after_ms: Some(1) }));
        pieces
    });
    let dir = tempfile::tempdir().unwrap();
    let mut settings = opening();
    settings.grant.limits.retries = 3;
    let words = Some(("first".into(), Delivery::Immediate));
    let live = paused_runtime(&dir, model)
        .open(key(), settings, How::Create, words)
        .await
        .unwrap();
    let seen = through_end(&mut live.events()).await;
    live.close().await.unwrap();
    let receipts: Vec<_> = seen
        .into_iter()
        .filter_map(|event| match event.kind {
            EventKind::Used(receipt) => Some(receipt),
            _ => None,
        })
        .take(3)
        .collect();
    let expected = [
        (true, Some(429), Some(7000), Some(0)),
        (false, Some(503), Some(7000), None),
        (false, None, None, None),
    ];
    assert_eq!(receipts.len(), expected.len());
    for (receipt, (rejected, status, wait, count)) in receipts.iter().zip(expected) {
        assert_eq!(receipt.rejected, rejected);
        assert_eq!(receipt.http_status, status);
        assert_eq!(receipt.retry_after_ms, wait);
        assert_eq!(receipt.account.as_deref(), Some("one"));
        assert_eq!((receipt.plain, receipt.output), (count, count));
    }
}
