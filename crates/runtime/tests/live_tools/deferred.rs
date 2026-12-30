// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use psys_runtime::{Error, Stopped as StopReport};

#[tokio::test]
async fn deferred_approval_is_visible_but_cannot_launch_until_resumed() {
    let dir = tempfile::tempdir().unwrap();
    let (mut parts, model, counts) = fixture(
        &dir.path().join("chat"),
        Script::new("read", How::Create),
        true,
    );
    parts.auto_resume = false;
    let app = Icarus::new(parts);
    let first = Some(("go".into(), Delivery::Immediate));
    let live = app
        .open(key(), opening("read"), How::Create, first)
        .await
        .unwrap();
    let question = next_action(&mut live.events()).await;
    live.close().await.unwrap();

    let live = app
        .open(key(), opening("read"), How::Resume, None)
        .await
        .unwrap();
    let mut events = live.events();
    assert_eq!(next_action(&mut events).await, question);
    let EventKind::Question { id, .. } = question else {
        panic!("missing approval")
    };
    assert_eq!(live.answer(id, Decision::Yes).await, Err(Error::Busy));
    assert_eq!(model.sends.load(SeqCst), 1);
    assert_eq!(counts.launches.load(SeqCst), 0);
    assert_eq!(live.resume().await, Ok(Status::Taken));
    assert_eq!(live.answer(id, Decision::Yes).await, Ok(Status::Taken));
    timeout(Duration::from_secs(5), async {
        while !matches!(next_action(&mut events).await, EventKind::Ended { .. }) {}
    })
    .await
    .expect("approved read did not finish");
    live.close().await.unwrap();
    assert_eq!(counts.launches.load(SeqCst), 1);
    assert_eq!(counts.releases.load(SeqCst), 1);
    assert_eq!(model.sends.load(SeqCst), 2);
}

#[tokio::test]
async fn deferred_stop_keeps_a_lost_outward_result_unknown_without_retry() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chat");
    run(&path, "send", false, How::Create).await;
    let (mut parts, model, counts) = fixture(
        &path.with_extension("crash"),
        Script::new("send", How::Resume),
        false,
    );
    parts.auto_resume = false;
    let live = Icarus::new(parts)
        .open(key(), opening("send"), How::Resume, None)
        .await
        .unwrap();
    assert_eq!(live.say("new", Delivery::Immediate).await, Err(Error::Busy));
    assert_eq!(live.stop().await, Ok(StopReport::Stopped));
    let mut events = live.events();
    assert_eq!(
        next_action(&mut events).await,
        EventKind::ToolEnded {
            call_id: "call_1".into(),
            how: Outcome::Unknown
        }
    );
    assert!(
        matches!(next_action(&mut events).await, EventKind::Ended { why, .. } if why == "Stopped")
    );
    live.close().await.unwrap();
    assert_eq!(model.sends.load(SeqCst), 0);
    assert_eq!(counts.checks.load(SeqCst), 0);
    assert_eq!(counts.launches.load(SeqCst), 0);
    assert_eq!(counts.releases.load(SeqCst), 0);
}

#[tokio::test]
async fn deferred_stop_does_not_restart_an_interrupted_read() {
    let dir = tempfile::tempdir().unwrap();
    let (mut parts, model, counts) = fixture(
        &dir.path().join("chat"),
        Script::new("stream", How::Create),
        false,
    );
    parts.auto_resume = false;
    let app = Icarus::new(parts);
    let first = Some(("go".into(), Delivery::Immediate));
    let live = app
        .open(key(), opening("stream"), How::Create, first)
        .await
        .unwrap();
    assert!(matches!(
        next_action(&mut live.events()).await,
        EventKind::ToolStarted { .. }
    ));
    live.close().await.unwrap();
    let live = app
        .open(key(), opening("stream"), How::Resume, None)
        .await
        .unwrap();
    assert_eq!(live.say("next", Delivery::Boundary).await, Err(Error::Busy));
    assert_eq!(live.stop().await, Ok(StopReport::Stopped));
    assert!(matches!(
        next_action(&mut live.events()).await,
        EventKind::ToolEnded {
            how: Outcome::Cut,
            ..
        }
    ));
    live.close().await.unwrap();
    assert_eq!(model.sends.load(SeqCst), 1);
    assert_eq!(counts.launches.load(SeqCst), 1);
    assert_eq!(counts.releases.load(SeqCst), 1);
}
