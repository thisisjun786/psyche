// SPDX-License-Identifier: MIT
use super::*;
use psyche_outlets::outlets::{Cx, Instructing, OpeningIn, Plug, PlugError, Plugs};
use psyche_runtime::host::dispatch::Dispatcher;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Extra(Arc<AtomicUsize>);

#[tokio::test]
async fn legacy_opening_requires_the_full_recorded_instructions() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileStore::open(dir.path().join(key().name)).unwrap();
    let gate = Gate::new(Box::new(Deny));
    let mut old = psyche_record::Session::open(key(), RunId(1), &gate, store)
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

async fn requests(format: Format, restart: bool) -> Vec<Wire> {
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
    let mut live = app()
        .open(key(), settings.clone(), How::Create, None)
        .await
        .unwrap();
    let mut events = live.events();
    for words in ["start", "continue"] {
        if restart && words == "continue" {
            live.close().await.unwrap();
            live = app()
                .open(key(), settings.clone(), How::Resume, None)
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
    settings.tail.push(' ');
    for changed in [shorter, settings] {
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
    assert_eq!(
        requests(Format::Messages, false).await,
        requests(Format::Messages, true).await
    );
}

#[tokio::test]
async fn frozen_responses() {
    assert_eq!(
        requests(Format::Responses, false).await,
        requests(Format::Responses, true).await
    );
}
