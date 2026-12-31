// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use psys_outlets::outlets::{
    Cx, Declaration, Heard, HeardIn, Outlet, Plug, PlugError, Plugs, Required,
};
use psys_runtime::{Module, host::dispatch::Dispatcher};

fn searched(search: impl Plug<Heard> + 'static, engine: &'static str) -> Dispatcher {
    declared(search, Required::engine(engine))
}

fn declared(search: impl Plug<Heard> + 'static, required: Required) -> Dispatcher {
    let mut plugs = Plugs::default();
    let name = search.name().to_owned();
    plugs.heard.push(Box::new(search));
    plugs.require(&name, required);
    Dispatcher::new(plugs).unwrap()
}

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

// Recall marks a fact as delivered as soon as it returns the note. A world
// reads delivery from the journal and can fail before the batch is written.
struct Lookup(&'static str, AtomicUsize, bool);

impl<O: Outlet<Out = Vec<Note>>> Plug<O> for Lookup {
    fn name(&self) -> &str {
        self.0
    }
    fn at<'a>(&'a self, _: &'a O::In, _: &'a Cx) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
        Box::pin(async move {
            let attempt = self.1.fetch_add(1, SeqCst);
            let text = if self.2 {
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

async fn recover_notes(at_open: bool, [memory, world]: [(&'static str, &'static str); 2]) {
    use super::interruptions::scenarios::scenario;
    use psys_runtime::Error;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chat");
    let (mut parts, _) = scenario(&path, &[], false);
    // The memory is registered first and still asked last.
    let memory_plug = Box::new(Lookup(memory.0, 0.into(), true));
    let world_plug = Box::new(Lookup(world.0, 0.into(), false));
    let mut plugs = Plugs::default();
    if at_open {
        plugs.opening = vec![memory_plug, world_plug];
    } else {
        plugs.heard = vec![memory_plug, world_plug];
    }
    plugs.require(memory.0, Required::engine(memory.1).order(1));
    plugs.require(world.0, Required::engine(world.1));
    let offline = Module::Engine(world.1.into());
    parts.plugs = Dispatcher::new(plugs).unwrap();
    let app = Icarus::new(parts);
    let first = || Some(("go".into(), Delivery::Immediate));
    let attempt = app.open(key(), opening("read"), How::Create, first()).await;
    let live = if at_open {
        assert!(matches!(attempt, Err(Error::Unavailable(part)) if part == offline));
        assert!(!path.exists());
        app.open(key(), opening("read"), How::Create, first()).await
    } else {
        let live = attempt.unwrap();
        let mut events = live.events();
        assert!(matches!(
            next_action(&mut events).await,
            EventKind::Failure(_)
        ));
        assert_eq!(live.close().await, Err(Error::Unavailable(offline)));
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
    recover_notes(
        true,
        [("moirai.opening", "Moirai"), ("cradle.today", "Cradle")],
    )
    .await;
    recover_notes(true, [("acme.opening", "Acme"), ("globe.today", "Globe")]).await;
}

#[tokio::test]
async fn same_assembly_resumes_placement_without_losing_undelivered_memory() {
    recover_notes(
        false,
        [("moirai.heard", "Moirai"), ("cradle.heard", "Cradle")],
    )
    .await;
    recover_notes(false, [("acme.heard", "Acme"), ("globe.heard", "Globe")]).await;
}

#[tokio::test]
async fn failed_instructions_leave_recall_available_for_a_new_open() {
    use psys_outlets::outlets::{Instructing, OpeningIn};
    use psys_runtime::host::session::{Error, opening_batch};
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
        opening: vec![Box::new(Lookup("acme.opening", 0.into(), true))],
        declared: vec![(
            "acme.opening".into(),
            Declaration {
                required: Some(Required::engine("Acme")),
                recalls: false,
            },
        )],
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
    name: Option<(&'static str, &'static str)>,
    failures: usize,
    how: How,
) -> (Vec<EventKind>, usize, usize, usize) {
    let (mut parts, model, counts) = fixture(path, Script::new("send", How::Create), false);
    let attempts = Arc::new(AtomicUsize::new(0));
    if let Some((name, engine)) = name {
        parts.plugs = searched(Search(name, attempts.clone(), failures), engine);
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
    // The last one is a product's own engine. The runtime has never heard of it.
    for (name, module) in [
        ("moirai.heard", "Moirai"),
        ("cradle.heard", "Cradle"),
        ("acme.heard", "Acme"),
    ] {
        let plug = Some((name, module));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chat");
        let (seen, attempts, sends, acts) = conversation(&path, plug, 99, How::Create).await;
        assert_eq!((sends, acts), (0, 0), "{seen:?}");
        assert_eq!(attempts, 3);
        assert!(
            !seen
                .iter()
                .any(|e| matches!(e, EventKind::Text(_) | EventKind::Ended { .. }))
        );
        // The journal keeps the name it always had. People read the current one.
        let shown = if module == "Cradle" { "Clotho" } else { module };
        assert!(matches!(seen.last(), Some(EventKind::Failure(cause)) if cause.contains(shown)));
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
        assert!(error.to_string().contains(shown));
        assert_eq!(model.sends.load(SeqCst), 0);
        assert_eq!(counts.releases.load(SeqCst), 0);
        let (seen, attempts, sends, acts) = conversation(&path, plug, 99, How::Resume).await;
        assert_eq!((attempts, sends, acts), (1, 0, 0), "{seen:?}");
        let (seen, attempts, sends, acts) = conversation(&path, plug, 0, How::Resume).await;
        assert_eq!((attempts, sends, acts), (1, 2, 1), "{seen:?}");
    }
}

#[tokio::test]
async fn disabled_world_and_a_single_failed_search_do_not_stop_the_run() {
    for name in [
        None,
        Some(("moirai.heard", "Moirai")),
        Some(("acme.heard", "Acme")),
    ] {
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
        psys_runtime::drive::seat::FileSeat::open(seat).unwrap(),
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
            EventKind::Text(_)
                | EventKind::Progress { .. }
                | EventKind::ToolStarted { .. }
                | EventKind::Ended { .. }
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
    assert!(health.required().contains(&Module::CRADLE));
    assert!(!health.required().contains(&Module::MOIRAI));
    health.stop(Module::MOIRAI);
    assert_eq!(health.cause(), None);
    health.stop(Module::CRADLE);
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
        Module::CRADLE.cause()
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
    let mut plugs = Plugs {
        heard: vec![
            Box::new(Late(memory.clone())),
            Box::new(Search("folder", other.clone(), 0)),
        ],
        ..Default::default()
    };
    plugs.require("moirai.heard", Required::engine("Moirai"));
    parts.plugs = Dispatcher::new(plugs).unwrap();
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
    use psys_runtime::Error;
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
    live.health().stop(Module::CRADLE);
    counts.last_finished.notify_one();
    assert_eq!(live.close().await, Err(Error::Unavailable(Module::CRADLE)));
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
    use psys_runtime::Error;
    let (mut parts, model, counts) = fixture(path, Script::new("send", How::Create), false);
    // This host performs memory lookup inline, without a reporting worker.
    parts.plugs = searched(Search("moirai.heard", Arc::default(), 0), "Moirai");
    parts.world = true;
    let app = Icarus::new(parts);
    let live = app
        .open(key(), opening("send"), How::Create, None)
        .await
        .unwrap();
    let failed = || live.worker_progress(Module::CRADLE, Err(Module::CRADLE));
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
    assert_eq!(live.close().await, Err(Error::Unavailable(Module::CRADLE)));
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
    use psys_runtime::Error;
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
    assert!(live.pending_repair(Module::CRADLE));
    let mut events = live.events();
    live.worker_progress(Module::CRADLE, Err(Module::CRADLE))
        .await
        .unwrap();
    assert_eq!(live.close().await, Err(Error::Unavailable(Module::CRADLE)));
    assert_eq!(
        events.recv().await.unwrap().kind,
        EventKind::Failure(Module::CRADLE.cause().into())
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
    assert_eq!(live.worker_progress(Module::CRADLE, Ok(())).await, Ok(0));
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
    use psys_runtime::Error;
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
    assert!(live.pending_repair(Module::CRADLE));
    assert!(!live.pending_repair(Module::MOIRAI));
    let mut replay = live.events_after(0);
    live.worker_progress(Module::CRADLE, Err(Module::CRADLE))
        .await
        .unwrap();
    assert_eq!(live.close().await, Err(Error::Unavailable(Module::CRADLE)));
    while let Some(event) = replay.recv().await {
        assert!(
            !matches!(event.kind, EventKind::Ended { .. } | EventKind::Text(_)),
            "{event:?}"
        );
    }
    let live = reopen().await.unwrap();
    let before = live.opened_at();
    let mut events = live.events();
    assert_eq!(live.worker_progress(Module::CRADLE, Ok(())).await, Ok(0));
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
        assert_eq!(live.stop().await, Ok(psys_runtime::Stopped::Stopped));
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
                psys_runtime::Module::CRADLE,
                Err(psys_runtime::Module::CRADLE)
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
        Err(psys_runtime::Error::Unavailable(
            psys_runtime::Module::CRADLE
        ))
    );
}

#[tokio::test]
async fn only_the_declaration_makes_a_plug_required_and_sets_its_retries() {
    for (declared, attempts, answered) in [
        (None, 1, true),
        (Some(&[][..]), 1, false),
        (Some(&[1][..]), 2, false),
        (Some(&[1, 1, 1][..]), 4, false),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chat");
        let (mut parts, model, _) = fixture(&path, Script::new("send", How::Create), false);
        let asked = Arc::new(AtomicUsize::new(0));
        // A built-in name alone earns nothing either.
        let mut plugs = Plugs {
            heard: vec![Box::new(Search("moirai.heard", asked.clone(), 99))],
            ..Default::default()
        };
        if let Some(retry_ms) = declared {
            plugs.require(
                "moirai.heard",
                Required {
                    retry_ms: retry_ms.into(),
                    ..Required::engine("Acme")
                },
            );
        }
        parts.plugs = Dispatcher::new(plugs).unwrap();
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
        while let Some(event) = timeout(Duration::from_secs(5), events.recv())
            .await
            .unwrap()
        {
            if matches!(event.kind, EventKind::Ended { .. }) {
                break;
            }
        }
        assert_eq!(live.close().await.is_ok(), answered, "{declared:?}");
        assert_eq!(model.sends.load(SeqCst) > 0, answered, "{declared:?}");
        assert_eq!(asked.load(SeqCst), attempts, "{declared:?}");
    }
}

#[tokio::test]
async fn a_third_party_worker_failure_streak_stops_the_run_and_survives_a_restart() {
    use psys_runtime::Error;
    let acme = || Module::Engine("Acme".into());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chat");
    let open = async |how| {
        let (mut parts, _, _) = fixture(&path, Script::new("send", How::Create), false);
        parts.plugs = declared(
            Search("acme.heard", Arc::default(), 0),
            Required::engine("Acme").with_worker(),
        );
        Icarus::new(parts)
            .open(key(), opening("send"), how, None)
            .await
            .unwrap()
    };
    let live = open(How::Create).await;
    assert_eq!(live.worker_progress(acme(), Err(acme())).await, Ok(1));
    assert_eq!(live.worker_progress(acme(), Err(acme())).await, Ok(2));
    live.close().await.unwrap();
    let live = open(How::Resume).await;
    assert_eq!(live.worker_progress(acme(), Err(acme())).await, Ok(3));
    assert_eq!(live.close().await, Err(Error::Unavailable(acme())));
}

/// The process exits after the end is saved and before its release is.
#[tokio::test]
async fn a_saved_answer_waits_only_for_engines_that_report() {
    use psys_runtime::Error;
    let acme = || Module::Engine("Acme".into());
    let inline = Required::engine("Acme");
    for (world, before, after, waits) in [
        (true, inline.clone(), inline.clone(), Some(Module::CRADLE)),
        (false, inline.clone().with_worker(), inline.clone(), None),
        (
            false,
            inline.clone().with_worker(),
            inline.clone().with_worker(),
            Some(acme()),
        ),
    ] {
        let case = format!("{world} {after:?}");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chat");
        let open = async |how, required| {
            let (mut parts, _, _) = fixture(&path, Script::new("send", How::Create), false);
            parts.world = world;
            parts.plugs = declared(Search("acme.heard", Arc::default(), 0), required);
            Icarus::new(parts)
                .open(key(), opening("send"), how, None)
                .await
                .unwrap()
        };
        let ended = async |events: &mut psys_runtime::Events| {
            while let Some(event) = events.recv().await {
                if let EventKind::Ended { answer, .. } = event.kind {
                    return answer;
                }
            }
            panic!("no end: {case}");
        };
        let limit = Duration::from_secs(5);

        let live = open(How::Create, before).await;
        let mut events = live.events();
        live.say("go", Delivery::Immediate).await.unwrap();
        let answer = timeout(limit, ended(&mut events)).await.unwrap();
        assert!(answer.is_some(), "{case}");
        live.close().await.unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let released = text.find("answer released").unwrap();
        let line = text[..released].rfind('\n').unwrap() + 1;
        std::fs::write(&path, &text[..line]).unwrap();

        let live = open(How::Resume, after.clone()).await;
        assert_eq!(live.pending_repair(acme()), waits == Some(acme()), "{case}");
        if !after.worker {
            assert_eq!(
                live.worker_progress(acme(), Ok(())).await,
                Err(Error::Invalid("inactive background worker")),
                "{case}"
            );
        }
        let mut events = live.events();
        if let Some(worker) = waits {
            assert!(live.pending_repair(worker.clone()), "{case}");
            assert!(
                timeout(Duration::from_millis(100), events.recv())
                    .await
                    .is_err(),
                "{case}"
            );
            assert_eq!(live.worker_progress(worker, Ok(())).await, Ok(0), "{case}");
        }
        let resumed = timeout(limit, ended(&mut events)).await.unwrap();
        assert_eq!(resumed, answer, "{case}");
        live.close().await.unwrap();
    }
}

#[tokio::test]
async fn a_fork_of_an_unfinished_run_keeps_its_required_engines() {
    use psys_record::Sessions;
    let dir = tempfile::tempdir().unwrap();
    let sessions = Sessions::at(dir.path());
    drop(sessions.create(&key()).unwrap());
    let folder = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.is_dir())
        .unwrap();
    let journals = || {
        let mut found: Vec<_> = std::fs::read_dir(&folder)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_some_and(|e| e == "jsonl"))
            .collect();
        found.sort();
        found
    };
    let original = journals().pop().unwrap();
    let icarus = |path: &Path, acme: bool| {
        let (mut parts, _, _) = fixture(path, Script::new("send", How::Create), false);
        if acme {
            parts.plugs = searched(Search("acme.heard", Arc::default(), 0), "Acme");
        }
        Icarus::new(parts)
    };
    let live = icarus(&original, true)
        .open(key(), opening("send"), How::Create, None)
        .await
        .unwrap();
    let mut events = live.events();
    live.say("go", Delivery::Immediate).await.unwrap();
    while !matches!(
        timeout(Duration::from_secs(5), events.recv())
            .await
            .unwrap()
            .unwrap()
            .kind,
        EventKind::Ended { .. }
    ) {}
    live.close().await.unwrap();

    let items = sessions.entries(&key()).unwrap().items;
    let seq = |wanted: fn(&Entry) -> bool| items.iter().find(|i| wanted(&i.event)).unwrap().seq;
    for (name, cut, needed) in [
        ("unfinished", seq(|e| matches!(e, Entry::Placed(_))), true),
        ("settled", seq(|e| matches!(e, Entry::Ended { .. })), false),
    ] {
        let before = journals();
        let fork = sessions.fork(&key(), cut, name).await.unwrap();
        let mut copies = journals();
        copies.retain(|path| !before.contains(path));
        let copy = copies.pop().unwrap();
        let resume = async |acme| {
            icarus(&copy, acme)
                .open(fork.clone(), opening("send"), How::Resume, None)
                .await
        };
        let without = resume(false).await;
        if needed {
            assert!(
                matches!(&without, Err(psys_runtime::Error::Unavailable(part))
                    if *part == Module::Engine("Acme".into())),
                "{name}"
            );
        } else {
            without.unwrap().close().await.unwrap();
        }
        resume(true).await.unwrap().close().await.unwrap();
    }
}

#[tokio::test]
async fn words_record_which_world_they_depend_on() {
    use psys_outlets::store::Arrival;
    for (world, resident) in [(false, false), (true, false), (true, true)] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chat");
        let (mut parts, _, _) = fixture(&path, Script::new("send", How::Create), false);
        parts.world = world;
        if resident {
            parts.plugs = searched(Search("village.heard", Arc::default(), 0), "Cradle");
        }
        let live = Icarus::new(parts)
            .open(key(), opening("send"), How::Create, None)
            .await
            .unwrap();
        live.say("go", Delivery::Immediate).await.unwrap();
        let _ = live.close().await;
        let session = psys_record::Session::open(
            key(),
            RunId(1),
            &Gate::new(Box::new(Policy { ask: false })),
            FileStore::open(&path).unwrap(),
        )
        .await
        .unwrap();
        let items = session.items().unwrap();
        let words = items
            .iter()
            .find(|item| matches!(item.event, Entry::Words(_)))
            .unwrap();
        assert_eq!(
            session.arrival(words).unwrap(),
            Some(Arrival {
                world_required: Some(world),
                world_exchange: resident,
            })
        );
        assert_eq!(session.arrival(&items[0]).unwrap(), None);
    }
}

/// Holds the turn until the test has queued a report, then fails for good.
struct Gated(Arc<Notify>, Arc<Notify>);
impl Plug<Heard> for Gated {
    fn name(&self) -> &str {
        "acme.heard"
    }
    fn at<'a>(&'a self, _: &'a HeardIn, _: &'a Cx) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
        Box::pin(async move {
            self.0.notify_one();
            self.1.notified().await;
            self.1.notify_one();
            Err(PlugError("offline".into()))
        })
    }
}

/// Notes the recorded cause at the moment the waiting report is dropped.
struct Dropped(
    psys_runtime::RunHealth,
    std::sync::Mutex<Option<Option<Module>>>,
);
impl std::task::Wake for Dropped {
    fn wake(self: Arc<Self>) {
        self.1.lock().unwrap().get_or_insert(self.0.cause());
    }
}

#[tokio::test]
async fn the_failed_engine_is_named_before_a_waiting_worker_report_is_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chat");
    let (mut parts, _, _) = fixture(&path, Script::new("send", How::Create), false);
    let (asked, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    parts.plugs = declared(
        Gated(asked.clone(), release.clone()),
        Required::engine("Acme").with_worker(),
    );
    let first = Some(("go".into(), Delivery::Immediate));
    let live = Icarus::new(parts)
        .open(key(), opening("send"), How::Create, first)
        .await
        .unwrap();
    asked.notified().await;

    let acme = Module::Engine("Acme".into());
    let dropped = Arc::new(Dropped(live.health().clone(), std::sync::Mutex::default()));
    let waker = std::task::Waker::from(dropped.clone());
    let mut report = Box::pin(live.worker_progress(acme.clone(), Ok(())));
    let mut cx = std::task::Context::from_waker(&waker);
    assert!(report.as_mut().poll(&mut cx).is_pending());
    release.notify_one();
    assert!(live.close().await.is_err());
    assert_eq!(*dropped.1.lock().unwrap(), Some(Some(acme)));
    assert!(report.await.is_err());
}
