// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use psyche_cognition::moirai::{Recall, Remember};
use psyche_outlets::commit::RecordReader;
use psyche_outlets::{
    At, BoxFuture, Cancel, Owner,
    commit::Commit,
    outlets::{Cx, Heard, HeardIn, Note, Plug, Plugs, Seen, SourceRef},
    past::{By, Line, What},
};
use psyche_runtime::{
    SessionSeat,
    drive::seat::FileSeat,
    host::{
        dispatch::Dispatcher,
        graph::{GraphIndex, GraphRecall, RecordLinks},
    },
};
use psyche_seat_pg::{PostgresSeat, local_config};
use std::{env, future::pending, sync::Arc, time::Duration};
use tokio::{sync::mpsc, time::timeout};

#[derive(Clone, Copy)]
enum Reply {
    Current,
    Stale,
    Offline,
    Late,
}

#[derive(Debug, PartialEq)]
enum Event {
    Checked(Owner, Vec<String>),
    Rebuilding(Owner, Vec<RecordLinks>),
}

struct Graph(Reply, mpsc::UnboundedSender<Event>);

impl GraphIndex for Graph {
    fn revisions<'a>(
        &'a self,
        owner: &'a Owner,
        ids: &'a [&'a str],
    ) -> BoxFuture<'a, Option<Vec<u64>>> {
        Box::pin(async move {
            self.1
                .send(Event::Checked(
                    owner.clone(),
                    ids.iter().map(|s| s.to_string()).collect(),
                ))
                .unwrap();
            match self.0 {
                Reply::Current => Some(vec![7, 1]),
                Reply::Stale => Some(vec![6, 1]),
                Reply::Offline => None,
                Reply::Late => pending().await,
            }
        })
    }

    fn rebuild<'a>(&'a self, owner: &'a Owner, links: Vec<RecordLinks>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            self.1
                .send(Event::Rebuilding(owner.clone(), links))
                .unwrap();
            pending().await
        })
    }
}

fn owner(person: &str) -> Owner {
    Owner::new("product", person, "agent").unwrap()
}

fn source(id: &str, revision: u64) -> SourceRef {
    SourceRef {
        id: id.into(),
        revision,
    }
}

fn links(record: &str, id: &str) -> RecordLinks {
    RecordLinks {
        record: source(record, 1),
        from: vec![source(id, 7)],
    }
}

async fn seed(seat: Arc<dyn Commit>) {
    seat.start("moirai").await.unwrap();
    let remember = Remember::new(seat);
    for (person, id, text) in [
        ("one", "a", "I prefer mint tea."),
        ("one", "b", "I take the bus."),
        ("two", "c", "I prefer black tea."),
    ] {
        let line = Line {
            source: source(id, 7),
            of: None,
            at: At(1),
            utc_offset_min: None,
            what: What::Said {
                by: By::Person,
                text: text.into(),
            },
        };
        remember
            .keep(&owner(person), &line, text, line.at)
            .await
            .unwrap();
    }
}

fn question(person: &str, session: &str) -> HeardIn {
    HeardIn {
        owner: owner(person),
        session: session.into(),
        words: "Which tea?".into(),
    }
}

async fn hear(dispatcher: &Dispatcher, session: &str) -> Vec<(String, Note)> {
    let result = dispatcher
        .heard(question("one", session), &Cancel::default())
        .await;
    assert!(result.failures.is_empty(), "{:?}", result.failures);
    result.value
}

async fn event(events: &mut mpsc::UnboundedReceiver<Event>) -> Event {
    timeout(Duration::from_secs(2), events.recv())
        .await
        .unwrap()
        .unwrap()
}

fn indexed(
    primary: Recall,
    reader: Arc<dyn RecordReader>,
    reply: Reply,
) -> (GraphRecall, mpsc::UnboundedReceiver<Event>) {
    let (tx, events) = mpsc::unbounded_channel();
    let graph = Arc::new(Graph(reply, tx));
    (
        GraphRecall::new(Box::new(primary), reader, "moirai", graph),
        events,
    )
}

fn dispatch(recall: impl Plug<Heard> + 'static) -> Dispatcher {
    let mut plugs = Plugs::default();
    plugs.heard.push(Box::new(recall));
    psyche_cognition::moirai::require(&mut plugs);
    Dispatcher::new(plugs).unwrap()
}

async fn compare(seat: Arc<dyn SessionSeat>, reader: Arc<dyn Commit>) {
    seed(seat.clone()).await;
    let expected = hear(&dispatch(Recall::new(seat.clone())), "baseline").await;
    assert_eq!(expected.len(), 1);
    let (name, note) = &expected[0];
    assert_eq!(name, "moirai.heard");
    assert_eq!(note.seen, Seen::ModelOnly);
    assert!(note.text.contains("mint tea"));
    assert_eq!(note.from, [source("a", 7), source("record:1", 1)]);

    for reply in [Reply::Current, Reply::Stale, Reply::Offline, Reply::Late] {
        let (recall, mut events) = indexed(Recall::new(seat.clone()), reader.clone(), reply);
        let dispatcher = dispatch(recall);
        assert_eq!(hear(&dispatcher, "first").await, expected);
        assert_eq!(
            event(&mut events).await,
            Event::Checked(owner("one"), vec!["a".into(), "record:1".into()])
        );
        if matches!(reply, Reply::Current) {
            drop(dispatcher);
            assert_eq!(
                timeout(Duration::from_secs(2), events.recv())
                    .await
                    .unwrap(),
                None
            );
            continue;
        }
        // The rebuild includes the unqueried bus record, excludes the other owner,
        // and cannot finish before the next session receives the same evidence.
        assert_eq!(
            event(&mut events).await,
            Event::Rebuilding(
                owner("one"),
                vec![links("record:1", "a"), links("record:2", "b")]
            )
        );
        assert_eq!(hear(&dispatcher, "next").await, expected);
        assert!(events.try_recv().is_err());
    }

    // The graph still offers the old revisions after withdrawal.
    seat.withdraw_source("a").await.unwrap();
    let (recall, mut events) = indexed(Recall::new(seat), reader, Reply::Current);
    assert!(hear(&dispatch(recall), "after withdrawal").await.is_empty());
    assert_eq!(
        event(&mut events).await,
        Event::Checked(owner("one"), vec![])
    );
    assert_eq!(
        event(&mut events).await,
        Event::Rebuilding(owner("one"), vec![links("record:2", "b")])
    );
}

#[tokio::test]
async fn graph_loss_preserves_moirai_evidence() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("seat");
    compare(
        Arc::new(FileSeat::open(&path).unwrap()),
        Arc::new(FileSeat::open(&path).unwrap()),
    )
    .await;
}

#[tokio::test]
#[ignore = "requires an isolated local PostgreSQL test database"]
async fn graph_loss_preserves_postgres_evidence() {
    let setting = ["host", "user", "dbname", "port"]
        .into_iter()
        .zip(["PGHOST", "PGUSER", "PGDATABASE", "PGPORT"])
        .map(|(key, var)| format!("{key}={}", env::var(var).expect(var)))
        .collect::<Vec<_>>()
        .join(" ");
    let (config, _) = local_config(&setting).unwrap();
    let seat = PostgresSeat::open_journal(config.clone(), None)
        .await
        .unwrap();
    let reader = PostgresSeat::open_journal(config, seat.journal().cloned())
        .await
        .unwrap();
    compare(Arc::new(seat), Arc::new(reader)).await;
}

fn context() -> Cx {
    Cx {
        now: At(1),
        deadline: At(1501),
        utc_offset_min: None,
        cancel: Cancel::default(),
    }
}

#[tokio::test(start_paused = true)]
async fn blocked_repairs_coalesce_by_owner_and_expire() {
    let dir = tempfile::tempdir().unwrap();
    let seat = Arc::new(FileSeat::open(dir.path().join("seat")).unwrap());
    seed(seat.clone()).await;
    let (recall, mut events) = indexed(Recall::new(seat.clone()), seat, Reply::Offline);
    for (person, session) in [("one", "first"), ("two", "other"), ("one", "retry")] {
        let notes = recall
            .at(&question(person, session), &context())
            .await
            .unwrap();
        assert_eq!(notes.len(), 1);
        assert!(matches!(event(&mut events).await, Event::Checked(who, _) if who == owner(person)));
        assert!(
            matches!(event(&mut events).await, Event::Rebuilding(who, _) if who == owner(person))
        );
        recall
            .at(&question(person, "again"), &context())
            .await
            .unwrap();
        tokio::task::yield_now().await;
        assert!(events.try_recv().is_err());
        if person == "two" {
            tokio::time::advance(Duration::from_secs(30)).await;
            tokio::task::yield_now().await;
        }
    }
}

#[tokio::test]
async fn primary_failure_reaches_the_caller_without_consulting_the_graph() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("seat");
    let seat = Arc::new(FileSeat::open(&path).unwrap());
    let primary = Recall::new(seat.clone());
    std::fs::remove_file(&path).unwrap();
    let input = question("one", "failed");
    let expected = Plug::<Heard>::at(&primary, &input, &context())
        .await
        .unwrap_err();
    let (recall, mut events) = indexed(primary, seat, Reply::Current);
    assert_eq!(recall.at(&input, &context()).await.unwrap_err(), expected);
    drop(recall);
    assert_eq!(events.recv().await, None);
}
