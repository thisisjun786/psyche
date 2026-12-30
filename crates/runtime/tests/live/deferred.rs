// SPDX-License-Identifier: AGPL-3.0-only
use super::*;

async fn parked() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(Script::default());
    let (live, _, _) = pending_stream(&runtime(&dir, model.clone()), &model).await;
    live.close().await.unwrap();
    dir
}

fn deferred(dir: &tempfile::TempDir, model: &Arc<Script>) -> Icarus {
    let mut parts = parts(dir, model.clone());
    parts.auto_resume = false;
    Icarus::new(parts)
}

#[tokio::test]
async fn deferred_close_and_drop_preserve_the_request_for_default_resume() {
    let dir = parked().await;
    let path = dir.path().join(key().name);
    let before = std::fs::read(&path).unwrap();
    let model = automatic(reply);
    let app = deferred(&dir, &model);
    let words = Some(("extra".into(), Delivery::Immediate));
    assert!(matches!(
        app.open(key(), opening(), How::Either, words).await,
        Err(Error::Busy)
    ));
    for close in [true, false] {
        let live = app.open(key(), opening(), How::Either, None).await.unwrap();
        let mut events = live.events();
        assert_eq!(
            live.say("extra", Delivery::Immediate).await,
            Err(Error::Busy)
        );
        if close {
            live.close().await.unwrap();
        }
        drop(live);
        assert_eq!(
            timeout(Duration::from_secs(2), events.recv())
                .await
                .unwrap(),
            None
        );
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert!(model.sent.lock().unwrap().is_empty());
    }
    let app = runtime(&dir, model.clone());
    let live = app.open(key(), opening(), How::Resume, None).await.unwrap();
    let end = through_end(&mut live.events()).await.pop().unwrap();
    assert_eq!(end.run, RunId(1));
    assert!(matches!(
        end.kind,
        EventKind::Ended {
            answer: Some(_),
            ..
        }
    ));
    live.close().await.unwrap();
    let sent = model.sent.lock().unwrap();
    assert_eq!(sent.len(), 1);
    assert_eq!(common::input(&sent[0]), "first");
}

#[tokio::test]
async fn deferred_stop_finishes_before_a_fresh_turn_and_releases_the_writer_on_close() {
    let dir = parked().await;
    let model = automatic(reply);
    let app = deferred(&dir, &model);
    let live = app.open(key(), opening(), How::Resume, None).await.unwrap();
    // Both commands are queued before the writer runs. Stop wins the FIFO.
    let other = live.clone();
    let (stopped, resumed) = tokio::join!(biased; live.stop(), other.resume());
    assert_eq!(stopped, Ok(Stopped::Stopped));
    assert_eq!(resumed, Ok(Status::Late));
    let mut events = live.events();
    let end = through_end(&mut events).await.pop().unwrap();
    assert_eq!(end.run, RunId(1));
    assert!(matches!(end.kind, EventKind::Ended {why, answer: None} if why == "Stopped"));
    assert!(model.sent.lock().unwrap().is_empty());
    live.say("fresh", Delivery::Immediate).await.unwrap();
    let end = through_end(&mut events).await.pop().unwrap();
    assert_eq!(end.run, RunId(2));
    assert!(matches!(
        end.kind,
        EventKind::Ended {
            answer: Some(_),
            ..
        }
    ));
    live.close().await.unwrap();
    let idle = app.open(key(), opening(), How::Resume, None).await.unwrap();
    assert_eq!(idle.resume().await, Ok(Status::Late));
    idle.close().await.unwrap();
    assert_eq!(model.sent.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn deferred_resume_from_two_handles_runs_the_request_once() {
    let dir = parked().await;
    let model = automatic(reply);
    let live = deferred(&dir, &model)
        .open(key(), opening(), How::Resume, None)
        .await
        .unwrap();
    let other = live.clone();
    let (a, b) = tokio::join!(live.resume(), other.resume());
    assert!(matches!(
        (a.unwrap(), b.unwrap()),
        (Status::Taken, Status::Late) | (Status::Late, Status::Taken)
    ));
    let end = through_end(&mut live.events()).await.pop().unwrap();
    assert_eq!(end.run, RunId(1));
    assert!(matches!(
        end.kind,
        EventKind::Ended {
            answer: Some(_),
            ..
        }
    ));
    live.close().await.unwrap();
    assert_eq!(model.sent.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn deferred_recovery_waits_for_both_repair_and_host_permission() {
    use psys_runtime::Module;
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(Script::default());
    let mut parts = parts(&dir, model.clone());
    parts.world = true;
    parts.auto_resume = false;
    let app = Icarus::new(parts);
    let live = app
        .open(
            key(),
            opening(),
            How::Create,
            Some(("first".into(), Delivery::Immediate)),
        )
        .await
        .unwrap();
    for n in 1..=Live::WORKER_FAILURE_LIMIT {
        assert_eq!(
            live.worker_progress(Module::CRADLE, Err(Module::CRADLE))
                .await,
            Ok(n)
        );
    }
    assert_eq!(live.close().await, Err(Error::Unavailable(Module::CRADLE)));
    let live = app.open(key(), opening(), How::Resume, None).await.unwrap();
    assert!(live.pending_repair(Module::CRADLE));
    assert_eq!(live.resume().await, Err(Error::Busy));
    assert_eq!(live.worker_progress(Module::CRADLE, Ok(())).await, Ok(0));
    assert_eq!(
        live.say("extra", Delivery::Immediate).await,
        Err(Error::Busy)
    );
    assert_eq!(live.stop().await, Ok(Stopped::Stopped));
    live.close().await.unwrap();
    assert_eq!(model.sent.lock().unwrap().len(), 1);
}
