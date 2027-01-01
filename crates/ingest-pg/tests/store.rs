// SPDX-License-Identifier: AGPL-3.0-only
//! Runs on a disposable PostgreSQL. Each test makes a database of its own.
use deadpool_postgres::{Manager, Pool};
use psys_ingest::{
    Account, Ask, BoxFuture, Error, Event, File, MessageId, Originals, Page, Query, Read, Reader,
    Room, Sender, Span, State, StoredContent, Taken, collect,
};
use psys_ingest_pg::PgIngest;
use psys_storage::{
    large_files::{Bucket, LargeFiles, Sha256, catalog::Catalog},
    recovery::{Ledger, Plan},
    schema,
};
use std::{
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, Ordering},
    },
    time::SystemTime,
};
use tokio_postgres::{Client, Config, NoTls};

struct Lab {
    admin: Client,
    config: Config,
    database: String,
    folder: tempfile::TempDir,
}

fn unique(prefix: &str) -> String {
    let stamp = SystemTime::UNIX_EPOCH.elapsed().unwrap().as_nanos();
    // Two tests can read the same time.
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let next = NEXT.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}_{}_{stamp}_{next}", std::process::id())
}

async fn connect(config: &Config) -> Client {
    let (client, driver) = config.connect(NoTls).await.expect("disposable PostgreSQL");
    tokio::spawn(driver);
    client
}

fn pool(config: &Config) -> Pool {
    Pool::builder(Manager::new(config.clone(), NoTls))
        .max_size(4)
        .build()
        .unwrap()
}

impl Lab {
    async fn new() -> Self {
        let mut config: Config = std::env::var("PSYCHE_INGEST_TEST_URL")
            .expect("PSYCHE_INGEST_TEST_URL names a disposable PostgreSQL")
            .parse()
            .unwrap();
        let admin = connect(&config).await;
        let database = unique("ingest");
        let sql = format!("CREATE DATABASE {database}");
        admin.batch_execute(&sql).await.unwrap();
        config.dbname(&database);
        Self {
            admin,
            config,
            database,
            folder: tempfile::tempdir().unwrap(),
        }
    }

    fn files(&self) -> Arc<LargeFiles> {
        Arc::new(LargeFiles::built_in(self.folder.path().join("files")))
    }

    async fn store(&self, holder: &str) -> PgIngest {
        PgIngest::open(pool(&self.config), holder, self.files())
            .await
            .unwrap()
    }

    /// The tables that a backup also needs.
    async fn seat(&self) -> Client {
        let mut db = connect(&self.config).await;
        db.batch_execute("CREATE EXTENSION IF NOT EXISTS vector")
            .await
            .unwrap();
        let tx = db.transaction().await.unwrap();
        schema::install(&tx).await.unwrap();
        tx.commit().await.unwrap();
        db
    }

    async fn end(self) {
        let sql = format!("DROP DATABASE {} WITH (FORCE)", self.database);
        self.admin.batch_execute(&sql).await.unwrap();
    }
}

fn account() -> Account {
    Account {
        connector: "post".into(),
        id: "ann@harbor".into(),
    }
}

fn room(id: &str) -> Room {
    Room {
        account: account(),
        id: id.into(),
    }
}

fn message(id: &str, sent_ms: u64, text: &str) -> psys_ingest::Message {
    psys_ingest::Message {
        room: "inbox".into(),
        id: id.into(),
        sent_ms,
        revised_ms: None,
        sender: Sender {
            id: "bo".into(),
            name: Some("Bo".into()),
        },
        text: text.into(),
        reply_to: None,
        files: Vec::new(),
        raw: Some(format!("raw {text}")),
    }
}

fn dated(id: &str, revised_ms: u64, text: &str) -> Event {
    let mut message = message(id, 10, text);
    message.revised_ms = Some(revised_ms);
    Event::Message(message)
}

fn gone(id: &str, at_ms: Option<u64>) -> Event {
    Event::Deleted {
        room: "inbox".into(),
        id: id.into(),
        at_ms,
    }
}

fn covered(room: &str, from_ms: u64, to_ms: u64) -> Event {
    Event::Covered {
        room: room.into(),
        from_ms,
        to_ms,
    }
}

/// One round from wherever the cursor is.
async fn keep(store: &PgIngest, events: Vec<Event>, now_ms: u64) -> Result<Taken, Error> {
    let account = account();
    let ask = Ask {
        cursor: store.cursor(&account).await?,
        excluded: store.excluded(&account).await?,
    };
    let next = ask
        .cursor
        .as_ref()
        .map_or(1, |c| c.parse::<u64>().unwrap() + 1);
    let read = Read {
        events,
        cursor: Some(next.to_string()),
        ..Read::default()
    };
    store.take(&account, &ask, &read, now_ms).await
}

fn taken(added: u64, same: u64, excluded: u64) -> Result<Taken, Error> {
    Ok(Taken {
        added,
        same,
        excluded,
    })
}

async fn page(store: &PgIngest, id: &str, from_ms: u64, to_ms: u64) -> Page {
    let query = Query {
        room: room(id),
        span: Span { from_ms, to_ms },
        after: None,
        newest_first: false,
        limit: 100,
    };
    store.read(&query).await.unwrap()
}

fn content(state: &State) -> &StoredContent {
    match state {
        State::Present(content) => content,
        State::Deleted => panic!("deleted"),
    }
}

/// The text of each version, and `-` for a deletion.
async fn texts(store: &PgIngest, id: MessageId) -> Vec<String> {
    let history = store.history(id).await.unwrap();
    let texts = history.iter().map(|version| match &version.state {
        State::Present(content) => content.text.clone(),
        State::Deleted => "-".into(),
    });
    texts.collect()
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL"]
async fn edits_and_deletions_add_versions_and_repeats_add_nothing() {
    let lab = Lab::new().await;
    let store = lab.store("ann").await;
    let first = Event::Message(message("a", 10, "one"));
    assert_eq!(
        keep(&store, vec![first.clone(), first.clone()], 20).await,
        taken(1, 1, 0)
    );
    assert_eq!(keep(&store, vec![first.clone()], 30).await, taken(0, 1, 0));
    let second = Event::Message(message("a", 10, "two"));
    assert_eq!(keep(&store, vec![second], 40).await, taken(1, 0, 0));
    assert_eq!(
        keep(&store, vec![gone("a", None)], 50).await,
        taken(1, 0, 0)
    );
    assert_eq!(
        keep(&store, vec![gone("a", None)], 60).await,
        taken(0, 1, 0)
    );

    let found = page(&store, "inbox", 0, 100).await;
    let [kept] = &found.messages[..] else {
        panic!("{found:?}");
    };
    assert_eq!((&*kept.message, kept.sent_ms), ("a", 10));
    assert_eq!(kept.latest.state, State::Deleted);
    let history = store.history(kept.id).await.unwrap();
    let dates: Vec<_> = history
        .iter()
        .map(|v| (v.number, v.at_ms, v.read_ms))
        .collect();
    assert_eq!(dates, [(1, 10, 20), (2, 40, 40), (3, 50, 50)]);
    let one = content(&history[0].state);
    assert_eq!(one.raw.as_deref(), Some("raw one"));
    assert_eq!(one.sender.name.as_deref(), Some("Bo"));
    assert_eq!(texts(&store, kept.id).await, ["one", "two", "-"]);

    // It comes back at the source, as mail does from the bin.
    assert_eq!(keep(&store, vec![first], 70).await, taken(1, 0, 0));
    assert_eq!(texts(&store, kept.id).await, ["one", "two", "-", "one"]);
    lab.end().await;
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL"]
async fn a_late_state_takes_its_place_and_does_not_replace_the_latest() {
    let lab = Lab::new().await;
    let store = lab.store("ann").await;
    let events = vec![
        dated("a", 10, "one"),
        dated("a", 30, "three"),
        dated("a", 20, "two"),
        // Both edits fell into the same second. The one read last stands.
        dated("a", 30, "three again"),
        dated("a", 30, "three"),
        dated("a", 10, "one"),
        // The news of a deletion can be there first.
        gone("b", Some(40)),
        Event::Message(message("b", 5, "early")),
    ];
    assert_eq!(keep(&store, events, 50).await, taken(6, 2, 0));
    let found = page(&store, "inbox", 0, 100).await.messages;
    // By the time of sending, which for `b` came only with the message.
    let ids: Vec<_> = found.iter().map(|m| (&*m.message, m.sent_ms)).collect();
    assert_eq!(ids, [("b", 5), ("a", 10)]);
    assert_eq!(found[0].latest.state, State::Deleted);
    assert_eq!(texts(&store, found[0].id).await, ["early", "-"]);
    assert_eq!(content(&found[1].latest.state).text, "three again");
    assert_eq!(
        texts(&store, found[1].id).await,
        ["one", "two", "three", "three again"]
    );
    // Edited and changed back, and the edit between the two comes last.
    let events = vec![
        dated("c", 10, "one"),
        dated("c", 30, "one"),
        dated("c", 20, "two"),
        dated("c", 30, "one"),
    ];
    assert_eq!(keep(&store, events, 60).await, taken(3, 1, 0));
    let found = page(&store, "inbox", 0, 100).await.messages;
    let back = found.iter().find(|m| &*m.message == "c").unwrap();
    assert_eq!(content(&back.latest.state).text, "one");
    assert_eq!(texts(&store, back.id).await, ["one", "two", "one"]);
    lab.end().await;
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL"]
async fn a_room_that_is_left_out_keeps_nothing_and_unread_time_shows() {
    let lab = Lab::new().await;
    let store = lab.store("ann").await;
    let name = |room: &str, name: &str| Event::Room {
        room: room.into(),
        name: name.into(),
    };
    store.exclude(&room("spam"), true).await.unwrap();
    let mut spam = message("s", 10, "buy");
    spam.room = "spam".into();
    let events = vec![
        name("inbox", "Inbox"),
        name("spam", "Spam"),
        Event::Message(spam.clone()),
        covered("spam", 0, 100),
        covered("inbox", 0, 30),
        covered("inbox", 50, 60),
        covered("inbox", 30, 40),
    ];
    assert_eq!(keep(&store, events, 100).await, taken(0, 0, 1));
    let seen = vec![
        ("inbox".to_owned(), Some("Inbox".to_owned())),
        ("spam".to_owned(), Some("Spam".to_owned())),
    ];
    assert_eq!(store.rooms(&account()).await.unwrap(), seen);
    assert_eq!(store.excluded(&account()).await.unwrap(), ["spam"]);

    let span = |from_ms, to_ms| Span { from_ms, to_ms };
    let left_out = page(&store, "spam", 0, 100).await;
    assert!(left_out.messages.is_empty() && left_out.excluded);
    assert_eq!(left_out.unread, [span(0, 100)]);
    // Quiet, partly unread, and never heard of.
    let quiet = page(&store, "inbox", 5, 40).await;
    assert!(quiet.messages.is_empty() && quiet.unread.is_empty());
    let partly = page(&store, "inbox", 20, 100).await;
    assert_eq!(partly.unread, [span(40, 50), span(60, 100)]);
    assert_eq!(page(&store, "other", 3, 9).await.unread, [span(3, 9)]);
    let stretches = store.coverage(&room("inbox")).await.unwrap();
    assert_eq!(stretches, [span(0, 40), span(50, 60)]);

    // Taken in again. What it holds stays when it is left out once more.
    store.exclude(&room("spam"), false).await.unwrap();
    let again = vec![Event::Message(spam.clone())];
    assert_eq!(keep(&store, again.clone(), 110).await, taken(1, 0, 0));
    store.exclude(&room("spam"), true).await.unwrap();
    assert_eq!(keep(&store, again, 120).await, taken(0, 0, 1));
    assert_eq!(page(&store, "spam", 0, 100).await.messages.len(), 1);
    lab.end().await;
}

struct Script(Account, Mutex<Vec<Read>>, Mutex<Vec<Ask>>);

impl Reader for Script {
    fn account(&self) -> &Account {
        &self.0
    }
    fn read<'a>(&'a self, ask: &'a Ask) -> BoxFuture<'a, Result<Read, Error>> {
        self.2.lock().unwrap().push(ask.clone());
        let read = self.1.lock().unwrap().pop();
        Box::pin(async { read.ok_or(Error::File("no more".into())) })
    }
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL"]
async fn a_round_is_kept_whole_with_its_cursor_or_not_at_all() {
    let lab = Lab::new().await;
    let store = lab.store("ann").await;
    let read = |events, cursor: &str| Read {
        events,
        cursor: Some(cursor.into()),
        ..Read::default()
    };
    let mut bad = message("b", 10, "two");
    bad.files.push(File {
        name: "gone".into(),
        media_type: "text/plain".into(),
        path: Some("/nonexistent/file".into()),
    });
    let broken = covered("inbox", 9, 3);
    // Popped from the end.
    let rounds = vec![
        read(vec![Event::Message(message("b", 10, "two"))], "2"),
        read(vec![Event::Message(message("x", 10, "x")), broken], "2"),
        read(vec![Event::Message(bad)], "2"),
        read(vec![Event::Message(message("a", 10, "one"))], "1"),
    ];
    let script = Script(account(), Mutex::new(rounds), Mutex::default());
    collect(&script, &store, 20).await.unwrap();
    assert!(matches!(
        collect(&script, &store, 30).await,
        Err(Error::File(_))
    ));
    assert!(matches!(
        collect(&script, &store, 30).await,
        Err(Error::Invalid(_))
    ));
    collect(&script, &store, 30).await.unwrap();
    let asked = script.2.lock().unwrap().clone();
    let asked: Vec<_> = asked.iter().map(|ask| ask.cursor.as_deref()).collect();
    assert_eq!(asked, [None, Some("1"), Some("1"), Some("1")]);
    let found = page(&store, "inbox", 0, 100).await.messages;
    let ids: Vec<_> = found.iter().map(|m| &*m.message).collect();
    assert_eq!(ids, ["a", "b"]);

    // Two rounds from the same cursor: one is kept.
    let ask = Ask {
        cursor: Some("2".into()),
        excluded: Vec::new(),
    };
    let (one, two) = (
        read(vec![Event::Message(message("c", 10, "one"))], "3"),
        read(vec![Event::Message(message("c", 10, "two"))], "3"),
    );
    let account = account();
    let (one, two) = tokio::join!(
        store.take(&account, &ask, &one, 40),
        store.take(&account, &ask, &two, 40)
    );
    assert!(
        matches!(
            (&one, &two),
            (Ok(_), Err(Error::Moved)) | (Err(Error::Moved), Ok(_))
        ),
        "{one:?} {two:?}"
    );
    lab.end().await;
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL"]
async fn pages_follow_the_time_and_odd_text_is_kept() {
    let lab = Lab::new().await;
    let store = lab.store("ann").await;
    // Far more than a row of PostgreSQL holds without TOAST.
    let long = "긴 원문 ".repeat(400_000);
    let mut events: Vec<_> = (0..5)
        .map(|n| Event::Message(message(&format!("m{n}"), 50 - n / 2 * 10, "same time")))
        .collect();
    events.push(Event::Message(message("long", 60, &long)));
    events.push(Event::Message(message("zero", 70, "a\0b")));
    assert_eq!(keep(&store, events.clone(), 100).await, taken(7, 0, 0));
    assert_eq!(keep(&store, events, 100).await, taken(0, 7, 0));
    let mut query = Query {
        room: room("inbox"),
        span: Span {
            from_ms: 30,
            to_ms: 71,
        },
        after: None,
        newest_first: false,
        limit: 2,
    };
    let mut seen = Vec::new();
    loop {
        let page = store.read(&query).await.unwrap();
        query.after = page.messages.last().map(|m| (m.sent_ms, m.id));
        seen.extend(page.messages);
        if !page.more {
            break;
        }
    }
    (query.after, query.newest_first) = (None, true);
    let mut back = Vec::new();
    loop {
        let page = store.read(&query).await.unwrap();
        query.after = page.messages.last().map(|m| (m.sent_ms, m.id));
        back.extend(page.messages);
        if !page.more {
            break;
        }
    }
    back.reverse();
    assert_eq!(back, seen);
    query.limit = 0;
    assert!(matches!(store.read(&query).await, Err(Error::Invalid(_))));
    let ids: Vec<_> = seen.iter().map(|m| &*m.message).collect();
    assert_eq!(ids, ["m4", "m2", "m3", "m0", "m1", "long", "zero"]);
    assert!(content(&seen[5].latest.state).text == long);
    assert_eq!(content(&seen[6].latest.state).text, "a\u{fffd}b");
    let refused = keep(
        &store,
        vec![Event::Message(message(&"x".repeat(801), 1, ""))],
        1,
    )
    .await;
    assert!(matches!(refused, Err(Error::Invalid(_))));
    let widest = Event::Message(message(&"x".repeat(800), 1, ""));
    assert_eq!(keep(&store, vec![widest], 1).await, taken(1, 0, 0));
    lab.end().await;
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL"]
async fn files_go_to_the_store_for_large_files_and_can_come_later() {
    let lab = Lab::new().await;
    let store = lab.store("ann").await;
    let path = lab.folder.path().join("plan");
    std::fs::write(&path, "the plan").unwrap();
    let with = |path: Option<&Path>, name: &str| {
        let mut message = message("a", 10, "see the plan");
        message.files.push(File {
            name: name.into(),
            media_type: "application/pdf".into(),
            path: path.map(Into::into),
        });
        Event::Message(message)
    };
    let stored = async || {
        let found = page(&store, "inbox", 0, 100).await.messages;
        content(&found[0].latest.state).files[0].stored.clone()
    };
    assert_eq!(
        keep(&store, vec![with(None, "plan.pdf")], 20).await,
        taken(1, 0, 0)
    );
    assert_eq!(stored().await, None);
    // The bytes alone are not an edit, whether they come or are missing again.
    for path in [Some(&*path), None] {
        assert_eq!(
            keep(&store, vec![with(path, "plan.pdf")], 30).await,
            taken(0, 1, 0)
        );
        let (hash, size) = stored().await.unwrap();
        let hash: Sha256 = hash.parse().unwrap();
        assert!(lab.files().holds(Bucket::Files, &hash, size).await.unwrap());
    }
    std::fs::write(&path, "a new plan").unwrap();
    assert_eq!(
        keep(&store, vec![with(Some(&path), "plan.pdf")], 40).await,
        taken(1, 0, 0)
    );
    assert_eq!(stored().await.unwrap().1, 10);

    // Nothing of a room that is left out reaches the store for files either.
    store.exclude(&room("inbox"), true).await.unwrap();
    std::fs::write(&path, "private").unwrap();
    assert_eq!(
        keep(&store, vec![with(Some(&path), "x")], 50).await,
        taken(0, 0, 1)
    );
    let objects = lab.files().list(Bucket::Files).await.unwrap();
    assert_eq!(objects.len(), 2);
    lab.end().await;
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL"]
async fn deleting_removes_the_named_messages_and_nothing_else() {
    let lab = Lab::new().await;
    let (store, other) = (lab.store("ann").await, lab.store("bea").await);
    let events = vec![
        Event::Message(message("a", 10, "one")),
        Event::Message(message("a", 10, "two")),
        Event::Message(message("b", 20, "three")),
        covered("inbox", 0, 50),
    ];
    keep(&store, events.clone(), 30).await.unwrap();
    keep(&other, events, 30).await.unwrap();
    let ids: Vec<_> = page(&store, "inbox", 0, 50)
        .await
        .messages
        .iter()
        .map(|m| m.id)
        .collect();
    assert_eq!(other.delete(&ids).await, Ok(0));
    assert_eq!(store.delete(&ids[..1]).await, Ok(1));
    assert_eq!(store.delete(&ids[..1]).await, Ok(0));
    assert!(store.history(ids[0]).await.unwrap().is_empty());
    let left = page(&store, "inbox", 0, 50).await;
    assert_eq!((left.messages.len(), left.unread.len()), (1, 0));
    assert_eq!(page(&other, "inbox", 0, 50).await.messages.len(), 2);
    lab.end().await;
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL"]
async fn one_person_never_sees_the_messages_of_another() {
    let lab = Lab::new().await;
    let (ann, bea) = (lab.store("ann").await, lab.store("bea").await);
    keep(&ann, vec![Event::Message(message("a", 10, "private"))], 20)
        .await
        .unwrap();
    let id = page(&ann, "inbox", 0, 50).await.messages[0].id;
    assert!(page(&bea, "inbox", 0, 50).await.messages.is_empty());
    assert!(bea.history(id).await.unwrap().is_empty());
    assert_eq!(bea.cursor(&account()).await, Ok(None));
    keep(&bea, vec![Event::Message(message("a", 10, "hers"))], 20)
        .await
        .unwrap();

    // A login of its own is held to one person by the database itself.
    let role = unique("reader");
    let sql = format!("CREATE ROLE {role} LOGIN PASSWORD 'local'");
    lab.admin.batch_execute(&sql).await.unwrap();
    let mut config = lab.config.clone();
    config.user(&role).password("local");
    let open = |holder: &'static str| PgIngest::open(pool(&config), holder, lab.files());
    assert!(open("bea").await.is_err());
    PgIngest::grant(&pool(&lab.config), "bea", &role)
        .await
        .unwrap();
    assert!(matches!(open("ann").await, Err(Error::Invalid(_))));
    let own = open("bea").await.unwrap();
    keep(&own, vec![Event::Message(message("b", 10, "more"))], 30)
        .await
        .unwrap();
    assert_eq!(page(&own, "inbox", 0, 50).await.messages.len(), 2);

    let raw = connect(&config).await;
    for table in ["accounts", "rooms", "messages", "versions"] {
        let count = async |db: &Client| {
            let sql = format!("SELECT count(*) FROM psyche_ingest.{table}");
            db.query_one(&*sql, &[]).await.unwrap().get::<_, i64>(0)
        };
        let all = count(&connect(&lab.config).await).await;
        assert!(count(&raw).await < all, "{table}");
    }
    for sql in [
        "SELECT FROM psyche_ingest.access",
        "INSERT INTO psyche_ingest.accounts(holder,connector,account) VALUES ('ann','x','x')",
        &format!(
            "INSERT INTO psyche_ingest.versions(message,version,at_ms,read_ms,deleted) VALUES ({},9,0,0,true)",
            id.0
        ),
        "TRUNCATE psyche_ingest.attachments",
    ] {
        assert!(raw.batch_execute(sql).await.is_err(), "{sql}");
    }
    // Row security does not hold a superuser.
    let admin = lab.config.get_user().unwrap();
    assert!(
        PgIngest::grant(&pool(&lab.config), "bea", admin)
            .await
            .is_err()
    );
    drop((raw, own));
    let sql = format!("DROP DATABASE {} WITH (FORCE)", lab.database);
    lab.admin.batch_execute(&sql).await.unwrap();
    let drop = format!("DROP ROLE {role}");
    lab.admin.batch_execute(&drop).await.unwrap();
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL"]
async fn a_newer_store_is_refused_and_opening_twice_at_once_works() {
    let lab = Lab::new().await;
    let (one, two) = tokio::join!(lab.store("ann"), lab.store("ann"));
    drop((one, two));
    let db = connect(&lab.config).await;
    db.batch_execute("INSERT INTO psyche_ingest.migrations VALUES (99)")
        .await
        .unwrap();
    let opened = PgIngest::open(pool(&lab.config), "ann", lab.files()).await;
    assert!(matches!(opened, Err(Error::Unsure(_))));
    lab.end().await;
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL"]
async fn a_backup_brings_back_every_version_file_and_cursor() {
    let (lab, target) = (Lab::new().await, Lab::new().await);
    for lab in [&lab, &target] {
        lab.seat().await;
    }
    let folder = lab.folder.path();
    let log = Ledger::create(folder).unwrap();
    let plan = Plan::new(&[]).unwrap();
    let mut db = connect(&lab.config).await;
    log.enroll(&mut db).await.unwrap();

    // Tables without rows leave the backup as it was before they existed.
    let store = lab.store("ann").await;
    let files = lab.files();
    plan.capture(&mut db, &files, &folder.join("empty"), &log)
        .await
        .unwrap();
    let manifest = std::fs::read_to_string(folder.join("empty/manifest")).unwrap();
    assert!(!manifest.contains("psyche_ingest"));

    let path = folder.join("plan");
    std::fs::write(&path, "the plan").unwrap();
    let mut first = message("a", 10, "one");
    first.files.push(File {
        name: "plan.pdf".into(),
        media_type: "application/pdf".into(),
        path: Some(path),
    });
    store.exclude(&room("spam"), true).await.unwrap();
    let events = vec![
        Event::Message(first),
        Event::Message(message("a", 10, "two")),
        gone("a", None),
        Event::Message(message("b", 20, "three")),
        covered("inbox", 0, 50),
    ];
    keep(&store, events, 30).await.unwrap();
    let before = page(&store, "inbox", 0, 100).await;
    let id = before.messages[0].id;
    let history = store.history(id).await.unwrap();
    plan.capture(&mut db, &files, &folder.join("full"), &log)
        .await
        .unwrap();
    plan.verify(&folder.join("full"), &log).await.unwrap();

    // An upgrade rehearses on the same rows and files. It leaves the target empty.
    let mut trial = connect(&target.config).await;
    let set = folder.join("upgrade");
    plan.upgrade(&mut db, &mut trial, &files, &set, &log, async |_| Ok(()))
        .await
        .unwrap();

    let dest = target.folder.path().join("files");
    let mut db = connect(&target.config).await;
    plan.restore(&mut db, &folder.join("full"), &dest, &log)
        .await
        .unwrap();
    let back = target.store("ann").await;
    assert_eq!(page(&back, "inbox", 0, 100).await, before);
    assert_eq!(back.history(id).await.unwrap(), history);
    assert_eq!(back.cursor(&account()).await, Ok(Some("1".into())));
    assert_eq!(back.excluded(&account()).await.unwrap(), ["spam"]);
    let (hash, size) = content(&history[0].state).files[0].stored.clone().unwrap();
    let hash: Sha256 = hash.parse().unwrap();
    let held = target.files().holds(Bucket::Files, &hash, size).await;
    assert!(held.unwrap());
    // A new message gets a number that no older one had.
    keep(&back, vec![Event::Message(message("c", 30, "new"))], 60)
        .await
        .unwrap();
    let found = page(&back, "inbox", 0, 100).await.messages;
    assert!(found[2].id > found[1].id);
    drop((store, back));
    lab.end().await;
    target.end().await;
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL"]
async fn every_table_is_in_the_backup_or_made_by_the_target() {
    let lab = Lab::new().await;
    let store = lab.store("ann").await;
    let mut db = lab.seat().await;
    let plan = Plan::new(&[]).unwrap();
    plan.check_registration(&mut db).await.unwrap();
    store.exclude(&room("spam"), true).await.unwrap();
    plan.check_registration(&mut db).await.unwrap();
    db.batch_execute("CREATE TABLE psyche_ingest.later (id bigint)")
        .await
        .unwrap();
    assert!(plan.check_registration(&mut db).await.is_err());
    drop(store);
    lab.end().await;
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL"]
async fn nothing_is_read_in_behind_the_back_of_an_upgrade() {
    let (lab, target) = (Lab::new().await, Lab::new().await);
    let (mut db, mut trial) = (lab.seat().await, target.seat().await);
    let folder = lab.folder.path();
    let log = Ledger::create(folder).unwrap();
    log.enroll(&mut db).await.unwrap();
    let plan = Plan::new(&[]).unwrap();
    let files = lab.files();
    let wait = std::time::Duration::from_millis(300);

    // The store cannot be made while an upgrade runs.
    let set = folder.join("without");
    plan.upgrade(&mut db, &mut trial, &files, &set, &log, async |_| {
        let open = tokio::time::timeout(wait, lab.store("ann")).await;
        assert!(open.is_err());
        Ok(())
    })
    .await
    .unwrap();

    // Nor can an empty one be filled, from the first query of the upgrade on.
    let store = lab.store("ann").await;
    let mut other = connect(&lab.config).await;
    let gate = other.transaction().await.unwrap();
    gate.batch_execute("LOCK TABLE psyche_seat.migrations IN ACCESS EXCLUSIVE MODE")
        .await
        .unwrap();
    let set = folder.join("empty");
    let upgrade = plan.upgrade(&mut db, &mut trial, &files, &set, &log, async |_| {
        let early = tokio::time::timeout(wait, store.exclude(&room("spam"), true)).await;
        assert!(early.is_err(), "a row was stored that the backup lacks");
        Ok(())
    });
    let write = async {
        let waiting = "SELECT EXISTS (SELECT FROM pg_locks WHERE NOT granted
                       AND relation='psyche_seat.migrations'::regclass)";
        let blocked = async || {
            let row = gate.query_one(waiting, &[]).await.unwrap();
            row.get::<_, bool>(0)
        };
        while !blocked().await {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        let early = tokio::time::timeout(wait, store.exclude(&room("spam"), true)).await;
        gate.rollback().await.unwrap();
        early.is_err()
    };
    let (upgraded, held) = tokio::join!(upgrade, write);
    upgraded.unwrap();
    assert!(held, "a row was stored that the backup lacks");
    store.exclude(&room("spam"), true).await.unwrap();
    assert_eq!(store.excluded(&account()).await.unwrap(), ["spam"]);
    drop(store);
    lab.end().await;
    target.end().await;
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL"]
async fn a_pool_of_one_connection_is_enough() {
    let lab = Lab::new().await;
    let one = Pool::builder(Manager::new(lab.config.clone(), NoTls))
        .max_size(1)
        .build()
        .unwrap();
    let work = async {
        PgIngest::open(one.clone(), "ann", lab.files()).await?;
        let store = PgIngest::open(one.clone(), "ann", lab.files()).await?;
        store.exclude(&room("spam"), true).await?;
        keep(&store, vec![Event::Message(message("a", 10, "one"))], 20).await?;
        let found = page(&store, "inbox", 0, 100).await.messages;
        store.history(found[0].id).await?;
        assert_eq!(store.delete(&[found[0].id]).await?, 1);
        Ok::<_, Error>(())
    };
    let wait = std::time::Duration::from_secs(20);
    tokio::time::timeout(wait, work).await.unwrap().unwrap();
    one.close();
    lab.end().await;
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL"]
async fn a_room_let_back_in_during_a_round_keeps_its_files() {
    let lab = Lab::new().await;
    let store = lab.store("ann").await;
    store.exclude(&room("inbox"), true).await.unwrap();
    let path = lab.folder.path().join("plan");
    std::fs::write(&path, "the plan").unwrap();
    let mut sent = message("a", 10, "one");
    sent.files.push(File {
        name: "plan.pdf".into(),
        media_type: "application/pdf".into(),
        path: Some(path),
    });
    let round = || keep(&store, vec![Event::Message(sent.clone())], 20);

    // The round has left the file behind and waits for the account.
    let mut other = connect(&lab.config).await;
    let gate = other.transaction().await.unwrap();
    gate.batch_execute(
        "SELECT FROM psyche_ingest.accounts FOR UPDATE;
         UPDATE psyche_ingest.rooms SET excluded=false",
    )
    .await
    .unwrap();
    let let_in = async {
        let waiting = "SELECT EXISTS (SELECT FROM pg_stat_activity
            WHERE datname=current_database() AND wait_event_type='Lock')";
        // A transaction sees one snapshot of the activity until it clears it.
        let clear = "SELECT pg_stat_clear_snapshot()";
        while !gate
            .query_one(waiting, &[])
            .await
            .unwrap()
            .get::<_, bool>(0)
        {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            gate.batch_execute(clear).await.unwrap();
        }
        gate.commit().await.unwrap();
    };
    let (kept, ()) = tokio::join!(round(), let_in);
    assert!(matches!(kept, Err(Error::Moved)), "{kept:?}");

    round().await.unwrap();
    let found = page(&store, "inbox", 0, 100).await.messages;
    let history = store.history(found[0].id).await.unwrap();
    assert!(content(&history[0].state).files[0].stored.is_some());
    drop((store, other));
    lab.end().await;
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL"]
async fn a_clean_up_removes_only_files_that_no_message_names() {
    let lab = Lab::new().await;
    let mut db = lab.seat().await;
    let store = lab.store("ann").await;
    let path = lab.folder.path().join("plan");
    std::fs::write(&path, "the plan").unwrap();
    let mut sent = message("a", 10, "one");
    sent.files.push(File {
        name: "plan.pdf".into(),
        media_type: "application/pdf".into(),
        path: Some(path),
    });
    let sent = || vec![Event::Message(sent.clone())];
    keep(&store, sent(), 20).await.unwrap();
    let catalog = Catalog::open(lab.config.clone(), lab.files())
        .await
        .unwrap();
    let plan = Plan::new(&[]).unwrap();
    let folder = lab.folder.path().join("files/files");
    let age = || {
        let month = std::time::Duration::from_secs(30 * 24 * 3600);
        for entry in std::fs::read_dir(&folder).unwrap() {
            let file = std::fs::File::options()
                .write(true)
                .open(entry.unwrap().path())
                .unwrap();
            file.set_modified(SystemTime::now() - month).unwrap();
        }
    };
    age();
    assert_eq!(plan.collect(&mut db, &catalog).await.unwrap(), 0);

    // Nobody names it now. It comes again just before the clean-up gets to it.
    let id = page(&store, "inbox", 0, 100).await.messages[0].id;
    assert_eq!(store.delete(&[id]).await, Ok(1));
    keep(&store, sent(), 30).await.unwrap();
    assert!(
        catalog
            .collect(&Default::default())
            .await
            .unwrap()
            .is_empty()
    );

    let id = page(&store, "inbox", 0, 100).await.messages[0].id;
    assert_eq!(store.delete(&[id]).await, Ok(1));
    age();
    assert_eq!(plan.collect(&mut db, &catalog).await.unwrap(), 1);
    drop((store, catalog, db));
    lab.end().await;
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL"]
async fn what_arrives_is_handed_on_with_its_latest_version_and_only_to_its_person() {
    let lab = Lab::new().await;
    let (store, other) = (lab.store("ann").await, lab.store("bo").await);
    let all = vec![
        Event::Message(message("a", 20, "one")),
        Event::Message(message("b", 10, "two")),
    ];
    keep(&store, all, 30).await.unwrap();
    keep(&other, vec![Event::Message(message("z", 1, "hers"))], 30)
        .await
        .unwrap();
    let texts = |found: &[psys_ingest::Arrival]| -> Vec<String> {
        let texts = found.iter().map(|one| match &one.kept.latest.state {
            State::Present(content) => content.text.clone(),
            State::Deleted => String::new(),
        });
        texts.collect()
    };
    let first = store.arrived(0, 9).await.unwrap();
    assert_eq!(texts(&first), ["one", "two"]);
    assert_eq!(first[0].room, room("inbox"));
    assert_eq!(
        texts(&store.arrived(first[0].number, 9).await.unwrap()),
        ["two"]
    );

    // An edit arrives again, and a message that is the same does not.
    let last = first[1].number;
    let again = vec![
        Event::Message(message("a", 20, "one")),
        Event::Message(message("b", 10, "two!")),
        gone("a", None),
    ];
    keep(&store, again, 40).await.unwrap();
    let next = store.arrived(last, 9).await.unwrap();
    assert_eq!(texts(&next), ["two!", ""]);
    assert_eq!(
        (next[0].kept.id, next[0].kept.latest.number),
        (first[1].kept.id, 2)
    );
    assert_eq!(next[1].kept.id, first[0].kept.id);
    // Whoever starts late gets each message once.
    assert_eq!(texts(&store.arrived(0, 9).await.unwrap()), ["two!", ""]);
    assert_eq!(texts(&other.arrived(0, 9).await.unwrap()), ["hers"]);
    assert_eq!(store.accounts().await.unwrap(), [account()]);
    drop((store, other));
    lab.end().await;
}
