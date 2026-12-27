// SPDX-License-Identifier: MIT
use super::*;
use psyche_outlets::outlets::{Cx, Heard, HeardIn, Outlet, Plug, PlugError, Plugs};
use psyche_runtime::host::dispatch::Dispatcher;

struct Search(&'static str, Arc<AtomicUsize>, usize);
impl Plug<Heard> for Search {
    fn name(&self) -> &str {
        self.0
    }
    fn at<'a>(&'a self, _: &'a HeardIn, _: &'a Cx) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
        Box::pin(async move {
            if self.1.fetch_add(1, SeqCst) < self.2 {
                Err(PlugError("private error details".into()))
            } else {
                Ok(vec![])
            }
        })
    }
}

// Recall marks a fact as delivered as soon as it returns the note. Cradle
// reads delivery from the journal and can fail before the batch is written.
struct Lookup(&'static str, AtomicUsize);

impl<O: Outlet<Out = Vec<Note>>> Plug<O> for Lookup {
    fn name(&self) -> &str {
        self.0
    }
    fn at<'a>(&'a self, _: &'a O::In, _: &'a Cx) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
        Box::pin(async move {
            let attempt = self.1.fetch_add(1, SeqCst);
            let text = if self.0.starts_with("moirai.") {
                if attempt > 0 {
                    return Ok(vec![]);
                }
                "remembered fact"
            } else {
                if attempt < 3 {
                    return Err(PlugError("world offline".into()));
                }
                "current world"
            };
            Ok(vec![Note {
                text: text.into(),
                seen: Seen::ModelOnly,
                from: vec![],
            }])
        })
    }
}

async fn recover_notes(at_open: bool) {
    use super::interruptions::scenarios::scenario;
    use psyche_runtime::{Error, Module};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chat");
    let (mut parts, _) = scenario(&path, &[], false);
    let lookup = |name| Box::new(Lookup(name, 0.into()));
    let mut plugs = Plugs::default();
    if at_open {
        plugs.opening = vec![lookup("moirai.opening"), lookup("cradle.today")];
    } else {
        plugs.heard = vec![lookup("moirai.heard"), lookup("cradle.heard")];
    }
    parts.plugs = Dispatcher::new(plugs).unwrap();
    let app = Icarus::new(parts);
    let first = || Some(("go".into(), Delivery::Immediate));
    let attempt = app.open(key(), opening("read"), How::Create, first()).await;
    let live = if at_open {
        assert!(matches!(attempt, Err(Error::Unavailable(Module::Cradle))));
        assert!(!path.exists());
        app.open(key(), opening("read"), How::Create, first()).await
    } else {
        let live = attempt.unwrap();
        let mut events = live.events();
        assert!(matches!(
            next_action(&mut events).await,
            EventKind::Failure(_)
        ));
        assert_eq!(live.close().await, Err(Error::Unavailable(Module::Cradle)));
        assert!(
            !fs::read_to_string(&path)
                .unwrap()
                .contains("remembered fact")
        );
        app.open(key(), opening("read"), How::Resume, None).await
    }
    .unwrap();
    let mut events = live.events();
    let EventKind::Ended {
        answer: Some(answer),
        ..
    } = next_action(&mut events).await
    else {
        panic!("expected the recovered model request to complete");
    };
    live.close().await.unwrap();
    assert_eq!(answer.matches("remembered fact").count(), 1, "{answer}");
    assert_eq!(answer.matches("current world").count(), 1, "{answer}");
    assert!(answer.find("remembered fact").unwrap() < answer.find("current world").unwrap());
}

#[tokio::test]
async fn same_assembly_retries_opening_without_losing_undelivered_memory() {
    recover_notes(true).await;
}

#[tokio::test]
async fn same_assembly_resumes_placement_without_losing_undelivered_memory() {
    recover_notes(false).await;
}

#[tokio::test]
async fn failed_instructions_leave_recall_available_for_a_new_open() {
    use psyche_outlets::outlets::{Instructing, OpeningIn};
    use psyche_runtime::host::session::{Error, opening_batch};
    struct InstructionsOnce(AtomicUsize);
    impl Plug<Instructing> for InstructionsOnce {
        fn name(&self) -> &str {
            "instructions"
        }
        fn at<'a>(
            &'a self,
            _: &'a OpeningIn,
            _: &'a Cx,
        ) -> BoxFuture<'a, Result<Instructions, PlugError>> {
            Box::pin(async move {
                if self.0.fetch_add(1, SeqCst) == 0 {
                    return Err(PlugError("unavailable".into()));
                }
                Ok(Instructions {
                    fixed: String::new(),
                    session: String::new(),
                })
            })
        }
    }
    let plugs = Dispatcher::new(Plugs {
        instructing: vec![Box::new(InstructionsOnce(0.into()))],
        opening: vec![Box::new(Lookup("moirai.opening", 0.into()))],
        ..Default::default()
    })
    .unwrap();
    let cancel = Cancel::default();
    let key = key();
    let batch = || opening_batch(&key, &plugs, &cancel, opening("read"));
    assert!(matches!(batch().await, Err(Error::Instructions(_))));
    assert!(matches!(batch().await.unwrap().as_slice(),
        [Entry::Opened(_), Entry::Note(_, note)] if note.text == "remembered fact"));
}

async fn conversation(
    path: &Path,
    name: Option<&'static str>,
    failures: usize,
    how: How,
) -> (Vec<EventKind>, usize, usize, usize) {
    let (mut parts, model, counts) = fixture(path, Script::new("send", How::Create), false);
    let attempts = Arc::new(AtomicUsize::new(0));
    if let Some(name) = name {
        parts.plugs = Dispatcher::new(Plugs {
            heard: vec![Box::new(Search(name, attempts.clone(), failures))],
            ..Default::default()
        })
        .unwrap();
    }
    let first = (how == How::Create).then(|| ("go".into(), Delivery::Immediate));
    let live = Icarus::new(parts)
        .open(key(), opening("send"), how, first)
        .await
        .unwrap();
    let mut events = live.events();
    let mut seen = Vec::new();
    while let Some(event) = timeout(Duration::from_secs(5), events.recv())
        .await
        .unwrap()
    {
        let ended = matches!(event.kind, EventKind::Ended { .. });
        seen.push(event.kind);
        if ended {
            break;
        }
    }
    let _ = live.close().await;
    (
        seen,
        attempts.load(SeqCst),
        model.sends.load(SeqCst),
        counts.releases.load(SeqCst),
    )
}

#[tokio::test]
async fn missing_memory_and_broken_active_world_block_text_and_outward_actions_until_repair() {
    for (name, module) in [("moirai.heard", "Moirai"), ("cradle.heard", "Cradle")] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chat");
        let (seen, attempts, sends, acts) = conversation(&path, Some(name), 99, How::Create).await;
        assert_eq!((sends, acts), (0, 0), "{seen:?}");
        assert_eq!(attempts, 3);
        assert!(
            !seen
                .iter()
                .any(|e| matches!(e, EventKind::Text(_) | EventKind::Ended { .. }))
        );
        assert!(matches!(seen.last(), Some(EventKind::Failure(cause)) if cause.contains(module)));
        let journal = fs::read_to_string(&path).unwrap();
        assert!(!journal.contains("private error details"));
        // open(first) must save requirements in the opening batch, before
        // the first prompt can survive a crash or a change of configuration.
        let opening_batch = journal.lines().next().unwrap();
        let marker = opening_batch.find(&format!("requires {module}")).unwrap();
        let words = opening_batch.find(r#"\"kind\":\"words\""#).unwrap();
        assert!(marker < words);
        let (parts, model, counts) = fixture(&path, Script::new("send", How::Resume), false);
        let error = Icarus::new(parts)
            .open(key(), opening("send"), How::Resume, None)
            .await
            .err()
            .expect("cannot drop a required engine on resume");
        assert!(error.to_string().contains(module));
        assert_eq!(model.sends.load(SeqCst), 0);
        assert_eq!(counts.releases.load(SeqCst), 0);
        let (seen, attempts, sends, acts) = conversation(&path, Some(name), 99, How::Resume).await;
        assert_eq!((attempts, sends, acts), (1, 0, 0), "{seen:?}");
        let (seen, attempts, sends, acts) = conversation(&path, Some(name), 0, How::Resume).await;
        assert_eq!((attempts, sends, acts), (1, 2, 1), "{seen:?}");
    }
}

#[tokio::test]
async fn disabled_world_and_a_single_failed_search_do_not_stop_the_run() {
    for name in [None, Some("moirai.heard")] {
        let dir = tempfile::tempdir().unwrap();
        let (seen, attempts, sends, acts) =
            conversation(&dir.path().join("chat"), name, 1, How::Create).await;
        assert_eq!(attempts, if name.is_none() { 0 } else { 2 });
        assert_eq!((sends, acts), (2, 1), "{seen:?}");
        assert!(matches!(
            seen.last(),
            Some(EventKind::Ended {
                answer: Some(_),
                ..
            })
        ));
    }
}

struct LostSeat(PathBuf);

impl Model for LostSeat {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        common::render(request)
    }

    fn send<'a>(
        &'a self,
        _: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async move {
            fs::rename(&self.0, self.0.with_extension("offline")).unwrap();
            let pieces = [
                Piece::Text("This partial answer must never escape. ".repeat(50)),
                Piece::Block(Block::Call {
                    item_id: None,
                    id: "call_1".into(),
                    tool: "send".into(),
                    args: Json(ARGS.into()),
                }),
                Piece::End(Stop::Calls),
            ];
            Ok(Box::new(Pieces(pieces.into_iter())) as Box<dyn Answering>)
        })
    }
}

#[tokio::test]
async fn storage_loss_during_a_stream_blocks_both_preview_and_outward_release() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chat");
    let seat = dir.path().join("seat");
    let (mut parts, _, counts) = fixture(&path, LostSeat(seat.clone()), false);
    parts.seat = Some(Arc::new(
        psyche_runtime::drive::seat::FileSeat::open(seat).unwrap(),
    ));
    let live = Icarus::new(parts)
        .open(
            key(),
            opening("send"),
            How::Create,
            Some(("go".into(), Delivery::Immediate)),
        )
        .await
        .unwrap();
    let mut events = live.events();
    while let Some(event) = events.recv().await {
        assert!(!matches!(
            event.kind,
            EventKind::Text(_) | EventKind::ToolStarted { .. } | EventKind::Ended { .. }
        ));
    }
    assert!(
        live.close()
            .await
            .unwrap_err()
            .to_string()
            .contains("Mnemosyne")
    );
    assert_eq!(counts.releases.load(SeqCst), 0);
    assert!(!fs::read_to_string(path).unwrap().contains("partial answer"));
}

#[tokio::test]
async fn a_world_stop_cuts_an_outward_worker_and_recovery_checks_instead_of_repeating_it() {
    use psyche_runtime::Module;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chat");
    let (mut parts, _, counts) = fixture(&path, Script::new("send_slow", How::Create), false);
    parts.world = true;
    let live = Icarus::new(parts)
        .open(
            key(),
            opening("send_slow"),
            How::Create,
            Some(("go".into(), Delivery::Immediate)),
        )
        .await
        .unwrap();
    timeout(Duration::from_secs(3), counts.first_started.notified())
        .await
        .unwrap();
    let health = live.health();
    assert!(health.required().contains(&Module::Cradle));
    assert!(!health.required().contains(&Module::Moirai));
    health.stop(Module::Moirai);
    assert_eq!(health.cause(), None);
    health.stop(Module::Cradle);
    let mut events = live.events();
    while let Some(e) = timeout(Duration::from_secs(3), events.recv())
        .await
        .unwrap()
    {
        assert!(!matches!(
            e.kind,
            EventKind::Ended {
                answer: Some(_),
                ..
            }
        ));
    }
    assert_eq!(
        live.close().await.unwrap_err().to_string(),
        Module::Cradle.cause()
    );
    assert_eq!(counts.releases.load(SeqCst), 1);

    let (mut parts, _, counts) = fixture(&path, Script::new("send_slow", How::Resume), false);
    parts.world = true;
    let live = Icarus::new(parts)
        .open(key(), opening("send_slow"), How::Resume, None)
        .await
        .unwrap();
    let mut events = live.events();
    let mut unknown = false;
    loop {
        let event = timeout(Duration::from_secs(3), events.recv())
            .await
            .unwrap()
            .unwrap();
        match event.kind {
            EventKind::ToolEnded { how, .. } => {
                assert_eq!(how, Outcome::Unknown);
                unknown = true;
            }
            EventKind::Ended { .. } => break,
            other => assert!(!matches!(other, EventKind::ToolStarted { .. })),
        }
    }
    assert!(unknown);
    assert_eq!(counts.checks.load(SeqCst), 1);
    assert_eq!(counts.releases.load(SeqCst), 0);
    live.close().await.unwrap();
}

#[tokio::test]
async fn one_late_memory_search_is_retried_without_repeating_healthy_contributions() {
    struct Late(Arc<AtomicUsize>);
    impl Plug<Heard> for Late {
        fn name(&self) -> &str {
            "moirai.heard"
        }
        fn at<'a>(
            &'a self,
            _: &'a HeardIn,
            _: &'a Cx,
        ) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
            Box::pin(async move {
                if self.0.fetch_add(1, SeqCst) == 0 {
                    std::future::pending::<()>().await;
                }
                Ok(vec![])
            })
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chat");
    let (mut parts, _, counts) = fixture(&path, Script::new("send", How::Create), false);
    let memory = Arc::new(AtomicUsize::new(0));
    let other = Arc::new(AtomicUsize::new(0));
    parts.plugs = Dispatcher::new(Plugs {
        heard: vec![
            Box::new(Late(memory.clone())),
            Box::new(Search("folder", other.clone(), 0)),
        ],
        ..Default::default()
    })
    .unwrap();
    let live = Icarus::new(parts)
        .open(
            key(),
            opening("send"),
            How::Create,
            Some(("go".into(), Delivery::Immediate)),
        )
        .await
        .unwrap();
    let mut events = live.events();
    loop {
        let event = timeout(Duration::from_secs(5), events.recv())
            .await
            .unwrap()
            .unwrap();
        if let EventKind::Ended { answer, .. } = event.kind {
            assert_eq!(answer.as_deref(), Some("finished"));
            break;
        }
    }
    live.close().await.unwrap();
    assert_eq!((memory.load(SeqCst), other.load(SeqCst)), (2, 1));
    assert_eq!(counts.releases.load(SeqCst), 1);
}

#[tokio::test]
async fn a_world_failure_during_receipt_sync_prevents_release() {
    use psyche_runtime::{Error, Module};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chat");
    let (mut parts, _, counts) = fixture(&path, Script::new("send", How::Create), false);
    parts.world = true;
    counts.pause_at_receipt.store(true, SeqCst);
    let live = Icarus::new(parts)
        .open(
            key(),
            opening("send"),
            How::Create,
            Some(("go".into(), Delivery::Immediate)),
        )
        .await
        .unwrap();
    timeout(Duration::from_secs(5), counts.first_started.notified())
        .await
        .unwrap();
    live.health().stop(Module::Cradle);
    counts.last_finished.notify_one();
    assert_eq!(live.close().await, Err(Error::Unavailable(Module::Cradle)));
    assert_eq!(counts.launches.load(SeqCst), 1);
    assert_eq!(counts.releases.load(SeqCst), 0);
    let journal = FileStore::open(&path).unwrap().open(key()).await.unwrap();
    assert_eq!(
        journal
            .lines
            .iter()
            .filter(|line| line.0.contains(r#""launched""#))
            .count(),
        1
    );
}

async fn fail_during_answer_sync(
    path: &Path,
    marker: &'static str,
) -> (Icarus, Arc<Script>, Arc<Counts>) {
    use psyche_runtime::{Error, Module};
    let (mut parts, model, counts) = fixture(path, Script::new("send", How::Create), false);
    // This host performs memory lookup inline, without a reporting worker.
    parts.plugs = Dispatcher::new(Plugs {
        heard: vec![Box::new(Search("moirai.heard", Arc::default(), 0))],
        ..Default::default()
    })
    .unwrap();
    parts.world = true;
    let app = Icarus::new(parts);
    let live = app
        .open(key(), opening("send"), How::Create, None)
        .await
        .unwrap();
    let failed = || live.worker_progress(Module::Cradle, Err(Module::Cradle));
    assert_eq!(failed().await, Ok(1));
    assert_eq!(failed().await, Ok(2));
    *counts.pause_after.lock().unwrap() = Some(marker);
    let mut events = live.events();
    live.say("go", Delivery::Immediate).await.unwrap();
    timeout(Duration::from_secs(5), counts.first_started.notified())
        .await
        .unwrap();
    assert_eq!(failed().await, Ok(3));
    counts.last_finished.notify_one();
    assert_eq!(live.close().await, Err(Error::Unavailable(Module::Cradle)));
    *counts.pause_after.lock().unwrap() = None;
    while let Some(event) = events.recv().await {
        assert!(
            !matches!(event.kind, EventKind::Ended { .. } | EventKind::Text(_)),
            "{event:?}"
        );
    }
    (app, model, counts)
}

#[tokio::test]
async fn a_durable_answer_waits_for_repair_even_when_the_reducer_has_ended() {
    use psyche_runtime::{Error, Module};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chat");
    let (app, model, counts) = fail_during_answer_sync(&path, r#""answered""#).await;
    let first = Some(("new prompt".into(), Delivery::Immediate));
    assert!(matches!(
        app.open(key(), opening("send"), How::Resume, first).await,
        Err(Error::Busy)
    ));
    let reopen = || app.open(key(), opening("send"), How::Resume, None);
    let live = reopen().await.unwrap();
    assert!(live.pending_repair(Module::Cradle));
    let mut events = live.events();
    live.worker_progress(Module::Cradle, Err(Module::Cradle))
        .await
        .unwrap();
    assert_eq!(live.close().await, Err(Error::Unavailable(Module::Cradle)));
    assert_eq!(
        events.recv().await.unwrap().kind,
        EventKind::Failure(Module::Cradle.cause().into())
    );
    assert_eq!(events.recv().await, None);
    let journal = FileStore::open(&path).unwrap().open(key()).await.unwrap();
    assert!(
        !journal
            .lines
            .iter()
            .any(|line| line.0.contains(r#""ended""#))
    );
    drop(journal);

    let live = reopen().await.unwrap();
    let mut events = live.events();
    assert_eq!(
        live.say("new prompt", Delivery::Immediate).await,
        Err(Error::Busy)
    );
    assert_eq!(live.worker_progress(Module::Cradle, Ok(())).await, Ok(0));
    let limit = Duration::from_secs(3);
    assert_eq!(
        timeout(limit, events.recv()).await.unwrap().unwrap().kind,
        EventKind::Text("finished".into())
    );
    assert!(
        matches!(timeout(limit, events.recv()).await.unwrap().unwrap().kind,
        EventKind::Ended { answer: Some(text), .. } if text == "finished")
    );
    live.close().await.unwrap();
    assert_eq!(events.recv().await, None);
    assert_eq!(model.sends.load(SeqCst), 2);
    assert_eq!(counts.releases.load(SeqCst), 1);
}

#[tokio::test]
async fn an_end_saved_during_worker_failure_stays_private_until_repaired() {
    for marker in [r#""ended""#, "answer released"] {
        check_saved_end(marker).await;
    }
}

async fn check_saved_end(marker: &'static str) {
    use psyche_runtime::{Error, Module};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chat");
    let (app, model, counts) = fail_during_answer_sync(&path, marker).await;
    let reopen = || app.open(key(), opening("send"), How::Resume, None);
    let first = Some(("new prompt".into(), Delivery::Immediate));
    assert!(matches!(
        app.open(key(), opening("send"), How::Resume, first).await,
        Err(Error::Busy)
    ));
    let live = reopen().await.unwrap();
    assert!(live.pending_repair(Module::Cradle));
    assert!(!live.pending_repair(Module::Moirai));
    let mut replay = live.events_after(0);
    live.worker_progress(Module::Cradle, Err(Module::Cradle))
        .await
        .unwrap();
    assert_eq!(live.close().await, Err(Error::Unavailable(Module::Cradle)));
    while let Some(event) = replay.recv().await {
        assert!(
            !matches!(event.kind, EventKind::Ended { .. } | EventKind::Text(_)),
            "{event:?}"
        );
    }
    let live = reopen().await.unwrap();
    let before = live.opened_at();
    let mut events = live.events();
    assert_eq!(live.worker_progress(Module::Cradle, Ok(())).await, Ok(0));
    let limit = Duration::from_secs(3);
    assert_eq!(
        timeout(limit, events.recv()).await.unwrap().unwrap().kind,
        EventKind::Text("finished".into())
    );
    let end = timeout(limit, events.recv()).await.unwrap().unwrap();
    assert!(matches!(&end.kind, EventKind::Ended { answer: Some(text), .. } if text == "finished"));
    assert!(end.seq.unwrap() > before);
    live.close().await.unwrap();
    assert!(events.recv().await.is_none());

    let live = reopen().await.unwrap();
    let mut replay = live.events_after(before);
    live.close().await.unwrap();
    assert_eq!(replay.recv().await, Some(end));
    assert_eq!(replay.recv().await, None);
    let journal = FileStore::open(&path).unwrap().open(key()).await.unwrap();
    assert_eq!(
        journal
            .lines
            .iter()
            .filter(|line| line.0.contains(r#""ended""#))
            .count(),
        1
    );
    assert_eq!(model.sends.load(SeqCst), 2);
    assert_eq!(counts.releases.load(SeqCst), 1);
}

#[tokio::test]
async fn stopping_during_repair_discards_the_held_answer() {
    for marker in [r#""answered""#, r#""ended""#, "answer released"] {
        let dir = tempfile::tempdir().unwrap();
        let (app, _, _) = fail_during_answer_sync(&dir.path().join("chat"), marker).await;
        let reopen = || app.open(key(), opening("send"), How::Resume, None);
        let live = reopen().await.unwrap();
        let before = live.opened_at();
        let mut events = live.events();
        assert_eq!(live.stop().await, Ok(psyche_runtime::Stopped::Stopped));
        live.close().await.unwrap();
        let stopped = events.recv().await.unwrap();
        assert_eq!(
            stopped.kind,
            EventKind::Ended {
                why: "Stopped".into(),
                answer: None
            }
        );
        assert_eq!(events.recv().await, None);
        let live = reopen().await.unwrap();
        let mut replay = live.events_after(before);
        live.close().await.unwrap();
        assert_eq!(replay.recv().await, Some(stopped));
        assert_eq!(replay.recv().await, None);
    }
}

#[tokio::test]
async fn a_stop_during_preparation_keeps_the_release_gate_closed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chat");
    let (mut parts, _, counts) = fixture(&path, Script::new("send", How::Create), false);
    parts.world = true;
    let live = Icarus::new(parts)
        .open(key(), opening("send"), How::Create, None)
        .await
        .unwrap();
    for n in 1..=2 {
        assert_eq!(
            live.worker_progress(
                psyche_runtime::Module::Cradle,
                Err(psyche_runtime::Module::Cradle)
            )
            .await,
            Ok(n)
        );
    }
    *counts.during_launch.lock().unwrap() = Some(live.clone());
    let mut events = live.events();
    live.say("go", Delivery::Immediate).await.unwrap();
    while let Some(event) = timeout(Duration::from_secs(3), events.recv())
        .await
        .unwrap()
    {
        assert!(!matches!(
            event.kind,
            EventKind::Text(_) | EventKind::Ended { .. }
        ));
    }
    assert_eq!(counts.launches.load(SeqCst), 1);
    assert_eq!(counts.releases.load(SeqCst), 0);
    assert_eq!(
        live.close().await,
        Err(psyche_runtime::Error::Unavailable(
            psyche_runtime::Module::Cradle
        ))
    );
}
