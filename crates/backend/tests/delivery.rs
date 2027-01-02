// SPDX-License-Identifier: AGPL-3.0-only
//! What the outside world receives, counted there and not in the ledger.
use psys_backend::{
    Error,
    channel::{self, Author, Batch, Channels, Inbound, Outbound, Place, Receives, Sends},
    delivery::{Deliveries, Found, Receipt, Sent, State},
    store::{Change, FileStore, Row, RowError, Store},
};
use psys_outlets::BoxFuture;
use psys_types::At;
use rusqlite::{Connection, OptionalExtension, params};
use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

const NOW: At = At(1_000);

fn place(topic: Option<&str>) -> Place {
    Place {
        channel: "post".into(),
        room: "harbour".into(),
        topic: topic.map(Into::into),
    }
}

fn receipt(id: &str) -> Receipt {
    Receipt {
        message: format!("post-{id}"),
        at_ms: 5,
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Line {
    Good,
    /// The message arrives and the confirmation does not.
    LosesReply,
    /// The connection breaks before the message arrives.
    LosesMessage,
    Busy,
    Refuses,
    /// The program ends during the call.
    Hangs,
}

/// A messenger. `arrived` is what a person there would see.
struct Post {
    line: Mutex<Line>,
    arrived: Mutex<Vec<(String, Outbound)>>,
    can_look: bool,
    waiting: Mutex<Vec<Inbound>>,
}

impl Post {
    fn new(line: Line, can_look: bool) -> Arc<Self> {
        Arc::new(Self {
            line: Mutex::new(line),
            arrived: Mutex::default(),
            can_look,
            waiting: Mutex::default(),
        })
    }
    fn turn(&self, line: Line) {
        *self.line.lock().unwrap() = line;
    }
    fn count(&self) -> usize {
        self.arrived.lock().unwrap().len()
    }
}

impl Sends for Post {
    fn name(&self) -> &str {
        "post"
    }
    fn send<'a>(&'a self, id: &'a str, message: &'a Outbound) -> BoxFuture<'a, Sent> {
        Box::pin(async move {
            let line = *self.line.lock().unwrap();
            if matches!(line, Line::Good | Line::LosesReply | Line::Hangs) {
                let item = (id.to_owned(), message.clone());
                self.arrived.lock().unwrap().push(item);
            }
            match line {
                Line::Good => Sent::Delivered(receipt(id)),
                Line::LosesReply | Line::LosesMessage => Sent::Unknown {
                    reason: "no answer".into(),
                },
                Line::Busy => Sent::Refused {
                    reason: "busy".into(),
                    retry_after_ms: Some(500),
                },
                Line::Refuses => Sent::Refused {
                    reason: "no such room".into(),
                    retry_after_ms: None,
                },
                Line::Hangs => std::future::pending().await,
            }
        })
    }
    fn look_up<'a>(&'a self, id: &'a str, _: &'a Outbound) -> BoxFuture<'a, Found> {
        Box::pin(async move {
            let arrived = self.arrived.lock().unwrap();
            match (self.can_look, arrived.iter().any(|(sent, _)| sent == id)) {
                (false, _) => Found::Unknown,
                (true, true) => Found::Delivered(receipt(id)),
                (true, false) => Found::Absent,
            }
        })
    }
}

impl Receives for Post {
    fn name(&self) -> &str {
        "post"
    }
    fn receive<'a>(&'a self, cursor: Option<&'a str>) -> BoxFuture<'a, Result<Batch, String>> {
        Box::pin(async move {
            let from: usize = cursor.map_or(Ok(0), str::parse).map_err(|_| "bad cursor")?;
            let waiting = self.waiting.lock().unwrap();
            Ok(Batch {
                messages: waiting[from..].to_vec(),
                cursor: Some(waiting.len().to_string()),
            })
        })
    }
}

fn channels(post: &Arc<Post>) -> Channels {
    let mut channels = Channels::default();
    channels.add_sender(post.clone()).unwrap();
    channels.add_receiver(post.clone()).unwrap();
    channels
}

async fn queued(store: &dyn Store, id: &str) {
    let message = Outbound::text(place(None), "The tide turns at six.");
    Deliveries::new(store)
        .enqueue(id, &message, NOW)
        .await
        .unwrap();
}

#[tokio::test]
async fn one_id_is_one_message() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileStore::open(dir.path()).unwrap();
    let post = Post::new(Line::Good, true);
    let channels = channels(&post);
    for _ in 0..3 {
        queued(&store, "report-1").await;
        let sent = channels.deliver(&store, "report-1", &|| NOW).await.unwrap();
        assert_eq!(sent.state, State::Delivered(receipt("report-1")));
        assert_eq!(sent.message, None, "the ledger keeps no second copy");
    }
    assert_eq!(post.count(), 1);
    let ledger = Deliveries::new(&store);
    let other = Outbound::text(place(None), "Something else");
    let reused = ledger.enqueue("report-1", &other, NOW).await;
    assert_eq!(reused, Err(Error::ReusedId));

    // The provider confirms again, with other details. The first receipt stays.
    let again = Sent::Delivered(receipt("other"));
    let settled = ledger.settle("report-1", 1, again, NOW).await.unwrap();
    assert_eq!(settled.state, State::Delivered(receipt("report-1")));
    assert_eq!(ledger.notices().await.unwrap().len(), 1);
}

#[tokio::test]
async fn a_crash_while_sending_is_looked_up_before_any_retry() {
    for (line, arrived) in [(Line::Hangs, true), (Line::LosesMessage, false)] {
        let dir = tempfile::tempdir().unwrap();
        let post = Post::new(line, true);
        let channels = channels(&post);
        {
            let store = FileStore::open(dir.path()).unwrap();
            queued(&store, "a").await;
            let sending = channels.deliver(&store, "a", &|| NOW);
            let cut = std::time::Duration::from_millis(20);
            let _ = tokio::time::timeout(cut, sending).await;
        }
        let store = FileStore::open(dir.path()).unwrap();
        let ledger = Deliveries::new(&store);
        let unknown = ledger.recover(NOW).await.unwrap();
        assert_eq!(unknown.len(), 1);
        assert_eq!(ledger.claim("a", NOW).await, Err(Error::CheckFirst));

        post.turn(Line::Good);
        let done = channels.deliver(&store, "a", &|| NOW).await.unwrap();
        assert_eq!(done.state, State::Delivered(receipt("a")));
        assert_eq!(post.count(), 1);
        assert_eq!(done.attempts, if arrived { 1 } else { 2 });
    }
}

#[tokio::test]
async fn nobody_can_tell_so_a_person_decides() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileStore::open(dir.path()).unwrap();
    let post = Post::new(Line::LosesReply, false);
    let channels = channels(&post);
    let ledger = Deliveries::new(&store);
    for id in ["a", "b"] {
        queued(&store, id).await;
        for _ in 0..3 {
            let sent = channels.deliver(&store, id, &|| NOW).await.unwrap();
            assert!(matches!(sent.state, State::Uncertain { .. }));
        }
    }
    assert_eq!(post.count(), 2, "no blind retry");
    ledger.give_up("a", NOW).await.unwrap();
    ledger.accept_duplicate("b", NOW).await.unwrap();
    post.turn(Line::Good);
    channels.deliver(&store, "b", &|| NOW).await.unwrap();
    assert_eq!(post.count(), 3);
    assert_eq!(ledger.open().await.unwrap(), []);
    // Neither shortcut exists for a delivery with a known result.
    assert!(ledger.accept_duplicate("b", NOW).await.is_err());

    // Proof that arrives after all corrects the end and tells the journal again.
    let failed = ledger.notices().await.unwrap().remove(0);
    assert!(failed.end.is_err());
    let late = Sent::Delivered(receipt("a"));
    ledger.settle("a", 1, late, NOW).await.unwrap();
    ledger.noted(&failed).await.unwrap();
    let notices = ledger.notices().await.unwrap();
    assert_eq!(notices[0].end, Ok(receipt("a")));
    // A journal with a unique key takes both, the failure and its correction.
    assert_ne!(notices[0].key, failed.key);
    assert_eq!(notices[0].delivery, failed.delivery);
}

#[tokio::test]
async fn a_refusal_waits_or_ends() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileStore::open(dir.path()).unwrap();
    let post = Post::new(Line::Busy, true);
    let channels = channels(&post);
    queued(&store, "a").await;
    channels.deliver(&store, "a", &|| NOW).await.unwrap();
    let early = channels.deliver(&store, "a", &|| At(NOW.0 + 499)).await;
    assert_eq!(early, Err(Error::NotYet(1_500)));
    post.turn(Line::Refuses);
    let end = channels.deliver(&store, "a", &|| At(1_500)).await.unwrap();
    assert!(matches!(end.state, State::Failed { retry_ms: None, .. }));
    let ledger = Deliveries::new(&store);
    assert_eq!(ledger.claim("a", At(9_999)).await, Err(Error::Finished));
    let notice = ledger.notices().await.unwrap().remove(0);
    assert_eq!(notice.end, Err("no such room".into()));

    // An ID is free again only after the journal has the end.
    ledger.forget(At(u64::MAX), |_| true).await.unwrap();
    assert!(ledger.get("a").await.unwrap().is_some());
    ledger.noted(&notice).await.unwrap();
    ledger.forget(At(u64::MAX), |_| true).await.unwrap();
    assert!(ledger.get("a").await.unwrap().is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn only_one_sender_gets_the_attempt() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(FileStore::open(dir.path()).unwrap());
    let post = Post::new(Line::Good, true);
    let channels = Arc::new(channels(&post));
    queued(store.as_ref(), "a").await;
    let tasks: Vec<_> = (0..8)
        .map(|_| {
            let (store, channels) = (store.clone(), channels.clone());
            tokio::spawn(async move { channels.deliver(store.as_ref(), "a", &|| NOW).await })
        })
        .collect();
    for task in tasks {
        let result = task.await.unwrap();
        let fine = matches!(result, Ok(_) | Err(Error::InFlight | Error::Finished));
        assert!(fine, "{result:?}");
    }
    assert_eq!(post.count(), 1);
}

fn said(id: &str, topic: Option<&str>, author: &str, text: &str) -> Inbound {
    Inbound {
        id: id.into(),
        place: place(topic),
        author: Author {
            id: author.into(),
            name: author.into(),
            automated: false,
        },
        text: text.into(),
        attachments: vec![],
        reply_to: None,
        sent_ms: 1,
    }
}

#[tokio::test]
async fn messages_come_in_once_stay_in_their_topic_and_pass_the_filter() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileStore::open(dir.path()).unwrap();
    let post = Post::new(Line::Good, true);
    let mut channels = channels(&post);
    assert!(
        channels.add_sender(post.clone()).is_err(),
        "a name is taken once"
    );
    channels.add_filter(|message| message.author.id != "stranger");
    channels.add_filter(|message| !message.text.contains("#private"));
    post.waiting.lock().unwrap().extend([
        said("1", Some("boats"), "mara", "Is the ferry in?"),
        said("2", None, "stranger", "Buy this"),
        said("3", None, "mara", "my code #private"),
        said("4", None, "mara", "Good morning"),
    ]);
    assert_eq!(channels.pull(&store, "post", NOW).await.unwrap(), 2);
    assert_eq!(channels.pull(&store, "post", NOW).await.unwrap(), 0);
    let raw = std::fs::read_to_string(dir.path().join("log.jsonl")).unwrap();
    assert!(!raw.contains("#private") && !raw.contains("Buy this"));

    // The provider pushes one again, before and after the product handled it.
    let repeat = Batch {
        messages: vec![said("1", Some("boats"), "mara", "Is the ferry in?")],
        cursor: None,
    };
    let waiting = channel::waiting(&store).await.unwrap();
    assert_eq!(waiting.len(), 2);
    assert_eq!(
        channels.accept(&store, "post", &repeat, NOW).await.unwrap(),
        0
    );
    for message in &waiting {
        let answer = Outbound::text(message.place.clone(), "Yes");
        let id = format!("answer-{}", message.id);
        Deliveries::new(&store)
            .enqueue(&id, &answer, NOW)
            .await
            .unwrap();
        channels.deliver(&store, &id, &|| NOW).await.unwrap();
        channel::handled(&store, "post", &message.id).await.unwrap();
    }
    assert_eq!(
        channels.accept(&store, "post", &repeat, NOW).await.unwrap(),
        0
    );
    assert_eq!(channel::waiting(&store).await.unwrap(), []);
    let topics: Vec<_> = post
        .arrived
        .lock()
        .unwrap()
        .iter()
        .map(|(_, m)| m.place.topic.clone())
        .collect();
    assert_eq!(topics, [Some("boats".into()), None]);

    let mut elsewhere = said("9", None, "mara", "hi");
    elsewhere.place.channel = "mail".into();
    let foreign = Batch {
        messages: vec![elsewhere],
        cursor: None,
    };
    assert!(
        channels
            .accept(&store, "post", &foreign, NOW)
            .await
            .is_err()
    );
    let lost = Outbound::text(
        Place {
            channel: "mail".into(),
            ..place(None)
        },
        "hi",
    );
    Deliveries::new(&store)
        .enqueue("lost", &lost, NOW)
        .await
        .unwrap();
    let missing = channels.deliver(&store, "lost", &|| NOW).await;
    assert_eq!(missing, Err(Error::NoChannel("mail".into())));
}

/// A product's own database with its journal. As a [`Store`] it works inside
/// whatever transaction the product has open.
struct Product(Mutex<Connection>);

impl Product {
    fn open(path: &Path) -> Self {
        let db = Connection::open(path).unwrap();
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS parts(key TEXT PRIMARY KEY, version INTEGER, body TEXT);
             CREATE TABLE IF NOT EXISTS journal(line TEXT);
             CREATE TABLE IF NOT EXISTS receipts(id TEXT PRIMARY KEY);",
        )
        .unwrap();
        Self(Mutex::new(db))
    }
    fn run(&self, sql: &str) {
        self.0.lock().unwrap().execute_batch(sql).unwrap();
    }
    fn journal(&self, line: &str) {
        let db = self.0.lock().unwrap();
        db.execute("INSERT INTO journal VALUES (?1)", [line])
            .unwrap();
    }
    fn lines(&self) -> Vec<String> {
        let db = self.0.lock().unwrap();
        let mut all = db
            .prepare("SELECT line FROM journal ORDER BY rowid")
            .unwrap();
        let rows = all.query_map([], |row| row.get(0)).unwrap();
        rows.map(Result::unwrap).collect()
    }
}

fn lost(error: rusqlite::Error) -> RowError {
    RowError::Unsure(error.to_string())
}

impl Store for Product {
    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<Row>, RowError>> {
        Box::pin(async move {
            let db = self.0.lock().unwrap();
            db.query_row(
                "SELECT version, body FROM parts WHERE key=?1",
                [key],
                |row| {
                    let version = row.get::<_, i64>(0)?.unsigned_abs();
                    Ok(Row {
                        version,
                        body: row.get(1)?,
                    })
                },
            )
            .optional()
            .map_err(lost)
        })
    }
    fn scan<'a>(&'a self, prefix: &'a str) -> BoxFuture<'a, Result<Vec<(String, Row)>, RowError>> {
        Box::pin(async move {
            let db = self.0.lock().unwrap();
            let sql = "SELECT key, version, body FROM parts WHERE substr(key,1,length(?1))=?1 ORDER BY key";
            let mut rows = db.prepare(sql).map_err(lost)?;
            let rows = rows.query_map([prefix], |row| {
                let version = row.get::<_, i64>(1)?.unsigned_abs();
                Ok((
                    row.get(0)?,
                    Row {
                        version,
                        body: row.get(2)?,
                    },
                ))
            });
            rows.map_err(lost)?.collect::<Result<_, _>>().map_err(lost)
        })
    }
    fn commit(&self, changes: Vec<Change>) -> BoxFuture<'_, Result<(), RowError>> {
        Box::pin(async move {
            let db = self.0.lock().unwrap();
            db.execute_batch("SAVEPOINT part").map_err(lost)?;
            for change in changes {
                let version = i64::try_from(change.expect).unwrap();
                let done = match (change.expect, change.body) {
                    (0, Some(body)) => db.execute(
                        "INSERT INTO parts VALUES (?1,1,?2) ON CONFLICT DO NOTHING",
                        params![change.key, body],
                    ),
                    (_, Some(body)) => db.execute(
                        "UPDATE parts SET version=version+1, body=?3 WHERE key=?1 AND version=?2",
                        params![change.key, version, body],
                    ),
                    (_, None) => db.execute(
                        "DELETE FROM parts WHERE key=?1 AND version=?2",
                        params![change.key, version],
                    ),
                };
                if done.map_err(lost)? != 1 {
                    db.execute_batch("ROLLBACK TO part; RELEASE part")
                        .map_err(lost)?;
                    return Err(RowError::Conflict);
                }
            }
            db.execute_batch("RELEASE part").map_err(lost)
        })
    }
    fn durable(&self) -> bool {
        self.0.lock().unwrap().is_autocommit()
    }
}

#[tokio::test]
async fn the_ledger_joins_the_products_own_transaction() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("product.db");
    let message = Outbound::text(place(None), "Goal 7 is done.");
    for (end, kept) in [("", 0), ("ROLLBACK", 0), ("COMMIT", 1)] {
        {
            let product = Product::open(&path);
            product.run("BEGIN IMMEDIATE");
            product.journal("told the keeper about goal 7");
            Deliveries::new(&product)
                .enqueue("goal-7", &message, NOW)
                .await
                .unwrap();
            product.run(end);
            // With no end the program crashes here, and the database rolls back.
        }
        let product = Product::open(&path);
        let ledger = Deliveries::new(&product);
        assert_eq!(product.lines().len(), kept, "{end:?}");
        assert_eq!(ledger.open().await.unwrap().len(), kept, "{end:?}");
    }

    // The receipt and the journal line about it also commit together.
    let post = Post::new(Line::Good, true);
    let channels = channels(&post);
    let product = Product::open(&path);
    // A crash would take back an attempt recorded in an open transaction.
    product.run("BEGIN IMMEDIATE");
    let early = channels.deliver(&product, "goal-7", &|| NOW).await;
    assert_eq!(early, Err(Error::NotDurable));
    assert_eq!(post.count(), 0);
    product.run("ROLLBACK");
    channels.deliver(&product, "goal-7", &|| NOW).await.unwrap();
    for end in ["ROLLBACK", "COMMIT"] {
        product.run("BEGIN IMMEDIATE");
        let ledger = Deliveries::new(&product);
        for notice in ledger.notices().await.unwrap() {
            product.journal(&format!("arrived: {}", notice.delivery));
            ledger.noted(&notice).await.unwrap();
        }
        product.run(end);
    }
    assert_eq!(
        product.lines(),
        ["told the keeper about goal 7", "arrived: goal-7"]
    );
    assert_eq!(Deliveries::new(&product).notices().await.unwrap(), []);
}

#[tokio::test]
async fn an_inbox_of_receipts_survives_a_crash_after_every_step() {
    // The ledger and the journal are two databases that cannot commit together.
    let message = Outbound::text(place(None), "Goal 7 is done.");
    for crash in 0..8 {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("product.db");
        let post = Post::new(Line::Good, true);
        let channels = channels(&post);
        // The first life ends after `crash` steps, the second one completes.
        for budget in [crash, usize::MAX] {
            let product = Product::open(&path);
            let store = FileStore::open(&dir.path().join("ledger")).unwrap();
            let ledger = Deliveries::new(&store);
            let mut left = budget;
            let mut step = || {
                left = left.saturating_sub(1);
                left > 0
            };
            let life = async {
                if product.lines().is_empty() {
                    product.journal("goal-7");
                }
                step().then_some(())?;
                ledger.recover(NOW).await.unwrap();
                step().then_some(())?;
                ledger.enqueue("goal-7", &message, NOW).await.unwrap();
                step().then_some(())?;
                let done = channels.deliver(&store, "goal-7", &|| NOW).await.unwrap();
                assert!(matches!(done.state, State::Delivered(_)));
                step().then_some(())?;
                for notice in ledger.notices().await.unwrap() {
                    step().then_some(())?;
                    product.run(&format!(
                        "BEGIN IMMEDIATE;
                         INSERT INTO journal SELECT 'arrived' WHERE NOT EXISTS
                             (SELECT 1 FROM receipts WHERE id='{0}');
                         INSERT OR IGNORE INTO receipts VALUES ('{0}');
                         COMMIT;",
                        notice.key
                    ));
                    step().then_some(())?;
                    ledger.noted(&notice).await.unwrap();
                }
                Some(())
            };
            let _ = life.await;
        }
        let product = Product::open(&path);
        assert_eq!(
            product.lines(),
            ["goal-7", "arrived"],
            "crash after step {crash}"
        );
        assert_eq!(post.count(), 1, "crash after step {crash}");
        let store = FileStore::open(&dir.path().join("ledger")).unwrap();
        assert_eq!(Deliveries::new(&store).notices().await.unwrap(), []);
    }
}

/// Its first reply comes last, and with less in it.
#[derive(Default)]
struct Overtaken(Mutex<Vec<Option<String>>>);
impl Receives for Overtaken {
    fn name(&self) -> &str {
        "post"
    }
    fn receive<'a>(&'a self, cursor: Option<&'a str>) -> BoxFuture<'a, Result<Batch, String>> {
        Box::pin(async move {
            let asked = {
                let mut asked = self.0.lock().unwrap();
                asked.push(cursor.map(Into::into));
                asked.len()
            };
            if asked == 1 {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            let all = [
                said("1", None, "mara", "one"),
                said("2", None, "mara", "two"),
            ];
            let until = asked.min(2);
            Ok(Batch {
                messages: all[..until].to_vec(),
                cursor: Some(until.to_string()),
            })
        })
    }
}

#[tokio::test]
async fn a_late_reply_does_not_set_the_cursor_back() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileStore::open(dir.path()).unwrap();
    let post = Arc::new(Overtaken::default());
    let mut channels = Channels::default();
    channels.add_receiver(post.clone()).unwrap();
    let pull = || channels.pull(&store, "post", NOW);
    assert_eq!(tokio::join!(pull(), pull()), (Ok(0), Ok(2)));
    pull().await.unwrap();
    assert_eq!(*post.0.lock().unwrap(), [None, None, Some("2".into())]);
}

/// A messenger that takes its time to say that it is busy.
struct Slow(Arc<Mutex<u64>>);

impl Sends for Slow {
    fn name(&self) -> &str {
        "post"
    }
    fn send<'a>(&'a self, _: &'a str, _: &'a Outbound) -> BoxFuture<'a, Sent> {
        Box::pin(async {
            *self.0.lock().unwrap() += 45_000;
            Sent::Refused {
                reason: "too many requests".into(),
                retry_after_ms: Some(60_000),
            }
        })
    }
    fn look_up<'a>(&'a self, _: &'a str, _: &'a Outbound) -> BoxFuture<'a, Found> {
        Box::pin(async { Found::Unknown })
    }
}

#[tokio::test]
async fn a_wait_that_a_channel_asks_for_starts_with_its_answer() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileStore::open(dir.path()).unwrap();
    let time = Arc::new(Mutex::new(NOW.0));
    let mut channels = Channels::default();
    channels.add_sender(Arc::new(Slow(time.clone()))).unwrap();
    queued(&store, "a").await;
    let clock = || At(*time.lock().unwrap());
    let sent = channels.deliver(&store, "a", &clock).await.unwrap();
    let due = NOW.0 + 45_000 + 60_000;
    assert!(
        matches!(sent.state, State::Failed { retry_ms: Some(at), .. } if at == due),
        "{sent:?}"
    );
    assert_eq!(sent.changed_ms, NOW.0 + 45_000);
    let early = channels.deliver(&store, "a", &|| At(due - 1)).await;
    assert_eq!(early, Err(Error::NotYet(due)));
}

#[tokio::test]
async fn forgetting_takes_only_the_ids_that_it_is_for() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileStore::open(dir.path()).unwrap();
    let ledger = Deliveries::new(&store);
    for id in ["report-1", "mail-1"] {
        queued(&store, id).await;
        ledger.cancel(id, NOW).await.unwrap();
    }
    for notice in ledger.notices().await.unwrap() {
        ledger.noted(&notice).await.unwrap();
    }
    let reports = |id: &str| id.starts_with("report-");
    ledger.forget(At(u64::MAX), reports).await.unwrap();
    assert!(ledger.get("report-1").await.unwrap().is_none());
    assert!(ledger.get("mail-1").await.unwrap().is_some());
}
