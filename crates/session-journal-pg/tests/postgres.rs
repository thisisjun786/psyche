// SPDX-License-Identifier: AGPL-3.0-only
//! The same contract as the files, and what only a database does. Each test makes
//! a database of its own on the server of `PSYCHE_RECOVERY_TEST_URL`.
#![cfg(unix)]
#[path = "../../record/tests/support/cases.rs"]
mod cases;
#[path = "../../record/tests/support/library.rs"]
mod library;
#[path = "../../record/tests/support/siblings.rs"]
mod siblings;
#[path = "../../record/tests/support/store.rs"]
mod store;

use psys_outlets::store::StoreError;
use psys_session_journal::{Journals, Sessions, backup_originals, restore_originals};
use psys_session_journal_pg::{Imported, PgJournals};
use psys_storage::{
    large_files::LargeFiles,
    recovery::{Ledger, Plan},
};
use psys_types::*;
use std::{env, fs, path::Path};
use store::{create, exchange, key, open, seen};
use tokio::runtime::Runtime;
use tokio_postgres::{Client, Config, NoTls};

async fn connect(config: &Config) -> Client {
    let (client, driver) = config.connect(NoTls).await.unwrap();
    tokio::spawn(driver);
    client
}

struct Lab {
    admin: Client,
    name: String,
    config: Config,
    folder: tempfile::TempDir,
}

impl Lab {
    async fn new() -> Self {
        let url = env::var("PSYCHE_RECOVERY_TEST_URL").expect("disposable PostgreSQL 18");
        let mut config: Config = url.parse().unwrap();
        let admin = connect(&config).await;
        let name = format!("sessions_{}", uuid::Uuid::new_v4().simple());
        let sql = format!("CREATE DATABASE {name}");
        admin.batch_execute(&sql).await.unwrap();
        config.dbname(&name);
        Self {
            admin,
            name,
            config,
            folder: tempfile::tempdir().unwrap(),
        }
    }
    fn journals(&self) -> PgJournals {
        PgJournals::open(self.config.clone(), "one", self.folder.path(), None).unwrap()
    }
    async fn close(self) {
        let sql = format!("DROP DATABASE {} WITH (FORCE)", self.name);
        self.admin.batch_execute(&sql).await.unwrap();
    }
}

async fn migrate(db: &mut Client) {
    let tx = db.transaction().await.unwrap();
    psys_storage::schema::install(&tx).await.unwrap();
    tx.commit().await.unwrap();
}

/// Every row as text, whoever it belongs to.
fn dump(lab: &Lab) -> String {
    let config = lab.config.clone();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            let db = connect(&config).await;
            let sql = "SELECT coalesce(string_agg(body,chr(10)),'') FROM psyche_session.lines";
            db.batch_execute("SET psyche_session.every_store='on'")
                .await
                .unwrap();
            db.query_one(sql, &[]).await.unwrap().get(0)
        })
    })
    .join()
    .unwrap()
}

fn originals(root: &Path) -> usize {
    let count = |owner: fs::DirEntry| {
        fs::read_dir(owner.path().join("files")).map_or(0, |files| {
            let names = files.map(|f| f.unwrap().file_name().into_string().unwrap());
            names.filter(|name| name.len() == 64).count()
        })
    };
    let owners = fs::read_dir(root).unwrap();
    owners.map(|owner| count(owner.unwrap())).sum()
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL test server"]
async fn a_reader_sees_the_same_as_over_files() {
    let (lab, folder) = (Lab::new().await, tempfile::tempdir().unwrap());
    let files = store::story(&Sessions::at(folder.path())).await;
    let rows = store::story(&lab.journals().sessions()).await;
    assert_eq!(files, rows);
    // A new process finds all of it.
    assert_eq!(seen(&lab.journals().sessions()).await, rows);
    lab.close().await;
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL test server"]
async fn deletion_and_withdrawal_reach_every_copy() {
    let (clear, purge) = (Lab::new().await, Lab::new().await);
    store::clearing(&clear.journals().sessions(), |words| {
        dump(&clear).contains(words)
    })
    .await;
    assert_eq!(originals(clear.folder.path()), 0);
    store::withdrawing(&purge.journals().sessions(), || {
        originals(purge.folder.path())
    })
    .await;
    clear.close().await;
    purge.close().await;
}

/// Each case has a store of its own in one database.
fn stores(count: u64, property: impl Fn(&Runtime, &Client, PgJournals, &mut cases::Source)) {
    let run = Runtime::new().unwrap();
    let (lab, next) = (run.block_on(Lab::new()), std::cell::Cell::new(0));
    let admin = run.block_on(connect(&lab.config));
    cases::check(count, |from| {
        let store = format!("case {}", next.replace(next.get() + 1));
        let folder = lab.folder.path().join(&store);
        let journals = PgJournals::open(lab.config.clone(), &store, folder, None).unwrap();
        property(&run, &admin, journals, from);
    });
    run.block_on(lab.close());
}

#[test]
#[ignore = "requires an isolated PostgreSQL test server"]
fn any_changes_read_the_same_as_without_anything_kept() {
    stores(40, |run, admin, journals, from| {
        // Whoever asks for sessions again starts without what the first ones kept.
        let db = journals.sessions();
        run.block_on(siblings::any_changes(
            &db,
            from,
            || (),
            async |key, blow| {
                let id = "SELECT max(id) FROM psyche_session.sessions WHERE name=$1";
                let id: i64 = admin.query_one(id, &[&key.name]).await.unwrap().get(0);
                let sql = match blow {
                    siblings::Blow::Damage => {
                        "WITH l AS (UPDATE psyche_session.lines SET body='{' WHERE session=$1)
                         UPDATE psyche_session.sessions SET edition=edition+1 WHERE id=$1"
                    }
                    siblings::Blow::Remove => {
                        admin
                            .execute("DELETE FROM psyche_session.lines WHERE session=$1", &[&id])
                            .await
                            .unwrap();
                        "DELETE FROM psyche_session.sessions WHERE id=$1"
                    }
                };
                admin.execute(sql, &[&id]).await.unwrap();
            },
            |names| {
                assert_eq!(
                    siblings::beside(&db, names),
                    siblings::beside(&journals.sessions(), names)
                )
            },
        ));
    });
}

#[test]
#[ignore = "requires an isolated PostgreSQL test server"]
fn a_deleted_message_is_never_in_the_next_request_of_an_open_conversation() {
    stores(40, |run, _, journals, from| {
        run.block_on(siblings::deleted_while_open(&journals.sessions(), from))
    });
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL test server"]
async fn large_originals_stay_in_the_folder_or_go_to_the_library() {
    let (beside, deciding) = (Lab::new().await, Lab::new().await);
    library::beside(&beside.journals().sessions(), beside.folder.path()).await;
    library::deciding(&deciding.journals().sessions(), deciding.folder.path()).await;
    beside.close().await;
    deciding.close().await;
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL test server"]
async fn one_writer_at_a_time_also_after_a_lost_connection() {
    let lab = Lab::new().await;
    let (db, elsewhere) = (lab.journals().sessions(), lab.journals().sessions());
    store::a_late_writer_is_refused(&db).await;
    let mut session = create(&db, key("main")).await;
    assert!(elsewhere.held(&key("main")).unwrap());
    let locked = open(elsewhere.resume(&key("main")).unwrap(), key("main"), 2).await;
    assert_eq!(locked.err(), Some(StoreError::Taken));

    // The server drops every connection, readers and the writer alike.
    let sql = format!(
        "SELECT pg_terminate_backend(pid,5000) FROM pg_stat_activity WHERE datname='{}'",
        lab.name
    );
    lab.admin.batch_execute(&sql).await.unwrap();
    assert!(matches!(
        session.note("lost").await,
        Err(StoreError::Unsure(_))
    ));
    assert_eq!(
        db.keys(&store::owner()).unwrap().len(),
        2,
        "readers recover"
    );
    // Another process goes on, and the first one cannot come back in between.
    let mut next = open(elsewhere.resume(&key("main")).unwrap(), key("main"), 2)
        .await
        .unwrap();
    assert_eq!(next.read().len(), 1);
    assert!(session.note("late").await.is_err());
    exchange(&mut next, "here", "yes", None).await;
    drop((session, next));
    open(db.resume(&key("main")).unwrap(), key("main"), 3)
        .await
        .unwrap();
    lab.close().await;
}

/// Each round forks a session while its words are deleted.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires an isolated PostgreSQL test server"]
async fn no_fork_keeps_words_that_are_deleted_meanwhile() {
    let lab = Lab::new().await;
    let (db, other) = (lab.journals().sessions(), lab.journals().sessions());
    for round in 0..40 {
        let main = key(&format!("main-{round}"));
        let mut session = create(&db, main.clone()).await;
        let (ask, answer) = exchange(&mut session, store::OLD, "fine", None).await;
        let forking = {
            let (other, main) = (other.clone(), main.clone());
            tokio::spawn(async move {
                other
                    .fork(&main, answer + 1, &format!("fork-{round}"))
                    .await
            })
        };
        assert_eq!(db.clear(&main, &[ask]).unwrap(), [ask]);
        forking.await.unwrap().unwrap();
        assert!(!dump(&lab).contains(store::OLD), "round {round}");
    }
    lab.close().await;
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL test server"]
async fn owners_and_stores_are_kept_apart() {
    let lab = Lab::new().await;
    let db = lab.journals().sessions();
    drop(create(&db, key("mine")).await);
    let second = PgJournals::open(lab.config.clone(), "two", lab.folder.path(), None).unwrap();
    assert_eq!(second.list(&store::owner()).unwrap(), []);
    assert!(second.resume(&key("mine"), None).is_err());
    let stranger = Owner::new("desk", "someone else", "agent").unwrap();
    assert!(db.keys(&stranger).unwrap().is_empty());

    // The policies also hold for the owner of the tables, unless it is a superuser.
    let role = format!("role_{}", lab.name);
    let admin = connect(&lab.config).await;
    admin
        .batch_execute(&format!(
            "CREATE ROLE {role}; GRANT USAGE ON SCHEMA psyche_session TO {role};
             GRANT ALL ON ALL TABLES IN SCHEMA psyche_session TO {role}; SET ROLE {role}"
        ))
        .await
        .unwrap();
    let count = async |table: &str| -> i64 {
        let sql = format!("SELECT count(*) FROM psyche_session.{table}");
        admin.query_one(&*sql, &[]).await.unwrap().get(0)
    };
    assert_eq!((count("sessions").await, count("lines").await), (0, 0));
    let owner = psys_session_journal::owner_digest(&store::owner());
    for (store, seen) in [("two", 0), ("one", 1)] {
        admin
            .batch_execute(&format!(
                "SET psyche_session.store='{store}'; SET psyche_session.owner='{owner}'"
            ))
            .await
            .unwrap();
        assert_eq!(count("lines").await, seen);
    }
    let forged = format!(
        "INSERT INTO psyche_session.sessions(store,owner,name,session)
         VALUES ('two','{owner}','x','{{}}')"
    );
    assert!(admin.batch_execute(&forged).await.is_err());
    admin
        .batch_execute(&format!(
            "RESET ROLE; DROP OWNED BY {role}; DROP ROLE {role}"
        ))
        .await
        .unwrap();
    lab.close().await;
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL test server"]
async fn file_journals_move_in_whole_and_none_is_lost() {
    let lab = Lab::new().await;
    let root = lab.folder.path();
    let files = Sessions::at(root);
    let before = store::story(&files).await;
    let journals = lab.journals();
    // A program that still writes to the files is waited for.
    let held = open(files.resume(&key("fork")).unwrap(), key("fork"), 7)
        .await
        .unwrap();
    assert_eq!(journals.import_files(), Err(StoreError::Taken));
    drop(held);
    // Two programs of this version can start at once.
    let moved = std::thread::scope(|scope| {
        let other = lab.journals();
        let other = scope.spawn(move || other.import_files().unwrap());
        let here = journals.import_files().unwrap();
        [here, other.join().unwrap()]
    });
    assert!(moved.iter().all(|one| one.kept.is_empty()), "{moved:?}");
    let db = journals.sessions();
    // The session that nobody wrote to has no journal to move.
    assert_eq!(files.keys(&store::owner()).unwrap(), [key("empty")]);
    db.create(&key("empty")).unwrap();
    assert_eq!(seen(&db).await, before);
    assert_eq!(journals.import_files(), Ok(Imported::default()));

    // A session of the same name that differs stays on disk, and so does a damaged one.
    let mut session = create(&files, key("fork")).await;
    exchange(&mut session, "another one", "yes", None).await;
    drop(session);
    drop(create(&files, key("damaged")).await);
    let name = "damaged".bytes().map(|b| format!("{b:02x}"));
    let owner = root.join(psys_session_journal::owner_digest(&store::owner()));
    let path = owner.join(format!("s{}.jsonl", name.collect::<String>()));
    let text = fs::read_to_string(&path).unwrap();
    fs::write(&path, text.replacen("\"m\"", "\"n\"", 1) + &text).unwrap();
    let left = journals.import_files().unwrap();
    assert_eq!((left.sessions, left.kept.len()), (0, 2), "{left:?}");
    assert!(path.exists());
    assert_eq!(seen(&db).await, before);
    lab.close().await;
}

/// Attached files are in one folder for the conversations in the database and for those
/// whose file could not be moved there.
#[tokio::test]
#[ignore = "requires an isolated PostgreSQL test server"]
async fn a_deletion_spares_the_files_of_a_conversation_that_stayed_on_disk() {
    let lab = Lab::new().await;
    let root = lab.folder.path();
    let files = Sessions::at(root);
    for name in ["damaged", "same"] {
        let mut session = create(&files, key(name)).await;
        let plan = format!("%PDF-1.7 {name}");
        exchange(&mut session, "keep this", "yes", Some(plan.as_bytes())).await;
    }
    let owner = root.join(psys_session_journal::owner_digest(&store::owner()));
    let name: String = "damaged".bytes().map(|b| format!("{b:02x}")).collect();
    let path = owner.join(format!("s{name}.jsonl"));
    let text = fs::read_to_string(&path).unwrap();
    fs::write(&path, text.replacen("\"m\"", "\"n\"", 1) + &text).unwrap();
    let journals = lab.journals();
    let db = journals.sessions();
    // Another conversation of this name is in the database already.
    drop(create(&db, key("same")).await);
    let left = journals.import_files().unwrap();
    assert_eq!((left.sessions, left.kept.len()), (0, 2), "{left:?}");

    let main = key("main");
    let mut session = create(&db, main.clone()).await;
    let gone = exchange(&mut session, "drop this", "yes", Some(b"%PDF-1.7 gone")).await;
    let fallen = exchange(&mut session, "and this", "yes", Some(b"%PDF-1.7 fallen")).await;
    assert_eq!(originals(root), 4);
    drop(session);
    // A person deletes one message, and the memory withdraws the other.
    db.clear(&main, &[gone.0]).unwrap();
    assert_eq!(originals(root), 3);
    let mut session = open(db.resume(&main).unwrap(), main.clone(), 2)
        .await
        .unwrap();
    let items = session.items().unwrap();
    let item = items.iter().find(|item| item.seq == fallen.0).unwrap();
    let source = session.line_source(item, 0);
    session.purge_withdrawals(&[source]).await.unwrap();
    assert_eq!(originals(root), 2);
    drop(session);
    lab.close().await;
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL test server"]
async fn every_table_is_in_the_backup_or_made_by_the_target() {
    let lab = Lab::new().await;
    let mut db = connect(&lab.config).await;
    migrate(&mut db).await;
    let plan = Plan::new(&[]).unwrap();
    let sessions = lab.journals().sessions();
    plan.check_registration(&mut db).await.unwrap();
    drop(create(&sessions, key("one")).await);
    plan.check_registration(&mut db).await.unwrap();
    // A later version adds a table and forgets the backup.
    db.batch_execute("CREATE TABLE psyche_session.later (id bigint)")
        .await
        .unwrap();
    let missed = plan.check_registration(&mut db).await.unwrap_err();
    assert!(
        missed.to_string().contains("psyche_session.later"),
        "{missed}"
    );
    drop(sessions);
    lab.close().await;
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL test server"]
async fn a_backup_brings_every_conversation_back() {
    let (lab, target) = (Lab::new().await, Lab::new().await);
    let mut source = connect(&lab.config).await;
    migrate(&mut source).await;
    let sets = tempfile::tempdir().unwrap();
    let sets = sets.path();
    let log = Ledger::create(sets).unwrap();
    log.enroll(&mut source).await.unwrap();
    let plan = Plan::new(&[]).unwrap();
    let large = LargeFiles::built_in(sets.join("files"));
    plan.capture(&mut source, &large, &sets.join("without"), &log)
        .await
        .unwrap();
    let manifest = fs::read_to_string(sets.join("without/manifest")).unwrap();
    assert!(!manifest.contains("psyche_session"));

    let db = lab.journals().sessions();
    store::story(&db).await;
    let mut session = create(&db, key("with a file")).await;
    exchange(&mut session, "look", "ok", Some(b"%PDF-1.7 y")).await;
    let before = seen(&db).await;
    // A backup does not wait for a writer, and keeps it from nothing.
    plan.capture(&mut source, &large, &sets.join("with"), &log)
        .await
        .unwrap();
    let files = serde_json::to_string(&backup_originals(lab.folder.path()).unwrap()).unwrap();
    exchange(&mut session, "after the backup", "ok", None).await;
    plan.verify(&sets.join("with"), &log).await.unwrap();

    let mut empty = connect(&target.config).await;
    migrate(&mut empty).await;
    plan.restore(&mut empty, &sets.join("with"), &sets.join("out"), &log)
        .await
        .unwrap();
    restore_originals(target.folder.path(), serde_json::from_str(&files).unwrap()).unwrap();
    let db = target.journals().sessions();
    assert_eq!(seen(&db).await, before);
    assert_eq!(originals(target.folder.path()), 1);
    let forced = "SELECT bool_and(relforcerowsecurity) FROM pg_class
        WHERE relnamespace='psyche_session'::regnamespace AND relname IN ('sessions','lines')";
    assert!(
        empty
            .query_one(forced, &[])
            .await
            .unwrap()
            .get::<_, bool>(0)
    );
    // The writer goes on, and a new session gets a number of its own.
    let mut session = open(db.resume(&key("fork")).unwrap(), key("fork"), 8)
        .await
        .unwrap();
    exchange(&mut session, "back again", "yes", None).await;
    drop(create(&db, key("new")).await);
    lab.close().await;
    target.close().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires an isolated PostgreSQL test server"]
async fn no_conversation_starts_while_an_upgrade_copies_the_database() {
    for kept_before in [false, true] {
        let (lab, trial) = (Lab::new().await, Lab::new().await);
        if kept_before {
            // The tables are there without a row.
            lab.journals().sessions().list(&store::owner()).unwrap();
        }
        let (mut source, mut clean) = (connect(&lab.config).await, connect(&trial.config).await);
        migrate(&mut source).await;
        migrate(&mut clean).await;
        let sets = tempfile::tempdir().unwrap();
        let log = Ledger::create(sets.path()).unwrap();
        log.enroll(&mut source).await.unwrap();
        let large = LargeFiles::built_in(sets.path().join("files"));
        let set = sets.path().join("set");
        let journals = lab.journals();
        let started = Plan::new(&[])
            .unwrap()
            .upgrade(&mut source, &mut clean, &large, &set, &log, async |_| {
                let writer = tokio::spawn(async move {
                    drop(create(&journals.sessions(), key("first")).await);
                });
                tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                assert!(!writer.is_finished(), "the backup lacks this conversation");
                Ok(())
            })
            .await;
        started.unwrap();
        lab.close().await;
        trial.close().await;
    }
}
