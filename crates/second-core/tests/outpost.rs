// SPDX-License-Identifier: AGPL-3.0-only
//! This product attaches boats that measure the water on their own computers.
//! The hub and the workers are the shared parts. Only the measuring is its own,
//! and nothing here comes from the first core.
use psys_fleet::{
    BoxFuture,
    http::{HttpLink, serve},
    hub::Hub,
    records::*,
    spool::{Left, Spool},
    sqlite::SqliteLedger,
    tls::Certificate,
    worker::{Ended, Pace, Quit, Runner, Task, Worker, join},
};
use serde_json::json;
use std::{collections::BTreeMap, sync::Arc, time::Duration};
use tokio::{net::TcpListener, sync::watch};

/// The depths, in centimetres, that one boat can reach.
struct Boat(Arc<BTreeMap<String, u32>>);

impl Runner for Boat {
    /// The payload names a berth. At any other the boat waits to be called back.
    fn run(&self, task: Task) -> BoxFuture<'static, Ended> {
        let depth = task.payload.as_str().and_then(|berth| self.0.get(berth));
        let result = depth.map(|depth| json!({ "centimetres": depth }));
        Box::pin(async move {
            if let Some(result) = result {
                return Ended::Finished { ok: true, result };
            }
            task.stopping().await;
            Ended::Terminated(Exit::note("called back"))
        })
    }

    /// A measurement lives inside this process, so nothing outlasts it.
    fn recover(&self, _: Left) -> BoxFuture<'static, Ended> {
        Box::pin(async { Ended::Terminated(Exit::note("the boat was away")) })
    }
}

fn berth(name: &str) -> NewJob {
    NewJob {
        id: name.into(),
        payload: json!(name),
        needs: [("boat".to_owned(), "yes".to_owned())].into(),
        node: None,
        outward: false,
    }
}

async fn wait_for(hub: &Hub, job: &str, shown: Shown) -> Job {
    let mut changes = hub.changes();
    let waited = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            changes.borrow_and_update();
            let job = hub.job(job).await.unwrap();
            if job.shown(hub.policy()) == shown {
                return job;
            }
            changes.changed().await.unwrap();
        }
    });
    waited.await.unwrap_or_else(|_| panic!("{job}: {shown:?}"))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_boat_joins_measures_and_can_be_called_back() {
    let dir = tempfile::tempdir().unwrap();
    let ledger = SqliteLedger::open(&dir.path().join("harbour.db")).unwrap();
    let hub = Arc::new(Hub::new(Arc::new(ledger), Policy::default()));
    hub.wake().await.unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("https://{}", listener.local_addr().unwrap());
    let certificate = Certificate::open(&dir.path().join("harbour.key")).unwrap();
    let pin = certificate.pin().clone();
    let serving = hub.clone();
    tokio::spawn(
        async move { serve(listener, serving, &certificate, std::future::pending()).await },
    );

    let labels = berth("").needs;
    let token = hub.invite(None, labels, 5).await.unwrap().with_pin(&pin);
    let spool = Spool::open(&dir.path().join("boat")).unwrap();
    let link = HttpLink::new(&address, token.pin.as_ref()).unwrap();
    let who = join(&spool, &link, &address, &token, "Heron")
        .await
        .unwrap();
    let boat = Boat(Arc::new([("north".to_owned(), 420)].into()));
    let (quit, asked) = watch::channel(false);
    let worker = Worker::new(spool, Arc::new(link), Arc::new(boat), 2, Pace::default());
    let work = tokio::spawn(worker.work(asked));

    hub.assign(berth("north")).await.unwrap();
    hub.assign(berth("dry")).await.unwrap();
    let north = wait_for(&hub, "north", Shown::Succeeded).await;
    assert_eq!(north.runs[&1].node, who.node);
    assert_eq!(north.result, Some(json!({"centimetres": 420})));

    wait_for(&hub, "dry", Shown::Running).await;
    let asked = hub.stop("dry").await.unwrap();
    assert_eq!(asked.shown(hub.policy()), Shown::Stopping);
    wait_for(&hub, "dry", Shown::Stopped).await;
    quit.send_replace(true);
    assert_eq!(work.await.unwrap(), Ok(Quit::Asked));
}
