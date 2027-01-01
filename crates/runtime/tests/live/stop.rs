// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use psys_outlets::outlets::{Cx, Heard, HeardIn, Plug, PlugError, Plugs};
use psys_runtime::host::dispatch::Dispatcher;

struct Listener {
    entered: Arc<Notify>,
    release: Arc<Notify>,
}

impl Plug<Heard> for Listener {
    fn name(&self) -> &str {
        "listener"
    }

    fn at<'a>(
        &'a self,
        input: &'a HeardIn,
        _: &'a Cx,
    ) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
        Box::pin(async move {
            if input.words != "first" {
                return Ok(vec![]);
            }
            self.entered.notify_one();
            self.release.notified().await;
            Ok(vec![Note {
                text: "late note".into(),
                seen: Seen::ModelOnly,
                from: vec![],
            }])
        })
    }
}

async fn listening(dir: &tempfile::TempDir, model: Arc<Script>) -> (Live, Arc<Notify>) {
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let mut parts = parts(dir, model);
    parts.plugs = Dispatcher::new(Plugs {
        heard: vec![Box::new(Listener {
            entered: entered.clone(),
            release: release.clone(),
        })],
        ..Default::default()
    })
    .unwrap();
    let live = Icarus::new(parts)
        .open(key(), opening(), How::Create, None)
        .await
        .unwrap();
    live.say("first", Delivery::Immediate).await.unwrap();
    timeout(Duration::from_secs(2), entered.notified())
        .await
        .unwrap();
    (live, release)
}

#[tokio::test]
async fn queued_stop_discards_heard_output_before_placement_and_model_launch() {
    let dir = tempfile::tempdir().unwrap();
    let model = automatic(reply);
    let (live, release) = listening(&dir, model.clone()).await;
    let mut events = live.events();
    // Poll stop into the empty command queue before letting the plug return.
    let (stopped, ()) = tokio::join!(biased; live.stop(), async { release.notify_one() });
    assert_eq!(stopped, Ok(Stopped::Stopped));
    let first = through_end(&mut events).await;
    assert!(model.sent.lock().unwrap().is_empty());
    assert!(
        first
            .iter()
            .any(|e| matches!(e.kind, EventKind::Unread { placed: false, .. }))
    );

    live.say("second", Delivery::Immediate).await.unwrap();
    let next = through_end(&mut events).await;
    assert!(
        matches!(&next.last().unwrap().kind, EventKind::Ended { answer: Some(s), .. } if s == "reply 1")
    );
    live.close().await.unwrap();

    let store = FileStore::open(dir.path().join(key().name)).unwrap();
    let saved =
        psys_session_journal::Session::open(key(), RunId(2), &Gate::new(Box::new(Deny)), store)
            .await
            .unwrap();
    let items = saved.items().unwrap();
    assert!(!items.iter().any(|i| i.run == RunId(1)
        && matches!(
            i.event,
            Entry::Placed(_) | Entry::Note(..) | Entry::Answer { .. }
        )));
    assert!(
        items
            .iter()
            .any(|i| i.run == RunId(2) && matches!(i.event, Entry::Placed(_)))
    );
}

#[tokio::test]
async fn stop_does_not_wait_for_the_heard_deadline() {
    let dir = tempfile::tempdir().unwrap();
    let (live, _held) = listening(&dir, automatic(reply)).await;
    let stopped = timeout(Duration::from_millis(750), live.stop()).await;
    assert_eq!(stopped, Ok(Ok(Stopped::Stopped)));
    live.close().await.unwrap();
}

#[tokio::test]
async fn each_queued_stop_applies_to_the_words_before_it() {
    let dir = tempfile::tempdir().unwrap();
    let model = automatic(reply);
    let (live, _held) = listening(&dir, model.clone()).await;
    let other = live.clone();
    let (first, words, second) = tokio::join!(
        biased;
        live.stop(),
        live.say("second", Delivery::Immediate),
        other.stop(),
    );
    assert_eq!(first, Ok(Stopped::Stopped));
    words.unwrap();
    assert_eq!(second, Ok(Stopped::Stopped));
    assert!(model.sent.lock().unwrap().is_empty());
    live.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_during_model_result_validation_keeps_only_the_receipt() {
    static CHECKING: Notify = Notify::const_new();
    static RELEASE: Notify = Notify::const_new();
    let dir = tempfile::tempdir().unwrap();
    let model = automatic(|_| {
        vec![
            Ok(Piece::Usage(Usage {
                input: Some(42),
                cache_read: Some(0),
                cache_write: Some(0),
                ..Default::default()
            })),
            Ok(Piece::Block(Block::Call {
                id: "late".into(),
                item_id: None,
                tool: "lookup".into(),
                args: Json("{}".into()),
            })),
            Ok(Piece::End(Stop::Calls)),
        ]
    });
    let mut parts = parts(&dir, model);
    // Hold the driver's final inspection of an otherwise complete reply.
    parts.classify = |_| {
        CHECKING.notify_one();
        tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current()
                .block_on(timeout(Duration::from_secs(2), RELEASE.notified()))
                .unwrap()
        });
        Kind::Read
    };
    let live = Icarus::new(parts)
        .open(key(), opening(), How::Create, None)
        .await
        .unwrap();
    live.say("first", Delivery::Immediate).await.unwrap();
    timeout(Duration::from_secs(2), CHECKING.notified())
        .await
        .unwrap();
    let (stopped, ()) = tokio::join!(biased; live.stop(), async { RELEASE.notify_one() });
    assert_eq!(stopped, Ok(Stopped::Stopped));
    live.close().await.unwrap();
    let store = FileStore::open(dir.path().join(key().name)).unwrap();
    let saved =
        psys_session_journal::Session::open(key(), RunId(1), &Gate::new(Box::new(Deny)), store)
            .await
            .unwrap();
    let items = saved.items().unwrap();
    assert!(items.iter().any(|i| matches!(&i.event,
        Entry::Ended { why, answer: None } if why == "Stopped")));
    assert!(
        !items
            .iter()
            .any(|i| matches!(i.event, Entry::Answer { .. }))
    );
    let order: Vec<_> = items
        .iter()
        .filter_map(|i| match &i.event {
            Entry::Loop(psys_loop::Event::Stop) => Some("stop"),
            Entry::Used(receipt) => {
                assert_eq!(receipt.plain, Some(42));
                Some("used")
            }
            Entry::Loop(psys_loop::Event::Gone { .. }) => Some("gone"),
            _ => None,
        })
        .collect();
    assert_eq!(order, ["stop", "used", "gone"]);
}
