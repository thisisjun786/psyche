// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use psys_outlets::outlets::{Cx, Instructing, OpeningIn, Plug, PlugError, Plugs};
use psys_runtime::host::dispatch::Dispatcher;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Extra(Arc<AtomicUsize>);

#[tokio::test]
async fn legacy_opening_requires_the_full_recorded_instructions() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileStore::open(dir.path().join(key().name)).unwrap();
    let gate = Gate::new(Box::new(Deny));
    let mut old = psys_session_journal::Session::open(key(), RunId(1), &gate, store)
        .await
        .unwrap();
    let mut frozen = opening();
    frozen.fixed.push_str(" Frozen.");
    old.record(Entry::Opened(Box::new(frozen.clone())))
        .await
        .unwrap();
    drop(old);
    let app = runtime(&dir, automatic(reply));
    assert!(matches!(
        app.open(key(), opening(), How::Resume, None).await,
        Err(Error::Setting("instructions"))
    ));
    app.open(key(), frozen, How::Resume, None)
        .await
        .unwrap()
        .close()
        .await
        .unwrap();
}

impl Plug<Instructing> for Extra {
    fn name(&self) -> &str {
        "extra"
    }
    fn at<'a>(
        &'a self,
        _: &'a OpeningIn,
        _: &'a Cx,
    ) -> BoxFuture<'a, Result<Instructions, PlugError>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async {
            Ok(Instructions {
                fixed: " Frozen.".into(),
                session: " Today.".into(),
            })
        })
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Restart {
    None,
    Caller,
    Complete,
}

async fn requests(format: Format, restart: Restart) -> Vec<Wire> {
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(Script {
        format: Some(format),
        responses: Some(reply),
        ..Default::default()
    });
    let calls = Arc::new(AtomicUsize::new(0));
    let app = || {
        let mut parts = parts(&dir, model.clone());
        parts.plugs = Dispatcher::new(Plugs {
            instructing: vec![Box::new(Extra(calls.clone()))],
            ..Default::default()
        })
        .unwrap();
        Icarus::new(parts)
    };
    let mut settings = opening();
    settings.format = format;
    settings.tail = "Café".into();
    let mut complete = settings.clone();
    complete.fixed.push_str(" Frozen.");
    complete.tail.push_str(" Today.");
    let mut live = app()
        .open(key(), settings.clone(), How::Create, None)
        .await
        .unwrap();
    let mut events = live.events();
    for words in ["start", "continue"] {
        if restart != Restart::None && words == "continue" {
            live.close().await.unwrap();
            let supplied = match restart {
                Restart::Caller => settings.clone(),
                Restart::Complete => complete.clone(),
                Restart::None => unreachable!(),
            };
            live = app()
                .open(key(), supplied, How::Resume, None)
                .await
                .unwrap();
            events = live.events();
        }
        live.say(words, Delivery::Immediate).await.unwrap();
        through_end(&mut events).await;
    }
    live.close().await.unwrap();
    let mut shorter = settings.clone();
    shorter.fixed.pop();
    let mut caller_tail = complete.clone();
    caller_tail.tail.clone_from(&settings.tail);
    let mut caller_fixed = complete.clone();
    caller_fixed.fixed.clone_from(&settings.fixed);
    complete.tail.push('!');
    settings.tail.push(' ');
    for changed in [shorter, settings, caller_tail, caller_fixed, complete] {
        assert!(matches!(
            app().open(key(), changed, How::Resume, None).await,
            Err(Error::Setting("instructions"))
        ));
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let sent = model.sent.lock().unwrap().clone();
    assert_eq!(sent.len(), 2);
    let body = String::from_utf8_lossy(&sent[1].bytes);
    assert!(body.contains("Answer briefly. Frozen.") && body.contains("Café Today."));
    sent
}

#[tokio::test]
async fn frozen_messages() {
    let original = requests(Format::Messages, Restart::None).await;
    assert_eq!(original, requests(Format::Messages, Restart::Caller).await);
    assert_eq!(
        original,
        requests(Format::Messages, Restart::Complete).await
    );
}

#[tokio::test]
async fn frozen_responses() {
    let original = requests(Format::Responses, Restart::None).await;
    assert_eq!(original, requests(Format::Responses, Restart::Caller).await);
    assert_eq!(
        original,
        requests(Format::Responses, Restart::Complete).await
    );
}
