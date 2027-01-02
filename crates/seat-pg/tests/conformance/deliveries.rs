// SPDX-License-Identifier: AGPL-3.0-only
//! The recovery ledger and a folder of deliveries, without a database. The folder
//! comes back from a copy and the ledger does not.
use psys_backend::{
    Error, Restored,
    channel::{Channels, Outbound, Place, Sends},
    delivery::{Deliveries, Found, Receipt, Sent, State},
    store::SharedStore,
};
use psys_ledger_pg::LedgerAttempts;
use psys_outlets::{BoxFuture, rows::Settle};
use psys_storage::recovery::Ledger;
use psys_types::At;
use std::{
    fs,
    sync::{Arc, Mutex},
};

const SENT: At = At(1_000);
const DUE: u64 = 61_000;

/// A messenger that answers by the ID at first, and takes everything once it is `well`.
#[derive(Default)]
struct Post {
    well: Mutex<bool>,
    asked: Mutex<Vec<String>>,
}

fn receipt(id: &str) -> Receipt {
    Receipt {
        message: format!("post-{id}"),
        at_ms: 7,
    }
}

impl Sends for Post {
    fn name(&self) -> &str {
        "post"
    }
    fn send<'a>(&'a self, id: &'a str, _: &'a Outbound) -> BoxFuture<'a, Sent> {
        Box::pin(async move {
            self.asked.lock().unwrap().push(id.into());
            let reason = "not now".into();
            let refused = |reason, retry_after_ms| Sent::Refused {
                reason,
                retry_after_ms,
            };
            match id {
                _ if *self.well.lock().unwrap() => Sent::Delivered(receipt(id)),
                "refused" => refused(reason, None),
                "busy" => refused(reason, Some(60_000)),
                "lost" => Sent::Unknown { reason },
                _ => Sent::Delivered(receipt(id)),
            }
        })
    }
    fn look_up<'a>(&'a self, _: &'a str, _: &'a Outbound) -> BoxFuture<'a, Found> {
        Box::pin(async { Found::Unknown })
    }
}

#[tokio::test]
async fn an_older_folder_sends_only_what_the_ledger_lets_out() {
    let dir = tempfile::tempdir().unwrap();
    let (folder, copy) = (dir.path().join("rows"), dir.path().join("copy"));
    let mut log = Ledger::create(dir.path()).unwrap();
    let open = |log: &Ledger| {
        let attempts = LedgerAttempts::new(log.clone(), "one");
        SharedStore::at(folder.clone()).with_attempts(Arc::new(attempts))
    };
    let post = Arc::new(Post::default());
    let mut channels = Channels::default();
    channels.add_sender(post.clone()).unwrap();
    let place = Place {
        channel: "post".into(),
        room: "harbour".into(),
        topic: None,
    };
    let message = Outbound::text(place, "Low tide at six");
    let ids = ["refused", "busy", "lost", "sent"];

    let store = open(&log);
    for id in ids {
        let ledger = Deliveries::new(&store);
        ledger.enqueue(id, &message, SENT).await.unwrap();
    }
    fs::create_dir(&copy).unwrap();
    fs::copy(folder.join("log.jsonl"), copy.join("log.jsonl")).unwrap();
    for id in ids {
        channels.deliver(&store, id, &|| SENT).await.unwrap();
    }
    *post.well.lock().unwrap() = true;

    // The same old copy comes back twice, each time later and for a new program.
    for now in [At(10_000), At(DUE - 1)] {
        fs::copy(copy.join("log.jsonl"), folder.join("log.jsonl")).unwrap();
        log = Ledger::open(dir.path(), log.checkpoint().unwrap()).unwrap();
        let store = open(&log);
        let ledger = Deliveries::new(&store);
        Restored.settle(&store, now).await.unwrap();
        for id in ids {
            let sent = channels.deliver(&store, id, &|| now).await;
            let state = ledger.get(id).await.unwrap().unwrap().state;
            match id {
                "refused" => assert!(matches!(state, State::Failed { retry_ms: None, .. })),
                "busy" => assert_eq!(sent, Err(Error::NotYet(DUE))),
                "lost" => assert!(matches!(state, State::Uncertain { .. })),
                _ => assert_eq!(state, State::Delivered(receipt(id))),
            }
        }
        assert_eq!(*post.asked.lock().unwrap(), ids);
    }
    let store = open(&log);
    let busy = channels.deliver(&store, "busy", &|| At(DUE)).await.unwrap();
    assert_eq!(busy.state, State::Delivered(receipt("busy")));
    assert_eq!(busy.attempts, 2);
}

#[tokio::test]
async fn an_id_keeps_its_content_in_the_ledger_when_the_folder_goes_back() {
    let dir = tempfile::tempdir().unwrap();
    let log = Ledger::create(dir.path()).unwrap();
    let open = |rows: &str| {
        let attempts = LedgerAttempts::new(log.clone(), "one");
        SharedStore::at(dir.path().join(rows)).with_attempts(Arc::new(attempts))
    };
    let post = Arc::new(Post::default());
    let mut channels = Channels::default();
    channels.add_sender(post.clone()).unwrap();
    let to = |room: &str, text: &str| {
        let (channel, room) = ("post".into(), room.into());
        let place = Place {
            channel,
            room,
            topic: None,
        };
        Outbound::text(place, text)
    };
    let first = to("harbour", "Low tide at six");
    let store = open("before");
    Deliveries::new(&store)
        .enqueue("trip", &first, SENT)
        .await
        .unwrap();
    channels.deliver(&store, "trip", &|| SENT).await.unwrap();

    let store = open("restored");
    let ledger = Deliveries::new(&store);
    for other in [to("office", "Low tide at six"), to("harbour", "High tide")] {
        let reused = ledger.enqueue("trip", &other, At(10_000)).await;
        assert_eq!(reused, Err(Error::ReusedId));
    }
    ledger.enqueue("trip", &first, At(10_000)).await.unwrap();
    let same = channels
        .deliver(&store, "trip", &|| At(10_000))
        .await
        .unwrap();
    assert_eq!(same.state, State::Delivered(receipt("trip")));
    assert_eq!(*post.asked.lock().unwrap(), ["trip"]);

    // An entry from before the ledger kept the content still counts as it did.
    let old = LedgerAttempts::new(log.clone(), "one").key("old");
    log.dispatch(&old, || Ok(())).unwrap();
    ledger.enqueue("old", &first, At(10_000)).await.unwrap();
    let old = channels
        .deliver(&store, "old", &|| At(10_000))
        .await
        .unwrap();
    assert!(matches!(old.state, State::Delivered(_)));
    assert_eq!(post.asked.lock().unwrap().len(), 1);
}
