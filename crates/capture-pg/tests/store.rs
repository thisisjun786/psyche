// SPDX-License-Identifier: AGPL-3.0-only
use base64::{Engine as _, engine::general_purpose::STANDARD};
use deadpool_postgres::{Manager, Pool};
use psys_capture::{Batch, Coverage, Delete, Error, Kind, Original, Query, Span, Store};
use psys_capture_pg::PgCapture;
use psys_outlets::{Owner, media::Attachment, store::Files as _};
use psys_storage::{
    large_files::LargeFiles,
    recovery::{Ledger, Plan},
    schema,
};
use psys_types::{At, FileRef, Json};
use std::{
    env,
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
};
use tokio_postgres::{Client, Config, NoTls};

static COUNT: AtomicU32 = AtomicU32::new(0);

struct Database {
    admin: Client,
    name: String,
    pool: Pool,
}

impl Database {
    async fn new() -> Self {
        let mut config: Config = env::var("PSYCHE_CAPTURE_TEST_URL")
            .expect("PSYCHE_CAPTURE_TEST_URL of an isolated PostgreSQL")
            .parse()
            .unwrap();
        let (admin, driver) = config.connect(NoTls).await.unwrap();
        tokio::spawn(driver);
        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        let name = format!("capture_{}_{count}", std::process::id());
        let sql = format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)");
        admin.batch_execute(&sql).await.unwrap();
        let sql = format!("CREATE DATABASE {name}");
        admin.batch_execute(&sql).await.unwrap();
        config.dbname(&name);
        let pool = Pool::builder(Manager::new(config, NoTls)).build().unwrap();
        Self { admin, name, pool }
    }

    async fn drop(self) {
        self.pool.close();
        let sql = format!("DROP DATABASE {} WITH (FORCE)", self.name);
        self.admin.batch_execute(&sql).await.unwrap();
    }

    async fn open(&self, person: &str, folder: &std::path::Path) -> PgCapture {
        let owner = Owner::new("harbor", person, "mara").unwrap();
        let files = Arc::new(LargeFiles::built_in(folder.to_owned()));
        PgCapture::open(self.pool.clone(), &owner, files)
            .await
            .unwrap()
    }
}

const HOUR: u64 = 3_600_000;
/// 2027-01-01, with milliseconds that must survive.
const DAY: u64 = 1_798_761_600_123;

fn hours(from: u64, until: u64) -> Span {
    Span::new(At(DAY + from * HOUR), At(DAY + until * HOUR))
}

fn page(id: &str, hour: u64, address: &str, text: &str) -> Original {
    Original {
        id: id.into(),
        device: "mac".into(),
        kind: Kind::Screen,
        span: hours(hour, hour),
        app: Some("com.apple.Safari".into()),
        title: Some(format!("Title {id}")),
        address: Some(address.into()),
        text: text.into(),
        detail: Some(Json(r#"{ "language":"ko", "n":1.0 }"#.into())),
        files: vec![],
    }
}

fn batch(originals: Vec<Original>) -> Batch {
    Batch {
        originals,
        coverage: vec![],
    }
}

async fn ids(store: &PgCapture, query: Query) -> Vec<String> {
    let found = store.find(&query, 100).await.unwrap();
    found.into_iter().map(|original| original.id).collect()
}

struct Parts(Vec<Vec<u8>>);

impl psys_outlets::store::Pieces for Parts {
    fn next(&mut self) -> psys_outlets::BoxFuture<'_, std::io::Result<Option<Vec<u8>>>> {
        let next = (!self.0.is_empty()).then(|| self.0.remove(0));
        Box::pin(async { Ok(next) })
    }
}

#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn an_original_comes_back_unchanged_and_sending_it_again_keeps_one() {
    let db = Database::new().await;
    let folder = tempfile::tempdir().unwrap();
    let store = db.open("jun", folder.path()).await;
    // Longer than a page, and full of what a masking rule would have changed.
    let text = "token=sk-live-123 비밀번호 hunter2 \u{1F680}\n".repeat(20_000);
    let old = page("old", 0, "https://bank.example/a?token=abc#x", &text);
    let sent = batch(vec![old.clone(), page("new", 1, "about:blank", "")]);
    assert_eq!(store.put(&sent).await, Ok(2));
    assert_eq!(store.get("old").await, Ok(Some(old.clone())));
    assert_eq!(store.put(&sent).await, Ok(0));

    let mut changed = old.clone();
    changed.text.push('!');
    let mixed = batch(vec![page("third", 2, "", "text"), changed]);
    assert_eq!(store.put(&mixed).await, Err(Error::Changed("old".into())));
    assert_eq!(store.get("third").await, Ok(None));
    assert_eq!(store.get("old").await, Ok(Some(old)));

    // Opening again upgrades nothing and loses nothing.
    let store = db.open("jun", folder.path()).await;
    assert_eq!(ids(&store, Query::default()).await, ["new", "old"]);
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn old_captures_are_found_by_words_title_address_app_site_and_time() {
    let db = Database::new().await;
    let folder = tempfile::tempdir().unwrap();
    let store = db.open("jun", folder.path()).await;
    let mut years_ago = page(
        "years",
        0,
        "https://www.mail.example/inbox?id=7",
        "오디션 결과 50%",
    );
    years_ago.span = Span::at(At(DAY - 6 * 365 * 24 * HOUR));
    let mut stay = page("stay", 9, "https://docs.example/plan", "");
    stay.kind = Kind::Window;
    stay.span = hours(9, 11);
    let mut call = page("call", 10, "", "See you at the Harbor");
    (call.kind, call.device) = (Kind::Sound, "phone".into());
    (call.app, call.address) = (None, None);
    store
        .put(&batch(vec![years_ago, stay, call]))
        .await
        .unwrap();

    let words = |words: &str| Query {
        words: Some(words.into()),
        ..Query::default()
    };
    assert_eq!(ids(&store, words("오디션")).await, ["years"]);
    assert_eq!(ids(&store, words("HARBOR")).await, ["call"]);
    assert_eq!(ids(&store, words("title stay")).await, ["stay"]);
    assert_eq!(ids(&store, words("inbox?id=7")).await, ["years"]);
    assert_eq!(ids(&store, words("50%")).await, ["years"]);
    assert_eq!(ids(&store, words("5_%")).await, [""; 0]);

    let by = |change: fn(&mut Query)| {
        let mut query = Query::default();
        change(&mut query);
        query
    };
    let site = by(|q| q.site = Some("mail.example".into()));
    assert_eq!(ids(&store, site).await, ["years"]);
    let phone = by(|q| q.device = Some("phone".into()));
    assert_eq!(ids(&store, phone).await, ["call"]);
    let kind = by(|q| q.kind = Some(Kind::Window));
    assert_eq!(ids(&store, kind).await, ["stay"]);
    let app = by(|q| {
        q.app = Some("com.apple.Safari".into());
        q.words = Some("plan".into());
        q.span = Some(hours(0, 24));
    });
    assert_eq!(ids(&store, app).await, ["stay"]);
    // A window that was open before the span still counts. Its end does not.
    for (span, found) in [
        (hours(10, 24), vec!["call", "stay"]),
        (hours(11, 24), vec![]),
        (hours(8, 9), vec![]),
        (hours(10, 10), vec!["call", "stay"]),
    ] {
        let query = Query {
            span: Some(span),
            ..Query::default()
        };
        assert_eq!(ids(&store, query).await, found, "{span:?}");
    }

    let mut query = Query::default();
    let mut pages = Vec::new();
    while let Some(next) = store.find(&query, 1).await.unwrap().pop() {
        query.after = Some((next.span.from, next.id.clone()));
        pages.push(next.id);
    }
    assert_eq!(pages, ["call", "stay", "years"]);
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn another_person_neither_reads_nor_deletes_nor_meets_an_original() {
    let db = Database::new().await;
    let folder = tempfile::tempdir().unwrap();
    let (jun, guest) = (
        db.open("jun", folder.path()).await,
        db.open("guest", folder.path()).await,
    );
    let mut mine = batch(vec![page("1", 1, "https://a.example", "mine")]);
    mine.coverage.push(Coverage {
        device: "mac".into(),
        kind: Kind::Screen,
        span: hours(0, 2),
    });
    jun.put(&mine).await.unwrap();
    assert_eq!(guest.get("1").await, Ok(None));
    assert_eq!(ids(&guest, Query::default()).await, [""; 0]);
    assert_eq!(guest.covered(&mine.coverage[0]).await, Ok(vec![]));
    assert_eq!(guest.delete(&Delete::Ids(vec!["1".into()])).await, Ok(0));
    assert_eq!(guest.delete(&Delete::Span(hours(0, 24))).await, Ok(0));
    // The same ID is free for someone else.
    let theirs = batch(vec![page("1", 1, "https://a.example", "theirs")]);
    assert_eq!(guest.put(&theirs).await, Ok(1));
    assert_eq!(jun.get("1").await.unwrap().unwrap().text, "mine");
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn deleting_by_item_or_time_removes_just_that() {
    let db = Database::new().await;
    let folder = tempfile::tempdir().unwrap();
    let store = db.open("jun", folder.path()).await;
    let all = (0..6)
        .map(|hour| page(&hour.to_string(), hour, "https://a.example", "text"))
        .collect();
    let sent = batch(all);
    store.put(&sent).await.unwrap();
    let some = Delete::Ids(vec!["0".into(), "unknown".into()]);
    assert_eq!(store.delete(&some).await, Ok(1));
    assert_eq!(store.delete(&Delete::Ids(vec![])).await, Ok(0));
    assert_eq!(store.delete(&Delete::Span(hours(2, 4))).await, Ok(2));
    assert_eq!(ids(&store, Query::default()).await, ["5", "4", "1"]);
    // Nothing remembers the deletion, so a device that sends again brings it back.
    assert_eq!(store.put(&sent).await, Ok(3));
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn coverage_grows_while_a_device_goes_on_and_shows_when_it_was_off() {
    let db = Database::new().await;
    let folder = tempfile::tempdir().unwrap();
    let store = db.open("jun", folder.path()).await;
    let cover = |from, until| Coverage {
        device: "mac".into(),
        kind: Kind::Screen,
        span: hours(from, until),
    };
    for part in [cover(0, 1), cover(0, 3), cover(0, 2), cover(5, 8)] {
        let sent = Batch {
            originals: vec![],
            coverage: vec![part],
        };
        assert_eq!(store.put(&sent).await, Ok(0));
    }
    let asked = cover(1, 7);
    let parts = store.covered(&asked).await.unwrap();
    assert_eq!(parts, [hours(1, 3), hours(5, 7)]);
    assert_eq!(psys_capture::missed(asked.span, &parts), [hours(3, 5)]);
    let sound = Coverage {
        kind: Kind::Sound,
        ..asked
    };
    assert_eq!(store.covered(&sound).await, Ok(vec![]));
    db.drop().await;
}

async fn admin(pool: &Pool) -> deadpool_postgres::Object {
    let mut db = pool.get().await.unwrap();
    let tx = db.transaction().await.unwrap();
    schema::install(&tx).await.unwrap();
    tx.commit().await.unwrap();
    db
}

#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn a_backup_brings_back_originals_coverage_and_screenshots() {
    let (source, target) = (Database::new().await, Database::new().await);
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("live");
    let plan = Plan::new(&[]).unwrap();
    let files = LargeFiles::built_in(folder.clone());
    let mut db = admin(&source.pool).await;
    let log = Ledger::create(dir.path()).unwrap();
    log.enroll(&mut db).await.unwrap();

    // Without captures a backup names none of their tables.
    let store = source.open("jun", &folder).await;
    plan.check_registration(&mut db).await.unwrap();
    let empty = dir.path().join("empty");
    plan.capture(&mut db, &files, &empty, &log).await.unwrap();
    let manifest = std::fs::read_to_string(empty.join("manifest")).unwrap();
    assert!(!manifest.contains("psyche_capture"), "{manifest}");

    let mut shot = page("shot", 1, "https://a.example/x?y=1", "words\ton\\screen");
    let missing = FileRef {
        sha256: "ab".repeat(32),
        size: 3,
        mime: "image/png".into(),
        name: "gone.png".into(),
    };
    shot.files = vec![missing];
    let sent = batch(vec![shot.clone()]);
    assert!(matches!(store.put(&sent).await, Err(Error::Invalid(_))));
    let picture = Attachment {
        name: "screen.png".into(),
        mime: "image/png".into(),
        bytes: b"picture"[..].into(),
    };
    let (stored, hold) = store.files().put(vec![picture]).await.unwrap();
    shot.files = stored;
    let coverage = Coverage {
        device: "mac".into(),
        kind: Kind::Screen,
        span: hours(0, 2),
    };
    let sent = Batch {
        originals: vec![shot.clone()],
        coverage: vec![coverage.clone()],
    };
    store.put(&sent).await.unwrap();
    hold.commit();

    // A recording goes in and out piece by piece.
    let parts = Box::new(Parts(vec![vec![1; 70_000], vec![2; 70_000]]));
    let adding = store.files().add("a.mp4", "video/mp4", parts).await;
    let recording = adding.unwrap().0.remove(0);
    let mut opened = store.files().open(&recording).await.unwrap().unwrap();
    let mut whole = vec![];
    while let Some(piece) = opened.next().await.unwrap() {
        whole.extend(piece);
    }
    assert_eq!(whole, [[1; 70_000], [2; 70_000]].concat());

    plan.check_registration(&mut db).await.unwrap();
    let set = dir.path().join("set");
    plan.capture(&mut db, &files, &set, &log).await.unwrap();
    store.delete(&Delete::Span(hours(0, 24))).await.unwrap();

    // The target never turned capture on.
    let restored = dir.path().join("restored");
    let mut fresh = admin(&target.pool).await;
    plan.restore(&mut fresh, &set, &restored, &log)
        .await
        .unwrap();
    let back = target.open("jun", &restored).await;
    assert_eq!(back.get("shot").await, Ok(Some(shot.clone())));
    assert_eq!(back.covered(&coverage).await, Ok(vec![hours(0, 2)]));
    let bytes = back.files().load(&shot.files[0]).await.unwrap().unwrap();
    assert_eq!(STANDARD.decode(&*bytes).unwrap(), b"picture");

    // A rehearsal reads the screenshot from the set as well.
    let trial = Database::new().await;
    let mut clean = admin(&trial.pool).await;
    store.put(&sent).await.unwrap();
    plan.upgrade(
        &mut db,
        &mut clean,
        &files,
        &dir.path().join("before"),
        &log,
        async |_| Ok(()),
    )
    .await
    .unwrap();
    assert!(
        dir.path()
            .join("before/files")
            .join(&shot.files[0].sha256)
            .exists()
    );
    drop((db, fresh, clean));
    trial.drop().await;
    source.drop().await;
    target.drop().await;
}

#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn an_upgrade_holds_the_first_capture_back_until_it_is_done() {
    let (source, trial) = (Database::new().await, Database::new().await);
    let dir = tempfile::tempdir().unwrap();
    let store = source.open("jun", dir.path()).await;
    let (mut db, mut clean) = (admin(&source.pool).await, admin(&trial.pool).await);
    let log = Ledger::create(dir.path()).unwrap();
    log.enroll(&mut db).await.unwrap();
    let files = LargeFiles::built_in(dir.path().to_owned());
    let sent = batch(vec![page("first", 1, "", "text")]);
    let set = dir.path().join("set");
    Plan::new(&[])
        .unwrap()
        .upgrade(&mut db, &mut clean, &files, &set, &log, async |_| {
            let wait = std::time::Duration::from_millis(300);
            assert!(tokio::time::timeout(wait, store.put(&sent)).await.is_err());
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(store.put(&sent).await, Ok(1));
    drop((db, clean));
    source.drop().await;
    trial.drop().await;
}

#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn no_capture_slips_in_while_an_upgrade_fixes_its_snapshot() {
    let (source, trial) = (Database::new().await, Database::new().await);
    let dir = tempfile::tempdir().unwrap();
    let store = source.open("jun", dir.path()).await;
    let (mut db, mut clean) = (admin(&source.pool).await, admin(&trial.pool).await);
    let log = Ledger::create(dir.path()).unwrap();
    log.enroll(&mut db).await.unwrap();
    let files = LargeFiles::built_in(dir.path().to_owned());
    let sent = batch(vec![page("first", 1, "", "text")]);
    let set = dir.path().join("set");
    let plan = Plan::new(&[]).unwrap();

    // The upgrade stops at its first query, which has fixed the snapshot by then.
    let mut other = source.pool.get().await.unwrap();
    let gate = other.transaction().await.unwrap();
    gate.batch_execute("LOCK TABLE psyche_seat.migrations IN ACCESS EXCLUSIVE MODE")
        .await
        .unwrap();
    let upgrade = plan.upgrade(&mut db, &mut clean, &files, &set, &log, async |_| Ok(()));
    let write = async {
        let waiting = "SELECT EXISTS (SELECT FROM pg_locks WHERE NOT granted
                       AND relation='psyche_seat.migrations'::regclass)";
        while !gate
            .query_one(waiting, &[])
            .await
            .unwrap()
            .get::<_, bool>(0)
        {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        let wait = std::time::Duration::from_millis(300);
        let early = tokio::time::timeout(wait, store.put(&sent)).await;
        gate.rollback().await.unwrap();
        early.is_err()
    };
    let (upgraded, held) = tokio::join!(upgrade, write);
    upgraded.unwrap();
    assert!(held, "a capture was stored that the backup lacks");
    assert_eq!(store.put(&sent).await, Ok(1));
    drop((db, clean, other));
    source.drop().await;
    trial.drop().await;
}

#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn capture_is_turned_on_only_after_a_running_upgrade() {
    let (source, trial) = (Database::new().await, Database::new().await);
    let dir = tempfile::tempdir().unwrap();
    let (mut db, mut clean) = (admin(&source.pool).await, admin(&trial.pool).await);
    let log = Ledger::create(dir.path()).unwrap();
    log.enroll(&mut db).await.unwrap();
    let files = LargeFiles::built_in(dir.path().to_owned());
    let set = dir.path().join("set");
    Plan::new(&[])
        .unwrap()
        .upgrade(&mut db, &mut clean, &files, &set, &log, async |_| {
            let wait = std::time::Duration::from_millis(300);
            let open = source.open("jun", dir.path());
            assert!(tokio::time::timeout(wait, open).await.is_err());
            Ok(())
        })
        .await
        .unwrap();
    source.open("jun", dir.path()).await;
    drop((db, clean));
    source.drop().await;
    trial.drop().await;
}
