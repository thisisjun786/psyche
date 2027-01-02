// SPDX-License-Identifier: AGPL-3.0-only
//! A person at a screen sees an answer while it is written, also beside engines.
//! What is recorded and released stays as strict as for everybody else.
use super::*;
use psys_runtime::Module;
use psys_session_journal::publication::{DISCARDED, RELEASED};

fn slow() -> Arc<Script> {
    Arc::new(Script {
        wait_for_end: true,
        responses: Some(reply),
        ..Script::default()
    })
}

/// A conversation with a seat and a world, both of which can fail on the way.
async fn guarded(dir: &tempfile::TempDir, model: &Arc<Script>, interactive: bool) -> Live {
    let mut parts = parts(dir, model.clone());
    let seat = FileSeat::open(dir.path().join("seat")).unwrap();
    parts.seat = Some(Arc::new(seat));
    parts.world = true;
    parts.interactive_preview = interactive;
    let words = Some(("go".into(), Delivery::Immediate));
    let app = Icarus::new(parts);
    app.open(key(), opening(), How::Create, words)
        .await
        .unwrap()
}

/// What the feed shows until nothing more can come before the model ends.
async fn early(events: &mut Events) -> String {
    let mut shown = String::new();
    while let Ok(event) = timeout(Duration::from_millis(300), events.recv()).await {
        match event.unwrap().kind {
            EventKind::Text(text) => shown.push_str(&text),
            other => panic!("{other:?}"),
        }
    }
    shown
}

fn journal(dir: &tempfile::TempDir) -> String {
    std::fs::read_to_string(dir.path().join(key().name)).unwrap()
}

#[tokio::test]
async fn only_a_screen_sees_the_answer_before_it_is_released() {
    for interactive in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let model = slow();
        let live = guarded(&dir, &model, interactive).await;
        let mut events = live.events();
        let shown = early(&mut events).await;
        assert_eq!(shown, if interactive { "reply 1" } else { "" });
        assert!(!journal(&dir).contains("reply"));
        model.reader.notify_one();
        let mut rest = String::new();
        let answer = loop {
            let event = timeout(Duration::from_secs(5), events.recv()).await;
            match event.unwrap().unwrap().kind {
                EventKind::Text(text) => rest.push_str(&text),
                EventKind::Ended { answer, .. } => break answer,
                _ => {}
            }
        };
        assert_eq!(answer.as_deref(), Some("reply 1"));
        // Nothing is shown twice.
        assert_eq!(shown + &rest, "reply 1");
        live.close().await.unwrap();
        assert!(journal(&dir).contains(RELEASED));
    }
}

#[tokio::test]
async fn a_stop_or_a_lost_engine_never_turns_the_shown_part_into_an_answer() {
    for lost in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let model = slow();
        let live = guarded(&dir, &model, true).await;
        let mut events = live.events();
        assert_eq!(early(&mut events).await, "reply 1");
        if lost {
            live.health().stop(Module::CRADLE);
        } else {
            live.stop().await.unwrap();
        }
        while let Ok(Some(event)) = timeout(Duration::from_secs(5), events.recv()).await {
            match event.kind {
                EventKind::Ended { why, answer } => {
                    assert_eq!((&*why, answer), ("Stopped", None));
                    break;
                }
                EventKind::Text(text) => panic!("{text}"),
                _ => {}
            }
        }
        assert_eq!(live.close().await.is_err(), lost);
        let saved = journal(&dir);
        assert!(!saved.contains("reply") && !saved.contains(RELEASED));
        assert!(!lost || !saved.contains(DISCARDED));
    }
}
