// SPDX-License-Identifier: AGPL-3.0-only
//! A host that runs on its own date, such as a simulation of a year.
use super::*;
use psys_outlets::{
    outlets::{Cx, Heard, HeardIn, Plug, PlugError, Plugs},
    past::{By, Past, What},
};
use psys_runtime::host::dispatch::{Clock, Dispatcher};
use psys_session_journal::Sessions;
use std::{
    sync::atomic::{AtomicU64, Ordering::SeqCst},
    time::{SystemTime, UNIX_EPOCH},
};

const DAY: u64 = 24 * 60 * 60 * 1000;
/// 2026-04-01 09:00 UTC.
const DAY_90: u64 = 1_775_034_000_000;

struct Calendar(AtomicU64);
impl Calendar {
    fn new() -> Arc<Self> {
        Arc::new(Self(AtomicU64::new(DAY_90)))
    }
}
impl Clock for Calendar {
    fn now(&self) -> At {
        At(self.0.load(SeqCst))
    }
    fn utc_offset_min(&self, _: At) -> Option<i32> {
        Some(0)
    }
    fn until(&self, deadline: At) -> BoxFuture<'_, ()> {
        let left = deadline.0.saturating_sub(self.now().0);
        Box::pin(tokio::time::sleep(Duration::from_millis(left)))
    }
}

/// Looks up what the person said on the day before, by the time a plug gets.
struct Yesterday(Sessions, Arc<Mutex<Vec<Vec<String>>>>);
impl Plug<Heard> for Yesterday {
    fn name(&self) -> &str {
        "yesterday"
    }
    fn at<'a>(
        &'a self,
        input: &'a HeardIn,
        cx: &'a Cx,
    ) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
        Box::pin(async move {
            let mut said = Vec::new();
            for (source, _) in self.0.ended(&input.owner).await.unwrap() {
                let stretch = self.0.stretch(&input.owner, &source).await.unwrap();
                for line in stretch.unwrap().lines {
                    if let What::Said {
                        by: By::Person,
                        text,
                    } = line.what
                        && line.at.0 / DAY + 1 == cx.now.0 / DAY
                    {
                        said.push(text);
                    }
                }
            }
            self.1.lock().unwrap().push(said);
            Ok(vec![])
        })
    }
}

async fn items(db: &Sessions) -> Vec<Item> {
    db.entries(&key()).unwrap().items
}

#[tokio::test]
async fn a_conversation_is_recorded_on_the_day_its_plugs_see() {
    let dir = tempfile::tempdir().unwrap();
    let db = Sessions::at(dir.path().join("sessions"));
    let calendar = Calendar::new();
    let heard = Arc::default();
    let app = || {
        let store = db.clone();
        let mut parts = Parts::new(
            automatic(reply),
            Gate::new(Box::new(Deny)),
            move |key: &SessionKey| {
                store
                    .resume(key)
                    .or_else(|_| store.create(key))
                    .map_err(|e| StoreError::Unsure(e.to_string()))
            },
        );
        let plugs = Plugs {
            heard: vec![Box::new(Yesterday(db.clone(), Arc::clone(&heard)))],
            ..Plugs::default()
        };
        parts.plugs = Dispatcher::with_clock(plugs, calendar.clone()).unwrap();
        Icarus::new(parts)
    };
    let live = app()
        .open(key(), opening(), How::Create, None)
        .await
        .unwrap();
    let mut events = live.events();
    live.say("day 90", Delivery::Immediate).await.unwrap();
    through_end(&mut events).await;
    let first = items(&db).await;
    assert!(first.iter().all(|item| item.at == At(DAY_90)), "{first:?}");

    // The next run of the same handle, then one after a restart.
    calendar.0.store(DAY_90 + DAY, SeqCst);
    live.say("day 91", Delivery::Immediate).await.unwrap();
    through_end(&mut events).await;
    live.close().await.unwrap();
    calendar.0.store(DAY_90 + 2 * DAY, SeqCst);
    let live = app()
        .open(key(), opening(), How::Resume, None)
        .await
        .unwrap();
    let mut events = live.events();
    live.say("day 92", Delivery::Immediate).await.unwrap();
    through_end(&mut events).await;
    live.close().await.unwrap();

    let all = items(&db).await;
    let mut days: Vec<_> = all.iter().map(|item| item.at.0).collect();
    assert!(days.is_sorted());
    days.dedup();
    assert_eq!(days, [DAY_90, DAY_90 + DAY, DAY_90 + 2 * DAY]);
    assert_eq!(
        *heard.lock().unwrap(),
        [vec![], vec!["day 90".to_owned()], vec!["day 91".to_owned()]]
    );
    for (source, _) in db.ended(&key().owner).await.unwrap() {
        let stretch = db.stretch(&key().owner, &source).await.unwrap().unwrap();
        assert!(stretch.lines.iter().all(|l| l.utc_offset_min == Some(0)));
    }
    // What a model call took is a measurement and stays real.
    let real = now();
    let compared = psys_runtime::compact::compare::record(&all, &[]);
    assert_eq!((compared.stall_ms, compared.unmeasured), (0, 3));
    for item in all {
        if let Entry::Used(receipt) = item.event {
            assert!(receipt.sent_ms <= real && real - receipt.sent_ms < DAY);
        }
    }
}

fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    since.as_millis() as u64
}

#[tokio::test]
async fn without_a_host_clock_a_conversation_is_recorded_in_real_time() {
    let dir = tempfile::tempdir().unwrap();
    let before = now();
    let live = runtime(&dir, automatic(reply))
        .open(key(), opening(), How::Create, None)
        .await
        .unwrap();
    let mut events = live.events();
    live.say("first", Delivery::Immediate).await.unwrap();
    through_end(&mut events).await;
    live.close().await.unwrap();
    let after = now();
    let saved = psys_session_journal::Session::open(
        key(),
        RunId(1),
        &Gate::new(Box::new(Deny)),
        FileStore::open(dir.path().join(key().name)).unwrap(),
    )
    .await
    .unwrap();
    for item in saved.items().unwrap() {
        assert!((before..=after).contains(&item.at.0));
    }
}

#[tokio::test(start_paused = true)]
async fn a_day_that_passes_on_the_host_clock_does_not_shorten_a_retry() {
    let dir = tempfile::tempdir().unwrap();
    let model = automatic(|turn| match turn {
        1 => vec![Err(ModelError::Later {
            after_ms: Some(3000),
        })],
        _ => reply(turn),
    });
    let calendar = Calendar::new();
    let app = || {
        let mut parts = parts_with_store(&dir, model.clone(), paused::PausedStore);
        parts.plugs = Dispatcher::with_clock(Plugs::default(), calendar.clone()).unwrap();
        Icarus::new(parts)
    };
    let live = app()
        .open(key(), opening(), How::Create, None)
        .await
        .unwrap();
    let mut events = live.events();
    live.say("first", Delivery::Immediate).await.unwrap();
    assert_eq!(next_retry(&mut events).await, 3000);
    live.close().await.unwrap();

    calendar.0.fetch_add(DAY, SeqCst);
    let start = tokio::time::Instant::now();
    let live = app()
        .open(key(), opening(), How::Resume, None)
        .await
        .unwrap();
    through_end(&mut live.events()).await;
    assert_eq!(start.elapsed(), Duration::from_secs(3));
    live.close().await.unwrap();
    assert_eq!(model.sent.lock().unwrap().len(), 2);
}
