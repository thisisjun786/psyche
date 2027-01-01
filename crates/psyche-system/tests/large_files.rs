// SPDX-License-Identifier: AGPL-3.0-only
//! Every place that keeps a file shares one store. Only here do they all meet.
//! Runs on a disposable PostgreSQL, once with a folder and once with a bucket.
#[path = "../../storage/tests/common/s3.rs"]
mod s3;

use deadpool_postgres::{Manager, Pool};
use psyche_system::{
    ledger_pg::files::Originals,
    mnemosyne::{
        forge::{Caller, Forge, Kind as Use, Threshold},
        large_files::{
            Bucket, LargeFiles, Reading, Sha256,
            catalog::{About, Catalog, Holder, Kind, pieces},
        },
        recovery::Plan,
        schema,
    },
    outlets::{
        BoxFuture, Owner,
        media::Attachment,
        store::{Files as _, Library as _, Pieces},
    },
    tethys::ingest::{
        self, Account, Ask, Event, File, Message, Originals as _, Query, Read, Room, Sender, State,
    },
    theia::capture::{self, Batch, Original, Span, Store as _},
    types::{At, FileRef},
};
use psys_capture_pg::PgCapture;
use psys_ingest_pg::PgIngest;
use sha2::Digest as _;
use std::{
    fs,
    path::Path,
    sync::Arc,
    time::{Duration, SystemTime},
};
use tokio_postgres::{Client, Config, NoTls};

const SIZE: usize = (8 << 20) + 1;

async fn connect(config: &Config) -> Client {
    let (client, driver) = config.connect(NoTls).await.expect("disposable PostgreSQL");
    tokio::spawn(driver);
    client
}

/// A film that one person gets in a conversation, by mail, on a screen and on a
/// desk, and that is in a repository too.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires a disposable PostgreSQL"]
async fn one_film_from_five_places_is_kept_once_and_goes_with_the_last() {
    let film: Vec<u8> = (0..SIZE).map(|at| (at / 11) as u8).collect();
    let url = std::env::var("PSYCHE_RECOVERY_TEST_URL");
    let mut config: Config = url.expect("PSYCHE_RECOVERY_TEST_URL").parse().unwrap();
    let admin = connect(&config).await;
    for outside in [false, true] {
        let name = format!("five_{}_{outside}", std::process::id());
        let sql = format!("CREATE DATABASE {name}");
        admin.batch_execute(&sql).await.unwrap();
        let folder = tempfile::tempdir().unwrap();
        let (files, objects) = match outside {
            true => {
                let (files, objects) = s3::bucket().await;
                (files, Some(objects))
            }
            false => (LargeFiles::built_in(folder.path().into()), None),
        };
        config.dbname(&name);
        let old = SystemTime::now() - Duration::from_secs(30 * 24 * 3600);
        let age = || match &objects {
            Some(objects) => {
                for kept in objects.lock().unwrap().values_mut() {
                    kept.modified = old;
                }
            }
            None => {
                for entry in fs::read_dir(folder.path().join("files")).unwrap() {
                    let path = entry.unwrap().path();
                    let file = fs::File::options().write(true).open(path).unwrap();
                    file.set_modified(old).unwrap();
                }
            }
        };
        five(&config, folder.path(), Arc::new(files), &film, age).await;
        let sql = format!("DROP DATABASE {name} WITH (FORCE)");
        admin.batch_execute(&sql).await.unwrap();
    }
}

/// What a place knows a file by: its hash and its size.
fn known(file: &FileRef) -> (String, u64) {
    (file.sha256.clone(), file.size)
}

async fn five(config: &Config, folder: &Path, files: Arc<LargeFiles>, film: &[u8], age: impl Fn()) {
    let wanted = (named(film).to_string(), SIZE as u64);
    let mut db = connect(config).await;
    db.batch_execute("CREATE EXTENSION IF NOT EXISTS vector")
        .await
        .unwrap();
    let tx = db.transaction().await.unwrap();
    schema::install(&tx).await.unwrap();
    tx.commit().await.unwrap();
    Forge::prepare(&db).await.unwrap();
    let catalog = Catalog::open(config.clone(), files.clone()).await.unwrap();
    let catalog = Arc::new(catalog);
    let pool = Pool::builder(Manager::new(config.clone(), NoTls)).build();
    let (pool, ann) = (pool.unwrap(), Owner::new("harbor", "ann", "mara").unwrap());

    let talks = Originals::new(catalog.clone(), "journal");
    let attached = Attachment {
        bytes: film.into(),
        mime: "video/mp4".into(),
        name: "film.mp4".into(),
    };
    let (said, hold) = talks.of(&ann).put(vec![attached]).await.unwrap();
    hold.commit();
    assert_eq!(known(&said[0]), wanted);

    let (now, screen) = (
        At(1_798_761_600_000),
        PgCapture::open(pool.clone(), &ann, files.clone()),
    );
    let screen = screen.await.unwrap();
    let recorded = Parts(Some(film.to_vec()));
    let (seen, hold) = screen
        .files()
        .add("screen.mp4", "video/mp4", Box::new(recorded))
        .await
        .unwrap();
    assert_eq!(known(&seen[0]), wanted);
    let original = Original {
        id: "screen".into(),
        device: "mac".into(),
        kind: capture::Kind::Screen,
        span: Span::new(now, now),
        app: None,
        title: None,
        address: None,
        text: "a film".into(),
        detail: None,
        files: seen,
    };
    let batch = Batch {
        originals: vec![original],
        coverage: vec![],
        cursor: None,
    };
    assert_eq!(screen.put(&batch).await, Ok(1));
    hold.commit();

    let mail = PgIngest::open(pool, "ann", files.clone()).await.unwrap();
    let account = Account {
        connector: "post".into(),
        id: "ann@harbor".into(),
    };
    let path = folder.join("film");
    fs::write(&path, film).unwrap();
    let message = Message {
        room: "inbox".into(),
        id: "1".into(),
        sent_ms: 10,
        revised_ms: None,
        sender: Sender {
            id: "bo".into(),
            name: None,
        },
        text: "the film".into(),
        reply_to: None,
        files: vec![File {
            name: "film.mp4".into(),
            media_type: "video/mp4".into(),
            path: Some(path),
        }],
        raw: None,
    };
    let ask = Ask {
        cursor: None,
        excluded: Vec::new(),
    };
    let read = Read {
        events: vec![Event::Message(message)],
        cursor: Some("1".into()),
        ..Read::default()
    };
    assert_eq!(mail.take(&account, &ask, &read, 20).await.unwrap().added, 1);
    let query = Query {
        room: Room {
            account,
            id: "inbox".into(),
        },
        span: ingest::Span {
            from_ms: 0,
            to_ms: 100,
        },
        after: None,
        newest_first: false,
        limit: 10,
    };
    let arrived = mail.read(&query).await.unwrap().messages.remove(0);
    let State::Present(letter) = &arrived.latest.state else {
        panic!("deleted");
    };
    assert_eq!(letter.files[0].stored, Some(wanted));

    // A product keeps its desk through the same contract.
    let desk = Holder {
        kind: Kind::Desk,
        owner: "ann",
        id: "desk/1",
    };
    let about = About {
        mime: "video/mp4",
        name: "film.mp4",
    };
    let laid = catalog.add(desk, about, &mut pieces(film.into())).await;
    let sha256 = laid.unwrap().0;

    let forge = Forge::open(folder.join("git"), None);
    let forge = forge.with_large_files(catalog.clone(), Threshold::default());
    forge.create(&mut db, "app", Use::Code, None).await.unwrap();
    let caller = Caller::owner("ann");
    let written = forge.write(
        &mut db,
        &caller,
        "app",
        None,
        "film",
        Some(film),
        None,
        None,
    );
    written.await.unwrap();

    // One copy, and each place reads it.
    assert_eq!(files.list(Bucket::Files).await.unwrap().len(), 1);
    let parts = talks.of(&ann).open(&said[0]).await.unwrap().unwrap();
    assert_eq!(every(parts).await, sha256);
    let seen = screen.get("screen").await.unwrap().unwrap();
    let parts = screen.files().open(&seen.files[0]).await.unwrap().unwrap();
    assert_eq!(every(parts).await, sha256);
    let laid = catalog.read("ann", &sha256).await.unwrap();
    assert_eq!(whole(laid).await, sha256);
    assert!(catalog.read("bob", &sha256).await.is_err());
    let stored = files.open(Bucket::Files, &sha256, SIZE as u64).await;
    assert_eq!(whole(stored.unwrap()).await, sha256);
    let read = forge.read(&mut db, "app", "film", None).await.unwrap();
    assert_eq!(named(&read.bytes), sha256);
    let copy = folder.join("copy");
    let cloned = forge.clone_into(&mut db, "app", None, &copy);
    cloned.await.unwrap();
    assert_eq!(named(&fs::read(copy.join("film")).unwrap()), sha256);

    // It stays as long as one of them holds it.
    let plan = Plan::new(&[]).unwrap();
    talks.keep(&ann, Vec::new()).await.unwrap();
    catalog.keep(desk, &[]).await.unwrap();
    let app = Holder {
        kind: Kind::Forge,
        owner: "",
        id: "app",
    };
    assert_eq!(catalog.keep(app, &[]).await.unwrap(), 1);
    let released = "UPDATE psyche_files.objects SET released=released-interval '30 days'";
    assert_eq!(db.execute(released, &[]).await.unwrap(), 3);
    age();
    assert_eq!(plan.collect(&mut db, &catalog).await.unwrap(), 0);
    let gone = capture::Delete::Ids(vec!["screen".into()]);
    screen.delete(&gone).await.unwrap();
    assert_eq!(plan.collect(&mut db, &catalog).await.unwrap(), 0);
    assert_eq!(mail.delete(&[arrived.id]).await, Ok(1));
    assert_eq!(plan.collect(&mut db, &catalog).await.unwrap(), 1);
    assert!(files.list(Bucket::Files).await.unwrap().is_empty());
}

fn named(bytes: &[u8]) -> Sha256 {
    Sha256(sha2::Sha256::digest(bytes).into())
}

async fn whole(mut reading: Reading) -> Sha256 {
    let mut bytes = Vec::new();
    while let Some(piece) = reading.next().await.unwrap() {
        bytes.extend(piece);
    }
    named(&bytes)
}

struct Parts(Option<Vec<u8>>);

impl Pieces for Parts {
    fn next(&mut self) -> BoxFuture<'_, std::io::Result<Option<Vec<u8>>>> {
        let next = self.0.take();
        Box::pin(async { Ok(next) })
    }
}

async fn every(mut parts: Box<dyn Pieces>) -> Sha256 {
    let mut bytes = Vec::new();
    while let Some(piece) = parts.next().await.unwrap() {
        bytes.extend(piece);
    }
    named(&bytes)
}
