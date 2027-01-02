// SPDX-License-Identifier: AGPL-3.0-only
use psys_storage::{
    large_files::{Bucket, LargeFiles, Sha256},
    recovery::{Checkpoint, Error, Ledger, Plan, Role, Sessions},
};
use sha2::Digest;
use std::{
    env, fs,
    sync::atomic::{AtomicUsize, Ordering},
};
use tokio_postgres::{Client, Config, NoTls};
use uuid::Uuid;

mod common;
use common::Temp;

fn plan() -> Plan {
    Plan::new(&[
        ("app.chat", Role::Conversation),
        ("app.permissions", Role::Permission),
        ("app.work", Role::Unfinished),
        ("app.dates", Role::Schedule),
        ("app.memories", Role::Derived),
        ("app.files", Role::Files),
        ("app.world", Role::Original),
    ])
    .unwrap()
}

async fn connect(config: &Config) -> Client {
    let (client, driver) = config.connect(NoTls).await.unwrap();
    tokio::spawn(driver);
    client
}

async fn databases<F: Future<Output = ()> + Send + 'static>(
    test: impl FnOnce(Client, Client, Temp) -> F,
) {
    let mut config: Config = env::var("PSYCHE_RECOVERY_TEST_URL")
        .expect("disposable PostgreSQL 18 with pgvector")
        .parse()
        .unwrap();
    let admin = connect(&config).await;
    let names =
        ["source", "empty"].map(|prefix| format!("recovery_{prefix}_{}", Uuid::new_v4().simple()));
    let mut clients = vec![];
    for name in &names {
        admin
            .batch_execute(&format!("CREATE DATABASE {name}"))
            .await
            .unwrap();
        let mut db = connect(config.dbname(name)).await;
        let tx = db.transaction().await.unwrap();
        psys_storage::schema::install(&tx).await.unwrap();
        tx.commit().await.unwrap();
        db.batch_execute(
            "CREATE EXTENSION vector; CREATE SCHEMA app;
             CREATE TABLE app.chat(seat bigint,source text,body text);
             CREATE TABLE app.permissions(id text, allowed boolean);
             CREATE TABLE app.work(id text, progress int);
             CREATE TABLE app.dates(id text, due date);
             CREATE TABLE app.memories(seat bigint,source text,words text,embedding vector(2));
             CREATE TABLE app.files(seat bigint,source text,bucket text,sha256 text,size bigint);
             CREATE TABLE app.world(event text, id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
                event_len int GENERATED ALWAYS AS (length(event)) STORED);",
        )
        .await
        .unwrap();
        clients.push(db);
    }
    let result = tokio::spawn(test(clients.remove(0), clients.remove(0), Temp::new())).await;
    for name in names {
        admin
            .batch_execute(&format!("DROP DATABASE {name} WITH (FORCE)"))
            .await
            .unwrap();
    }
    result.unwrap();
}

async fn seed(db: &mut Client, dir: &Temp) -> (Ledger, LargeFiles, [Sha256; 2]) {
    db.batch_execute(
        "INSERT INTO psyche_seat.seats(name,last_record) VALUES ('one',3),('two',0);
         INSERT INTO psyche_seat.sources VALUES (1,'message',1,NULL),(1,'record:1',1,NULL),
          (1,'record:2',1,NULL),(1,'record:3',1,NULL),(2,'message',1,NULL),(1,'unrelated',1,NULL);
         INSERT INTO psyche_seat.records
          SELECT 1,n,'mind','{product,owner,agent}','step'||n,'note',1,body,ARRAY[parent],ARRAY[1]
          FROM (VALUES (1,'withdrawn quote','message'),(2,'withdrawn summary','record:1'),
            (3,'met at the cafe','unrelated')) AS entries(n,body,parent);
         INSERT INTO psyche_seat.edges VALUES (1,'message',1),(1,'record:1',2),(1,'unrelated',3);
         INSERT INTO app.chat VALUES (1,'message','withdrawn words'),(2,'message','other seat');
         INSERT INTO app.memories VALUES (1,'record:2','withdrawn summary','[0,1]'),(2,'message','kept','[1,0]');
         INSERT INTO app.permissions VALUES ('call',true);
         INSERT INTO app.work VALUES ('unfinished',35);
         INSERT INTO app.dates VALUES ('call','2030-01-01');
         INSERT INTO app.world(event) VALUES ('met at the cafe');"
    ).await.unwrap();
    let files = LargeFiles::built_in(dir.0.join("source"));
    let mut hashes = vec![];
    for (seat, bytes) in [(1i64, b"withdrawn file".as_slice()), (2, b"kept file")] {
        let hash = Sha256(sha2::Sha256::digest(bytes).into());
        let len = bytes.len() as i64;
        files
            .streamed()
            .unwrap()
            .take(
                Bucket::Files,
                &hash,
                len as u64,
                &mut futures_util::stream::iter([Ok::<_, ()>(bytes)]),
            )
            .await
            .unwrap();
        db.execute(
            "INSERT INTO app.files VALUES ($1,'message','files',$2,$3)",
            &[&seat, &hash.to_string(), &len],
        )
        .await
        .unwrap();
        hashes.push(hash);
    }
    let log = Ledger::create(&dir.0).unwrap();
    log.enroll(db).await.unwrap();
    (log, files, hashes.try_into().unwrap())
}

#[tokio::test]
async fn old_snapshot_replays_withdrawals_before_publication_and_holds_both_kinds_of_delivery() {
    databases(check_replay).await;
}

async fn check_replay(mut source: Client, mut target: Client, dir: Temp) {
    let (log, files, hashes) = seed(&mut source, &dir).await;
    source.batch_execute(
        "INSERT INTO psyche_seat.memories(seat,owner,project,source,revision,private,working,payload)
         SELECT 1,'owner','harbor',id,1,true,id='message',jsonb_build_object('text',id)
         FROM psyche_seat.sources WHERE seat=1 AND id IN ('message','record:1','record:3')"
    ).await.unwrap();
    let archive = dir.0.join("set");
    let dest = dir.0.join("restored");
    plan()
        .capture(&mut source, &files, &archive, &log)
        .await
        .unwrap();
    log.withdraw(&log.id().to_string(), "one", "message")
        .unwrap();
    // A record created and withdrawn after the snapshot must not lend its ID
    // to an unrelated record in the restored journal.
    log.withdraw(&log.id().to_string(), "one", "record:4")
        .unwrap();
    source
        .execute(
            include_str!("../migrations/withdraw.sql"),
            &[&1i64, &"message"],
        )
        .await
        .unwrap();
    source.batch_execute("UPDATE app.permissions SET allowed=false; UPDATE app.dates SET due='2030-02-01';
             UPDATE app.work SET progress=95; UPDATE app.memories SET embedding='[1,1]'; DELETE FROM app.files").await.unwrap();
    log.dispatch("sent-after-backup", || Ok(())).unwrap();
    let review = plan()
        .restore(&mut target, &archive, &dest, &log)
        .await
        .unwrap();
    let memories = target
        .query_one(
            "SELECT count(*), array_agg(payload->>'text') FILTER (WHERE payload IS NOT NULL)
         FROM psyche_seat.memories",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(memories.get::<_, i64>(0), 3);
    assert_eq!(memories.get::<_, Vec<String>>(1), ["record:3"]);
    let sql = "SELECT (SELECT array_agg(body) FROM app.chat),
                    (SELECT array_agg(words ORDER BY embedding <-> '[0,1]') FROM app.memories),
                    (SELECT count(*) FROM psyche_seat.records WHERE body LIKE 'withdrawn%'),
                    (SELECT event FROM app.world),(SELECT progress FROM app.work),
                    (SELECT embedding::text FROM app.memories),(SELECT count(*) FROM app.files),
                    (SELECT body FROM psyche_seat.records WHERE seq=3),
                    (SELECT last_fall FROM psyche_seat.seats WHERE name='one')";
    let row = target.query_one(sql, &[]).await.unwrap();
    assert_eq!(row.get::<_, Vec<String>>(0), ["other seat"]);
    assert_eq!(row.get::<_, Vec<String>>(1), ["kept"]);
    assert_eq!(row.get::<_, i64>(2), 0);
    assert_eq!(row.get::<_, String>(3), "met at the cafe");
    assert_eq!(row.get::<_, i32>(4), 35);
    assert_eq!(row.get::<_, String>(5), "[1,0]");
    assert_eq!(row.get::<_, i64>(6), 1);
    assert_eq!(row.get::<_, String>(7), "met at the cafe");
    assert_eq!(row.get::<_, i64>(8), 3);
    assert_eq!(
        target
            .query_one("SELECT last_record FROM psyche_seat.seats WHERE id=1", &[])
            .await
            .unwrap()
            .get::<_, i64>(0),
        4
    );
    assert!(!dest.join("files").join(hashes[0].to_string()).exists());
    assert_eq!(
        fs::read(dest.join("files").join(hashes[1].to_string())).unwrap(),
        b"kept file"
    );
    let sent = AtomicUsize::new(0);
    let send = || {
        sent.fetch_add(1, Ordering::SeqCst);
        Ok(())
    };
    // Nothing waits for the review, and what went out before stays out.
    log.dispatch("notify", send).unwrap();
    assert_eq!(sent.load(Ordering::SeqCst), 1);
    let log = Ledger::open(&dir.0, log.checkpoint().unwrap()).unwrap();
    assert_eq!(log.pending_review().unwrap(), Some(review));
    assert!(matches!(
        log.dispatch("sent-after-backup", send),
        Err(Error::AlreadyDelivered)
    ));
    log.dispatch("send", send).unwrap();
    assert_eq!(sent.load(Ordering::SeqCst), 2);
    log.confirm(review).unwrap();
    assert!(
        plan()
            .restore(&mut target, &archive, &dir.0.join("other"), &log)
            .await
            .is_err()
    );
    target
        .batch_execute(
            "INSERT INTO psyche_seat.seats(name) VALUES ('fresh');
            INSERT INTO app.world(event) VALUES ('new day')",
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn corruption_or_missing_database_vector_or_file_is_rejected_before_restore() {
    databases(|mut source, mut target, dir| async move {
        let (log, files, hashes) = seed(&mut source, &dir).await;
        let set = dir.0.join("snapshot");
        plan()
            .capture(&mut source, &files, &set, &log)
            .await
            .unwrap();
        for file in [
            set.join("manifest"),
            set.join("app.chat.copy"),
            set.join("app.memories.copy"),
            set.join("files").join(hashes[0].to_string()),
        ] {
            let good = fs::read(&file).unwrap();
            for damage in [true, false] {
                if damage {
                    let mut bad = good.clone();
                    bad[0] ^= 1;
                    fs::write(&file, bad).unwrap();
                } else {
                    fs::remove_file(&file).unwrap();
                }
                assert!(plan().verify(&set, &log).await.is_err());
                assert!(
                    plan()
                        .restore(&mut target, &set, &dir.0.join("out"), &log)
                        .await
                        .is_err()
                );
                assert!(!dir.0.join("out").exists());
                assert_eq!(
                    target
                        .query_one("SELECT count(*) FROM psyche_seat.records", &[])
                        .await
                        .unwrap()
                        .get::<_, i64>(0),
                    0
                );
                fs::write(&file, &good).unwrap();
            }
        }
        fs::remove_file(dir.0.join("source/files").join(hashes[1].to_string())).unwrap();
        assert!(
            plan()
                .capture(&mut source, &files, &dir.0.join("incomplete"), &log)
                .await
                .is_err()
        );
    })
    .await;
}

#[tokio::test]
async fn upgrade_never_starts_on_equal_counts_but_different_chat_permission_or_work() {
    databases(check_upgrade).await;
}

async fn check_upgrade(mut source: Client, mut target: Client, dir: Temp) {
    let (log, files, _) = seed(&mut source, &dir).await;
    let runs = AtomicUsize::new(0);
    let changes = [
        ("chat", "body='changed'"),
        ("permissions", "allowed=false"),
        ("work", "progress=1"),
    ];
    for (i, (table, change)) in changes.iter().enumerate() {
        target.batch_execute(&format!(
               "CREATE FUNCTION app.change() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN NEW.{change}; RETURN NEW; END $$;
                CREATE TRIGGER drift BEFORE INSERT ON app.{table} FOR EACH ROW EXECUTE FUNCTION app.change()")).await.unwrap();
        let result = plan()
            .upgrade(
                &mut source,
                &mut target,
                &files,
                &dir.0.join(format!("trial-{i}")),
                &log,
                async |tx| {
                    tx.batch_execute("UPDATE app.work SET progress=90").await?;
                    runs.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                },
            )
            .await;
        assert!(matches!(result, Err(Error::Mismatch(_))), "{result:?}");
        target
            .batch_execute(&format!(
                "DROP TRIGGER drift ON app.{table}; DROP FUNCTION app.change()"
            ))
            .await
            .unwrap();
    }
    assert_eq!(runs.load(Ordering::SeqCst), 0);
    plan()
        .upgrade(
            &mut source,
            &mut target,
            &files,
            &dir.0.join("trial-good"),
            &log,
            async |tx| {
                tx.batch_execute("UPDATE app.work SET progress=90").await?;
                runs.fetch_add(1, Ordering::SeqCst);
                Ok(())
            },
        )
        .await
        .unwrap();
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    assert!(log.pending_review().unwrap().is_none());
}

#[tokio::test]
async fn one_snapshot_even_if_rows_and_references_change_mid_copy() {
    databases(|mut source, mut target, dir| async move {
        let (log, files, hashes) = seed(&mut source, &dir).await;
        let db: String = source
            .query_one("SELECT current_database()", &[])
            .await
            .unwrap()
            .get(0);
        let mut config: Config = env::var("PSYCHE_RECOVERY_TEST_URL")
            .unwrap()
            .parse()
            .unwrap();
        let mut writer = connect(config.dbname(&db)).await;
        let exclusive = writer.transaction().await.unwrap();
        exclusive
            .batch_execute("LOCK TABLE app.files IN ACCESS EXCLUSIVE MODE")
            .await
            .unwrap();
        let attempted = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            plan().capture(&mut source, &files, &dir.0.join("blocked"), &log),
        )
        .await;
        assert!(
            matches!(attempted, Ok(Err(Error::Database(_)))),
            "capture started during an exclusive rewrite"
        );
        exclusive.rollback().await.unwrap();
        let block = writer.transaction().await.unwrap();
        let set = dir.0.join("set");
        let out = dir.0.join("out");
        let change = async {
            // A seat COPY proves the backup transaction has taken its snapshot.
            while !set.join("psyche_seat.records.copy").exists() {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            block
                .batch_execute(
                    "DELETE FROM app.chat; DELETE FROM app.memories; DELETE FROM app.files",
                )
                .await
                .unwrap();
            block.commit().await.unwrap();
        };
        let plan = plan();
        let copy = plan.capture(&mut source, &files, &set, &log);
        let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            tokio::join!(copy, change)
        })
        .await
        .unwrap();
        result.unwrap();
        plan.restore(&mut target, &set, &out, &log).await.unwrap();
        for table in ["chat", "memories", "files"] {
            let sql = format!("SELECT count(*) FROM app.{table}");
            assert_eq!(
                target.query_one(&*sql, &[]).await.unwrap().get::<_, i64>(0),
                2
            );
        }
        for hash in hashes {
            assert!(out.join("files").join(hash.to_string()).is_file());
        }
    })
    .await;
}

#[tokio::test]
async fn broken_erasure_or_missing_provenance_never_publishes_originals() {
    databases(|mut source, mut target, dir| async move {
        let (log, files, _) = seed(&mut source, &dir).await;
        let set = dir.0.join("set");
        let dest = dir.0.join("new");
        plan()
            .capture(&mut source, &files, &set, &log)
            .await
            .unwrap();
        log.withdraw(&log.id().to_string(), "one", "message")
            .unwrap();
        target
            .batch_execute("ALTER TABLE psyche_seat.sources DISABLE TRIGGER erase_fallen")
            .await
            .unwrap();
        assert!(matches!(
            plan().restore(&mut target, &set, &dest, &log).await,
            Err(Error::Mismatch(_))
        ));
        assert!(!dest.exists());
        assert!(
            target
                .query_opt("SELECT FROM app.chat LIMIT 1", &[])
                .await
                .unwrap()
                .is_none()
        );
        target
            .batch_execute("ALTER TABLE psyche_seat.sources ENABLE TRIGGER erase_fallen")
            .await
            .unwrap();
        source
            .batch_execute("DELETE FROM psyche_seat.edges WHERE child=2")
            .await
            .unwrap();
        let incomplete = dir.0.join("incomplete");
        assert!(matches!(
            plan().capture(&mut source, &files, &incomplete, &log).await,
            Err(Error::Mismatch(_))
        ));
    })
    .await;
}

#[tokio::test]
async fn a_history_trigger_cannot_recreate_a_forgotten_memory_during_replay() {
    databases(|mut source, mut target, dir| async move {
        let (log, files, _) = seed(&mut source, &dir).await;
        let set = dir.0.join("set");
        plan()
            .capture(&mut source, &files, &set, &log)
            .await
            .unwrap();
        log.withdraw(&log.id().to_string(), "one", "message")
            .unwrap();
        target
            .batch_execute(
                "CREATE FUNCTION app.history() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN INSERT INTO app.memories VALUES (OLD.seat, OLD.source, OLD.body, '[0,1]');
             RETURN OLD; END $$;
             CREATE TRIGGER keep_history AFTER DELETE ON app.chat
             FOR EACH ROW EXECUTE FUNCTION app.history()",
            )
            .await
            .unwrap();
        let result = plan()
            .restore(&mut target, &set, &dir.0.join("restored"), &log)
            .await;
        assert!(matches!(result, Err(Error::Mismatch(_))));
        assert!(
            target
                .query_opt("SELECT FROM app.memories LIMIT 1", &[])
                .await
                .unwrap()
                .is_none()
        );
    })
    .await;
}

#[tokio::test]
async fn first_rehearsal_of_each_new_snapshot_can_start_the_upgrade() {
    databases(|mut source, mut target, dir| async move {
        let (log, files, _) = seed(&mut source, &dir).await;
        for i in 0..2 {
            plan()
                .upgrade(
                    &mut source,
                    &mut target,
                    &files,
                    &dir.0.join(format!("new-{i}")),
                    &log,
                    async |tx| {
                        tx.execute("UPDATE app.work SET progress=progress+1", &[])
                            .await?;
                        Ok(())
                    },
                )
                .await
                .unwrap();
        }
        assert_eq!(
            source
                .query_one("SELECT progress FROM app.work", &[])
                .await
                .unwrap()
                .get::<_, i32>(0),
            37
        );
    })
    .await;
}

#[tokio::test]
async fn recomputed_permission_drift_blocks_rehearsal_and_restore() {
    databases(check_generated_permission).await;
}

async fn check_generated_permission(mut source: Client, mut target: Client, dir: Temp) {
    let (log, files, _) = seed(&mut source, &dir).await;
    for db in [&source, &target] {
        db.batch_execute(
                "CREATE FUNCTION app.check_mail(v boolean) RETURNS boolean LANGUAGE sql IMMUTABLE AS 'SELECT v';
                 ALTER TABLE app.permissions ADD COLUMN can_send boolean GENERATED ALWAYS AS (app.check_mail(allowed)) STORED;
                 CREATE OR REPLACE FUNCTION app.check_mail(v boolean) RETURNS boolean LANGUAGE sql IMMUTABLE AS 'SELECT NOT v'"
            ).await.unwrap();
    }
    let set = dir.0.join("set");
    plan()
        .capture(&mut source, &files, &set, &log)
        .await
        .unwrap();
    let restored = plan()
        .restore(&mut target, &set, &dir.0.join("files"), &log)
        .await;
    assert!(matches!(restored,Err(Error::Mismatch(name)) if name=="app.permissions"));
    let result: Result<(), Error> = plan()
        .upgrade(
            &mut source,
            &mut target,
            &files,
            &dir.0.join("next"),
            &log,
            async |_| panic!("changed authorization admitted"),
        )
        .await;
    assert!(matches!(result,Err(Error::Mismatch(name)) if name=="app.permissions"));
}

#[tokio::test]
async fn restoring_an_older_branch_reserves_later_ids_including_absent_seats() {
    databases(check_record_numbers).await;
}

async fn check_record_numbers(mut source: Client, mut target: Client, dir: Temp) {
    let (log, files, _) = seed(&mut source, &dir).await;
    let old = dir.0.join("old");
    plan()
        .capture(&mut source, &files, &old, &log)
        .await
        .unwrap();
    source.batch_execute(
            "UPDATE psyche_seat.seats SET last_record=4 WHERE id=1;
             INSERT INTO psyche_seat.sources VALUES(1,'record:4',1,NULL);
             INSERT INTO psyche_seat.records VALUES(1,4,'world','{product,owner,agent}','event','fact',4,'cafe','{}','{}')"
        ).await.unwrap();
    plan()
        .capture(&mut source, &files, &dir.0.join("new"), &log)
        .await
        .unwrap();
    log.withdraw(&log.id().to_string(), "after-backup", "record:7")
        .unwrap();
    plan()
        .restore(&mut target, &old, &dir.0.join("files"), &log)
        .await
        .unwrap();
    let reserved = target
        .query(
            "SELECT name,last_record FROM psyche_seat.seats ORDER BY name",
            &[],
        )
        .await
        .unwrap();
    let ids: Vec<(&str, i64)> = reserved.iter().map(|r| (r.get(0), r.get(1))).collect();
    assert_eq!(ids, [("after-backup", 7), ("one", 4), ("two", 0)]);
}

#[tokio::test]
async fn database_only_backup_restores_from_a_separate_parent_directory() {
    databases(|mut source, mut target, dir| async move {
        let (log, files, _) = seed(&mut source, &dir).await;
        source.batch_execute("DELETE FROM app.files").await.unwrap();
        // The hub shares the database and stays out of the backup.
        let tx = source.transaction().await.unwrap();
        psys_storage::schema::install_fleet(&tx).await.unwrap();
        tx.batch_execute("INSERT INTO psyche_fleet.hubs VALUES ('main')")
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let parent = dir.0.join("database-only");
        fs::create_dir(&parent).unwrap();
        let set = parent.join("archive");
        plan()
            .capture(&mut source, &files, &set, &log)
            .await
            .unwrap();
        plan()
            .restore(&mut target, &set, &dir.0.join("out"), &log)
            .await
            .unwrap();
        assert_eq!(
            target
                .query_one("SELECT progress FROM app.work", &[])
                .await
                .unwrap()
                .get::<_, i32>(0),
            35
        );
        let sql = "SELECT to_regclass('psyche_fleet.hubs') IS NULL";
        assert!(target.query_one(sql, &[]).await.unwrap().get::<_, bool>(0));
    })
    .await;
}

#[tokio::test]
async fn rehearsal_accepts_only_the_copies_removed_by_a_committed_withdrawal() {
    databases(check_withdrawn_rehearsal).await;
}

async fn check_withdrawn_rehearsal(mut source: Client, mut target: Client, dir: Temp) {
    let (log, files, _) = seed(&mut source, &dir).await;
    log.withdraw(&log.id().to_string(), "one", "message")
        .unwrap();
    source
        .execute(
            include_str!("../migrations/withdraw.sql"),
            &[&1i64, &"message"],
        )
        .await
        .unwrap();
    // The seat has erased the originals. Product copies may still await cleanup.
    target
        .batch_execute(
            "CREATE FUNCTION app.drift() RETURNS trigger LANGUAGE plpgsql AS $$
            BEGIN UPDATE app.chat SET body='unrelated change' WHERE seat=2; RETURN OLD; END $$;
         CREATE TRIGGER drift AFTER DELETE ON app.chat FOR EACH ROW EXECUTE FUNCTION app.drift()",
        )
        .await
        .unwrap();
    let result: Result<(), Error> = plan()
        .upgrade(
            &mut source,
            &mut target,
            &files,
            &dir.0.join("drift"),
            &log,
            async |_| panic!("changed surviving conversation admitted"),
        )
        .await;
    assert!(matches!(result, Err(Error::Mismatch(name)) if name == "app.chat"));
    target
        .batch_execute("DROP TRIGGER drift ON app.chat")
        .await
        .unwrap();
    plan()
        .upgrade(
            &mut source,
            &mut target,
            &files,
            &dir.0.join("clean"),
            &log,
            async |tx| {
                tx.execute("UPDATE app.work SET progress=40", &[]).await?;
                Ok(())
            },
        )
        .await
        .unwrap();
    assert_eq!(
        source
            .query_one("SELECT progress FROM app.work", &[])
            .await
            .unwrap()
            .get::<_, i32>(0),
        40
    );
}

#[tokio::test]
async fn restore_rejects_survivor_or_permission_drift_during_withdrawal() {
    databases(check_survivors).await;
}

async fn check_survivors(mut source: Client, mut target: Client, dir: Temp) {
    let (log, files, _) = seed(&mut source, &dir).await;
    let set = dir.0.join("before");
    plan()
        .capture(&mut source, &files, &set, &log)
        .await
        .unwrap();
    log.withdraw(&log.id().to_string(), "one", "message")
        .unwrap();
    for (name, change) in [
        ("app.chat", "UPDATE app.chat SET body='drift' WHERE seat=2"),
        (
            "app.permissions",
            "UPDATE app.permissions SET allowed=false",
        ),
        ("app.world", "DELETE FROM app.world"),
        ("app.world", "PERFORM setval('app.world_id_seq',1,false)"),
        (
            "psyche_seat.records",
            "UPDATE psyche_seat.records SET body='drift' WHERE seq=3",
        ),
    ] {
        target.batch_execute(&format!(
            "CREATE FUNCTION app.drift() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN {change}; RETURN OLD; END $$;
             CREATE TRIGGER drift AFTER DELETE ON app.chat FOR EACH ROW EXECUTE FUNCTION app.drift()"
        )).await.unwrap();
        let dest = dir.0.join("out");
        let result = plan().restore(&mut target, &set, &dest, &log).await;
        assert!(
            matches!(&result, Err(Error::Mismatch(table)) if table == name),
            "{name} {result:?}"
        );
        assert!(!dest.exists());
        assert!(log.pending_review().unwrap().is_none());
        assert!(
            target
                .query_opt("SELECT FROM app.world", &[])
                .await
                .unwrap()
                .is_none()
        );
        target
            .batch_execute("DROP TRIGGER drift ON app.chat; DROP FUNCTION app.drift()")
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn upgrade_excludes_row_locking_writers_before_starting_the_rehearsal() {
    databases(check_writer_lock).await;
}

async fn check_writer_lock(mut source: Client, mut target: Client, dir: Temp) {
    let (log, files, _) = seed(&mut source, &dir).await;
    let name: String = source
        .query_one("SELECT current_database()", &[])
        .await
        .unwrap()
        .get(0);
    let mut config: Config = env::var("PSYCHE_RECOVERY_TEST_URL")
        .unwrap()
        .parse()
        .unwrap();
    let mut writer = connect(config.dbname(&name)).await;
    let held = writer.transaction().await.unwrap();
    let lock = "SELECT id FROM psyche_seat.seats WHERE id=1 FOR UPDATE NOWAIT";
    held.query_one(lock, &[]).await.unwrap();
    let set = dir.0.join("trial");
    let result = plan()
        .upgrade(&mut source, &mut target, &files, &set, &log, async |_| {
            Ok(())
        })
        .await;
    assert!(
        matches!(result, Err(Error::Database(ref e)) if e.code() == Some(&tokio_postgres::error::SqlState::LOCK_NOT_AVAILABLE)),
        "{result:?}"
    );
    assert!(!set.exists());
    held.rollback().await.unwrap();
    writer
        .batch_execute("SET lock_timeout='300ms'")
        .await
        .unwrap();
    plan()
        .upgrade(&mut source, &mut target, &files, &set, &log, async |tx| {
            let error = writer.query_one(lock, &[]).await.unwrap_err();
            assert_eq!(
                error.code(),
                Some(&tokio_postgres::error::SqlState::LOCK_NOT_AVAILABLE)
            );
            tx.execute("UPDATE psyche_seat.seats SET fence=fence+1 WHERE id=1", &[])
                .await?;
            Ok(())
        })
        .await
        .unwrap();
    writer.query_one(lock, &[]).await.unwrap();
}

#[tokio::test]
async fn owned_sequences_keep_deleted_rolled_back_and_uncalled_positions() {
    databases(check_sequences).await;
}

async fn check_sequences(mut source: Client, mut target: Client, dir: Temp) {
    let (log, files, _) = seed(&mut source, &dir).await;
    for db in [&source, &target] {
        db.batch_execute(
            "ALTER TABLE app.work ADD COLUMN n bigserial;
             ALTER TABLE app.dates ADD COLUMN id_num bigint GENERATED BY DEFAULT AS IDENTITY
                 (INCREMENT BY -3 START WITH -5)",
        )
        .await
        .unwrap();
    }
    source
        .batch_execute(
            "INSERT INTO app.world(event) SELECT 'day' FROM generate_series(2,10);
         DELETE FROM app.world WHERE id>5;",
        )
        .await
        .unwrap();
    source
        .batch_execute(
            "BEGIN; INSERT INTO app.world(event) VALUES ('undone'); ROLLBACK;
         SELECT setval('app.work_n_seq', 87, false);
         SELECT setval('app.dates_id_num_seq', -50, true)",
        )
        .await
        .unwrap();
    let set = dir.0.join("trial");
    plan()
        .upgrade(&mut source, &mut target, &files, &set, &log, async |_| {
            Ok(())
        })
        .await
        .unwrap();
    let trial = target
        .query_one("SELECT last_value,is_called FROM app.world_id_seq", &[])
        .await
        .unwrap();
    assert_eq!(
        (trial.get::<_, i64>(0), trial.get::<_, bool>(1)),
        (1, false)
    );
    target
        .batch_execute("ALTER SEQUENCE app.dates_id_num_seq INCREMENT BY -1")
        .await
        .unwrap();
    let bad = plan()
        .restore(&mut target, &set, &dir.0.join("bad"), &log)
        .await;
    assert!(matches!(bad, Err(Error::Mismatch(name)) if name == "app.dates"));
    target
        .batch_execute("ALTER SEQUENCE app.dates_id_num_seq INCREMENT BY -3")
        .await
        .unwrap();
    source
        .batch_execute("SELECT nextval('app.world_id_seq')")
        .await
        .unwrap();
    plan()
        .restore(&mut target, &set, &dir.0.join("out"), &log)
        .await
        .unwrap();
    let row = target.query_one(
        "SELECT nextval('app.world_id_seq'),nextval('app.work_n_seq'),nextval('app.dates_id_num_seq')", &[]
    ).await.unwrap();
    assert_eq!(
        (
            row.get::<_, i64>(0),
            row.get::<_, i64>(1),
            row.get::<_, i64>(2)
        ),
        (12, 87, -53)
    );
}

#[path = "recovery/dependencies.rs"]
mod dependencies;
#[path = "recovery/forge.rs"]
mod forge;
#[cfg(unix)]
#[path = "recovery/git_server.rs"]
mod git_server;
#[path = "recovery/large_files.rs"]
mod large_files;
#[path = "recovery/registration.rs"]
mod registration;
#[path = "recovery/search.rs"]
mod search;

#[tokio::test]
async fn product_schemas_follow_seat_visibility_and_withdrawal_across_restore() {
    databases(check_products).await;
}

async fn check_products(mut db: Client, mut target: Client, dir: Temp) {
    use psys_storage::products::{bind, migrate, scope};
    use std::collections::BTreeMap;
    let (log, files, _) = seed(&mut db, &dir).await;
    let create = "CREATE TABLE items (body text)";
    let schema = |name: &str, sql: &str| BTreeMap::from([(name.to_owned(), vec![sql.to_owned()])]);
    let docs = schema("product_docs", create);
    let mut inbox = schema("product_inbox", create);
    for bad in ["psyche_seat", "pg_catalog", "public", "product_foo.bar"] {
        assert!(
            migrate(&mut db, "inbox", &schema(bad, create))
                .await
                .is_err()
        );
    }
    for sql in [
        "CREATE TABLE psyche_seat.items (body text)",
        "CREATE TABLE items (body text); DROP TABLE psyche_seat.sources",
        "ALTER TABLE product_docs.items ADD COLUMN title text",
    ] {
        assert!(
            migrate(&mut db, "inbox", &schema("product_inbox", sql))
                .await
                .is_err()
        );
    }
    migrate(&mut db, "docs", &docs).await.unwrap();
    migrate(&mut db, "inbox", &inbox).await.unwrap();
    assert!(migrate(&mut db, "other", &docs).await.is_err());
    assert!(
        migrate(
            &mut db,
            "docs",
            &schema("product_docs", "CREATE TABLE items (other text)")
        )
        .await
        .is_err()
    );
    db.batch_execute(
        "INSERT INTO product_docs.items VALUES (1,'unrelated','document');
        INSERT INTO product_inbox.items VALUES (2,'message','private')",
    )
    .await
    .unwrap();
    let partial = inbox.clone();
    inbox.extend(schema("product_archive", create));
    migrate(&mut db, "inbox", &inbox).await.unwrap();
    for omitted in [partial, BTreeMap::new()] {
        assert!(matches!(
            migrate(&mut db, "inbox", &omitted).await,
            Err(Error::Registration)
        ));
    }
    inbox
        .get_mut("product_inbox")
        .unwrap()
        .push("ALTER TABLE items ADD COLUMN title text".into());
    migrate(&mut db, "inbox", &inbox).await.unwrap();
    migrate(&mut db, "inbox", &inbox).await.unwrap();
    assert!(
        db.query("SELECT title FROM product_docs.items", &[])
            .await
            .is_err()
    );
    let role = format!("reader_{}", Uuid::new_v4().simple());
    db.batch_execute(&format!("CREATE ROLE {role}"))
        .await
        .unwrap();
    db.batch_execute(&format!("GRANT pg_read_all_data TO {role}"))
        .await
        .unwrap();
    assert!(bind(&mut db, "inbox", "one", &role).await.is_err());
    db.batch_execute(&format!("REVOKE pg_read_all_data FROM {role}"))
        .await
        .unwrap();
    migrate(&mut target, "docs", &docs).await.unwrap();
    migrate(&mut target, "inbox", &inbox).await.unwrap();
    for client in [&mut db, &mut target] {
        bind(client, "inbox", "one", &role).await.unwrap();
    }
    assert!(bind(&mut db, "inbox", "two", &role).await.is_err());
    let login = format!("SET LOCAL ROLE {role}");
    let tx = db.transaction().await.unwrap();
    tx.batch_execute(&login).await.unwrap();
    scope(&tx, 1).await.unwrap();
    tx.batch_execute(
        "INSERT INTO product_inbox.items VALUES (1,'message','original',NULL),
        (1,'record:2','summary',NULL),(1,'record:3','kept','subject')",
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    for sql in [
        "SELECT * FROM psyche_seat.records",
        "SELECT * FROM product_docs.items",
        "INSERT INTO product_inbox.items VALUES (2,'message','wrong',NULL)",
        "INSERT INTO product_inbox.items VALUES (1,'missing','orphan',NULL)",
        "UPDATE product_inbox.items SET source='unrelated'",
    ] {
        let tx = db.transaction().await.unwrap();
        tx.batch_execute(&login).await.unwrap();
        scope(&tx, 1).await.unwrap();
        assert!(tx.batch_execute(sql).await.is_err(), "{sql}");
    }
    let tx = db.transaction().await.unwrap();
    tx.batch_execute(&login).await.unwrap();
    assert!(
        tx.query("SELECT * FROM product_inbox.items", &[])
            .await
            .unwrap()
            .is_empty()
    );
    scope(&tx, 1).await.unwrap();
    assert_eq!(
        tx.query("SELECT * FROM product_inbox.items", &[])
            .await
            .unwrap()
            .len(),
        3
    );
    tx.rollback().await.unwrap();
    let set = dir.0.join("products");
    plan().capture(&mut db, &files, &set, &log).await.unwrap();
    plan().verify(&set, &log).await.unwrap();
    let part = set.join("product_inbox.items.copy");
    let saved = fs::read(&part).unwrap();
    fs::write(&part, b"tampered").unwrap();
    assert!(plan().verify(&set, &log).await.is_err());
    fs::write(&part, saved).unwrap();
    log.withdraw(&log.id().to_string(), "one", "message")
        .unwrap();
    db.execute(
        include_str!("../migrations/withdraw.sql"),
        &[&1i64, &"message"],
    )
    .await
    .unwrap();
    db.batch_execute("UPDATE product_inbox.items SET title='later'")
        .await
        .unwrap();
    target
        .batch_execute("ALTER TABLE product_inbox.items DISABLE ROW LEVEL SECURITY")
        .await
        .unwrap();
    let dest = dir.0.join("restored");
    assert!(
        plan()
            .restore(&mut target, &set, &dest, &log)
            .await
            .is_err()
    );
    target
        .batch_execute("ALTER TABLE product_inbox.items ENABLE ROW LEVEL SECURITY")
        .await
        .unwrap();
    target
        .batch_execute(
            "CREATE OR REPLACE TRIGGER product_source AFTER UPDATE ON product_inbox.items
        FOR EACH ROW EXECUTE FUNCTION psyche_product.check_source()",
        )
        .await
        .unwrap();
    assert!(matches!(plan().restore(&mut target,&set,&dest,&log).await,
        Err(Error::Mismatch(name)) if name=="product_inbox.items"));
    target
        .batch_execute(
            "CREATE OR REPLACE TRIGGER product_source AFTER INSERT OR UPDATE ON product_inbox.items
        FOR EACH ROW EXECUTE FUNCTION psyche_product.check_source()",
        )
        .await
        .unwrap();
    plan()
        .restore(&mut target, &set, &dest, &log)
        .await
        .unwrap();
    for (client, title) in [(&mut target, "subject"), (&mut db, "later")] {
        let tx = client.transaction().await.unwrap();
        tx.batch_execute(&login).await.unwrap();
        scope(&tx, 1).await.unwrap();
        let row = tx
            .query_one("SELECT body,title,source FROM product_inbox.items", &[])
            .await
            .unwrap();
        assert_eq!(
            (
                row.get::<_, &str>(0),
                row.get::<_, &str>(1),
                row.get::<_, &str>(2)
            ),
            ("kept", title, "record:3")
        );
        scope(&tx, 2).await.unwrap();
        assert!(
            tx.query("SELECT * FROM product_inbox.items", &[])
                .await
                .unwrap()
                .is_empty()
        );
        tx.rollback().await.unwrap();
        let row = client.query_one("SELECT (SELECT count(*) FROM product_inbox.items),
            (SELECT body FROM product_docs.items),(SELECT count(*) FROM psyche_seat.records WHERE body LIKE 'withdrawn%')",&[]).await.unwrap();
        assert_eq!(
            (
                row.get::<_, i64>(0),
                row.get::<_, &str>(1),
                row.get::<_, i64>(2)
            ),
            (2, "document", 0)
        );
        client
            .batch_execute(&format!("DROP OWNED BY {role}"))
            .await
            .unwrap();
    }
    db.batch_execute(&format!("DROP ROLE {role}"))
        .await
        .unwrap();
}

#[tokio::test]
async fn manually_registered_product_prefix_still_restores() {
    databases(|mut db, mut target, dir| async move {
        let (log, files, _) = seed(&mut db, &dir).await;
        for client in [&db, &target] {
            client
                .batch_execute(
                    "CREATE SCHEMA product_legacy;
                ALTER TABLE app.permissions SET SCHEMA product_legacy",
                )
                .await
                .unwrap();
        }
        let legacy = Plan::new(&[
            ("app.chat", Role::Conversation),
            ("product_legacy.permissions", Role::Permission),
            ("app.work", Role::Unfinished),
            ("app.dates", Role::Schedule),
        ])
        .unwrap();
        let set = dir.0.join("backup");
        legacy.capture(&mut db, &files, &set, &log).await.unwrap();
        legacy
            .restore(&mut target, &set, &dir.0.join("new"), &log)
            .await
            .unwrap();
        assert!(
            target
                .query_one("SELECT allowed FROM product_legacy.permissions", &[])
                .await
                .unwrap()
                .get::<_, bool>(0)
        );
    })
    .await;
}

#[tokio::test]
async fn product_inserts_wait_for_revisions_but_updates_do_not_wait_on_withdrawal() {
    databases(|mut db, _, dir| async move {
        use psys_storage::products::migrate;
        seed(&mut db, &dir).await;
        let schemas = [(
            "product_mail".into(),
            vec!["CREATE TABLE notes (body text)".into()],
        )]
        .into();
        migrate(&mut db, "mail", &schemas).await.unwrap();
        db.batch_execute("INSERT INTO product_mail.notes VALUES (1,'message','old')")
            .await
            .unwrap();
        let mut config: Config = env::var("PSYCHE_RECOVERY_TEST_URL")
            .unwrap()
            .parse()
            .unwrap();
        let name: String = db
            .query_one("SELECT current_database()", &[])
            .await
            .unwrap()
            .get(0);
        let mut writer = connect(config.dbname(&name)).await;
        let revision = db.transaction().await.unwrap();
        revision
            .batch_execute(
                "UPDATE psyche_seat.sources SET revision=2 WHERE seat=1 AND id='message'",
            )
            .await
            .unwrap();
        let pid: i32 = writer
            .query_one("SELECT pg_backend_pid()", &[])
            .await
            .unwrap()
            .get(0);
        let insert = writer
            .batch_execute("INSERT INTO product_mail.notes VALUES (1,'message','concurrent')");
        let release = async {
            loop {
                let blocked: bool = revision
                    .query_one(
                        "SELECT pg_backend_pid() = ANY(pg_blocking_pids($1))",
                        &[&pid],
                    )
                    .await
                    .unwrap()
                    .get(0);
                if blocked {
                    break;
                }
                tokio::task::yield_now().await;
            }
            revision.commit().await
        };
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::try_join!(insert, release)
        })
        .await
        .unwrap()
        .unwrap();
        assert_eq!(
            writer
                .query("SELECT FROM product_mail.notes", &[])
                .await
                .unwrap()
                .len(),
            2
        );
        let withdrawal = db.transaction().await.unwrap();
        withdrawal
            .batch_execute(
                "SELECT FROM psyche_seat.sources WHERE seat=1 AND id='message' FOR UPDATE",
            )
            .await
            .unwrap();
        let edit = writer.transaction().await.unwrap();
        edit.batch_execute("SET LOCAL lock_timeout='1s'; UPDATE product_mail.notes SET body='new'")
            .await
            .unwrap();
        edit.commit().await.unwrap();
        withdrawal
            .execute(
                include_str!("../migrations/withdraw.sql"),
                &[&1i64, &"message"],
            )
            .await
            .unwrap();
        withdrawal.commit().await.unwrap();
        assert!(
            writer
                .query("SELECT FROM product_mail.notes", &[])
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            writer
                .batch_execute("INSERT INTO product_mail.notes VALUES (1,'message','late')")
                .await
                .is_err()
        );
    })
    .await;
}

#[tokio::test]
async fn previous_v2_snapshot_round_trips_without_rewriting_the_archive() {
    databases(|_, mut target, dir| async move {
        // Captured on PostgreSQL 18 on the pre-upgrade writer, with the ledger retained separately.
        let set = dir.0.join("previous");
        fs::create_dir(&set).unwrap();
        let mut parts = include_str!("common/backup-v2.txt").split("-- ").skip(1);
        let (_, ledger) = parts.next().unwrap().split_once('\n').unwrap();
        fs::write(dir.0.join("recovery.log"), ledger).unwrap();
        for part in parts {
            let (name, bytes) = part.split_once('\n').unwrap();
            fs::write(set.join(name), bytes).unwrap();
        }
        let checkpoint = Checkpoint {
            ledger: "25967b5b-ea17-4c35-bf5c-8fef00b232e2".parse().unwrap(),
            head: "ba618df39d1117a0a6130ac72ebc478f979fa2e22cafab11efa3c1c02536062d"
                .parse()
                .unwrap(),
        };
        fs::write(dir.0.join("recovery.head"), checkpoint.head.0).unwrap();
        let log = Ledger::open(&dir.0, checkpoint).unwrap();
        let plan = Plan::new(&[
            ("app.chat", Role::Conversation),
            ("app.permissions", Role::Permission),
            ("app.work", Role::Unfinished),
            ("app.dates", Role::Schedule),
        ])
        .unwrap();
        let dest = dir.0.join("restored");
        plan.restore(&mut target, &set, &dest, &log).await.unwrap();
        let current = dir.0.join("current");
        plan.capture(&mut target, &LargeFiles::built_in(dest), &current, &log)
            .await
            .unwrap();
        // Includes every row, the journal binding, receipt and sequence position.
        assert_eq!(
            fs::read_to_string(current.join("manifest")).unwrap(),
            fs::read_to_string(set.join("manifest")).unwrap()
        );
    })
    .await;
}

#[tokio::test]
async fn unsupported_seat_history_stops_restore_before_import() {
    databases(|mut source, mut target, dir| async move {
        let (log, files, _) = seed(&mut source, &dir).await;
        let set = dir.0.join("set");
        plan()
            .capture(&mut source, &files, &set, &log)
            .await
            .unwrap();
        for (sql, history) in [
            (
                "DELETE FROM psyche_seat.migrations WHERE version=3",
                "[1, 2, 4, 5, 6, 7, 8]",
            ),
            (
                "INSERT INTO psyche_seat.migrations VALUES (3),(9)",
                "[1, 2, 3, 4, 5, 6, 7, 8, 9]",
            ),
            (
                "DELETE FROM psyche_seat.migrations WHERE version>5; DROP TABLE psyche_product.history",
                "[1, 2, 3, 4, 5]",
            ),
            (
                "DELETE FROM psyche_seat.migrations WHERE version>4; DROP TABLE psyche_seat.recovery",
                "[1, 2, 3, 4]",
            ),
            ("TRUNCATE psyche_seat.migrations", "[]"),
        ] {
            target.batch_execute(sql).await.unwrap();
            let err = plan()
                .restore(&mut target, &set, &dir.0.join("dest"), &log)
                .await
                .unwrap_err();
            let message = err.to_string();
            assert!(
                message.contains("unsupported seat schema")
                    && message.contains(history)
                    && message.contains("expected [1, 2, 3, 4, 5, 6, 7, 8]"),
                "{message}"
            );
            assert!(
                target
                    .query("TABLE psyche_seat.seats", &[])
                    .await
                    .unwrap()
                    .is_empty()
            );
            assert_eq!(log.pending_review().unwrap(), None);
        }
    })
    .await;
}

#[tokio::test]
async fn rotation_only_prunes_verified_sets_and_keeps_foreign_directories() {
    use psys_storage::{recovery::Backups, schema::PROJECTIONS};
    databases(|mut source, _, dir| async move {
        let (log, files, _) = seed(&mut source, &dir).await;
        let folder = dir.0.join("sets");
        fs::create_dir(&folder).unwrap();
        let foreign = folder.join("personal");
        fs::create_dir(&foreign).unwrap();
        let mut backups = Backups::open(
            &folder,
            plan(),
            log,
            60.try_into().unwrap(),
            2.try_into().unwrap(),
        )
        .unwrap();
        source
            .batch_execute("CREATE TABLE app.unregistered (message text)")
            .await
            .unwrap();
        assert!(backups.run(&mut source, &files, false).await.is_err());
        assert!(backups.list().unwrap().is_empty());
        source
            .batch_execute("DROP TABLE app.unregistered")
            .await
            .unwrap();
        // The view of an engine is derived data and never part of a backup. The
        // recall view also has a name from before its rename.
        for schema in PROJECTIONS
            .map(|p| p.schema)
            .into_iter()
            .chain(["psyche_recall"])
        {
            source
                .batch_execute(&format!(
                    "CREATE SCHEMA {schema};
                     CREATE TABLE {schema}.live (owner text) PARTITION BY HASH (owner);",
                ))
                .await
                .unwrap();
        }
        let first = backups
            .run(&mut source, &files, false)
            .await
            .unwrap()
            .unwrap();
        assert!(
            backups
                .run(&mut source, &files, false)
                .await
                .unwrap()
                .is_none()
        );
        let second = backups
            .run(&mut source, &files, true)
            .await
            .unwrap()
            .unwrap();
        let third = backups
            .run(&mut source, &files, true)
            .await
            .unwrap()
            .unwrap();
        assert!(foreign.exists());
        assert!(!folder.join(first).exists());
        assert_eq!(backups.list().unwrap(), [second.clone(), third.clone()]);
        let extra = folder.join(&second).join("unrelated");
        fs::write(&extra, "belongs to the operator").unwrap();
        assert!(backups.run(&mut source, &files, true).await.is_err());
        assert!(extra.exists());
        fs::remove_file(extra).unwrap();
        fs::write(folder.join(&third).join("app.chat.copy"), "damaged").unwrap();
        assert!(backups.run(&mut source, &files, true).await.is_err());
        assert!(folder.join(second).exists());
        assert!(backups.verify("../personal").await.is_err());
    })
    .await;
}

#[tokio::test]
async fn broken_source_or_file_cannot_displace_the_last_good_set_or_leak_staging() {
    use psys_storage::recovery::Backups;
    databases(|mut source, mut target, dir| async move {
        let (log, files, _) = seed(&mut source, &dir).await;
        let root = dir.0.join("sets");
        fs::create_dir(&root).unwrap();
        let interval = 1.try_into().unwrap();
        let keep = 1.try_into().unwrap();
        let mut backups = Backups::open(&root, plan(), log, interval, keep).unwrap();
        let good = backups
            .run(&mut source, &files, true)
            .await
            .unwrap()
            .unwrap();
        source
            .batch_execute("INSERT INTO app.chat VALUES (1, 'missing', 'orphan')")
            .await
            .unwrap();
        let broken = backups.run(&mut source, &files, true).await;
        assert!(matches!(broken, Err(Error::Mismatch(name)) if name.contains("app.chat")));
        source
            .batch_execute(
                "DELETE FROM app.chat WHERE source='missing';
            UPDATE app.files SET sha256=repeat('0',64)",
            )
            .await
            .unwrap();
        for _ in 0..2 {
            assert!(backups.run(&mut source, &files, true).await.is_err());
            assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        }
        let dest = dir.0.join("dest");
        fs::create_dir(&dest).unwrap();
        assert!(backups.restore(&mut target, &good, &dest).await.is_err());
        fs::remove_dir(&dest).unwrap();
        backups.restore(&mut target, &good, &dest).await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn historical_inventory_survives_registration_changes_and_free_sequences_are_refused() {
    use psys_storage::recovery::Backups;
    databases(|mut source, _, dir| async move {
        let (log, files, _) = seed(&mut source, &dir).await;
        let root = dir.0.join("sets");
        fs::create_dir(&root).unwrap();
        let open = |plan| {
            Backups::open(
                &root,
                plan,
                log.clone(),
                1.try_into().unwrap(),
                1.try_into().unwrap(),
            )
            .unwrap()
        };
        let first = open(plan())
            .run(&mut source, &files, true)
            .await
            .unwrap()
            .unwrap();
        source
            .batch_execute(
                "CREATE SEQUENCE app.free;
            ALTER TABLE app.work ALTER COLUMN progress SET DEFAULT nextval('app.free')",
            )
            .await
            .unwrap();
        assert!(open(plan()).run(&mut source, &files, true).await.is_err());
        source
            .batch_execute(
                "ALTER TABLE app.work ALTER COLUMN progress DROP DEFAULT;
            DROP SEQUENCE app.free; CREATE TABLE app.extra(body text)",
            )
            .await
            .unwrap();
        let mut backups = open(
            Plan::new(&[
                ("app.chat", Role::Conversation),
                ("app.permissions", Role::Permission),
                ("app.work", Role::Unfinished),
                ("app.dates", Role::Schedule),
                ("app.memories", Role::Derived),
                ("app.files", Role::Files),
                ("app.world", Role::Original),
                ("app.extra", Role::Original),
            ])
            .unwrap(),
        );
        let (verified, dispatched) = tokio::join!(biased;
            backups.verify(&first), async {log.dispatch("report", || Ok(()))});
        verified.unwrap();
        dispatched.unwrap();
        let new = backups
            .run(&mut source, &files, true)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(backups.list().unwrap(), std::slice::from_ref(&new));
        for layout in [
            "CREATE TABLE app.dates(id text, due date) PARTITION BY RANGE(due);
             CREATE TABLE app.extra PARTITION OF app.dates DEFAULT;",
            "CREATE TABLE app.dates(id text, due date);
             CREATE TABLE app.extra() INHERITS (app.dates);",
        ] {
            source
                .batch_execute(&format!(
                    "DROP TABLE app.extra; DROP TABLE app.dates;
                {layout} INSERT INTO app.extra VALUES ('call','2030-01-01')"
                ))
                .await
                .unwrap();
            let duplicate = backups.run(&mut source, &files, true).await;
            assert!(matches!(duplicate, Err(Error::Mismatch(name)) if name.contains("app.")));
            assert_eq!(backups.list().unwrap(), std::slice::from_ref(&new));
            backups.verify(&new).await.unwrap();
        }
    })
    .await;
}

#[tokio::test]
async fn retry_after_publication_before_commit_replays_new_withdrawals() {
    databases(|mut source, mut target, dir| async move {
        let (log, files, hashes) = seed(&mut source, &dir).await;
        let set = dir.0.join("set");
        let dest = dir.0.join("restored");
        plan().capture(&mut source, &files, &set, &log).await.unwrap();
        // Interrupt the final database write, after publication.
        target.batch_execute(
            "CREATE TABLE psyche_seat.restore_receipt(review uuid PRIMARY KEY, roles text NOT NULL, folder bytea NOT NULL, inventory text NOT NULL, ready boolean NOT NULL DEFAULT false);
             CREATE FUNCTION app.abort_commit() RETURNS trigger LANGUAGE plpgsql AS
             $$ BEGIN RAISE EXCEPTION 'interruption'; END $$;
             CREATE TRIGGER interrupt AFTER INSERT ON psyche_seat.restore_receipt FOR EACH ROW EXECUTE FUNCTION app.abort_commit()"
        ).await.unwrap();
        assert!(plan().restore(&mut target, &set, &dest, &log).await.is_err());
        assert!(target.query("TABLE psyche_seat.recovery", &[]).await.unwrap().is_empty());
        assert!(dest.join(".psyche-restore-pending").exists());
        target.batch_execute("DROP TRIGGER interrupt ON psyche_seat.restore_receipt").await.unwrap();
        log.withdraw(&log.id().to_string(), "one", "message").unwrap();
        plan().restore(&mut target, &set, &dest, &log).await.unwrap();
        assert!(!dest.join("files").join(hashes[0].to_string()).exists());
        assert_eq!(fs::read(dest.join("files").join(hashes[1].to_string())).unwrap(), b"kept file");
    }).await;
}

#[tokio::test]
async fn changing_a_sql_null_to_json_null_requires_another_review() {
    databases(|mut source, mut target, dir| async move {
        let (log, files, _) = seed(&mut source, &dir).await;
        for db in [&source, &target] {
            db.batch_execute("ALTER TABLE app.permissions ADD COLUMN rule jsonb")
                .await
                .unwrap();
        }
        let set = dir.0.join("set");
        plan()
            .capture(&mut source, &files, &set, &log)
            .await
            .unwrap();
        plan()
            .restore(&mut target, &set, &dir.0.join("dest"), &log)
            .await
            .unwrap();
        let preview = plan()
            .review(&mut target, Some(&mut source), &log, None)
            .await
            .unwrap();
        let token = preview.split_whitespace().last().unwrap();
        target
            .batch_execute("UPDATE app.permissions SET rule='null'::jsonb")
            .await
            .unwrap();
        assert!(matches!(
            plan()
                .review(&mut target, Some(&mut source), &log, Some(token))
                .await,
            Err(Error::ReviewRequired)
        ));
        let changed = plan()
            .review(&mut target, Some(&mut source), &log, None)
            .await
            .unwrap();
        assert!(changed.contains("- 1x Permission") && changed.contains("+ 1x Permission"));
    })
    .await;
}

#[tokio::test]
async fn collected_training_data_comes_back_with_its_references_and_stays_closed() {
    databases(check_corpus).await;
}

async fn check_corpus(mut source: Client, mut target: Client, dir: Temp) {
    let (log, files, _) = seed(&mut source, &dir).await;
    let tx = source.transaction().await.unwrap();
    psys_storage::schema::install_corpus(&tx).await.unwrap();
    psys_storage::schema::install_ingest(&tx).await.unwrap();
    psys_storage::schema::install_session(&tx).await.unwrap();
    tx.commit().await.unwrap();
    // An installation that never collected has the same archive as before.
    let before = dir.0.join("before");
    plan()
        .capture(&mut source, &files, &before, &log)
        .await
        .unwrap();
    let manifest = fs::read_to_string(before.join("manifest")).unwrap();
    assert!(!manifest.contains("psyche_corpus"));
    source
        .batch_execute(
            "INSERT INTO psyche_corpus.scopes(id,product,person,agent)
              VALUES (sha256('scope'),'desk','person','agent');
             INSERT INTO psyche_corpus.blobs(sha256,content) VALUES (sha256('words'),'words');
             INSERT INTO psyche_corpus.episodes(id,scope,module,kind,origin,root,started_at)
              VALUES ('talk',sha256('scope'),'icarus','conversation','person','talk',now());
             INSERT INTO psyche_corpus.steps
              (id,stream,position,revision,episode,module,kind,route,model,outcome,body,fingerprint,at)
              VALUES (sha256('step'),'talk',1,1,'talk','icarus','model','codex','some-model','done',
               '{\"b\":1,\"a\":\"\\u00e9\"}',sha256('print'),now());
             INSERT INTO psyche_corpus.refs(step,ordinal,role,store,address,revision,blob)
              VALUES (sha256('step'),0,'prompt','blob','words',0,sha256('words')),
               (sha256('step'),1,'made_from','session','line/gone/1/0',1,NULL);
             INSERT INTO psyche_corpus.signals(id,revision,episode,kind,good,reason,at)
              VALUES ('rating',1,'talk','feedback',false,'too long',now());
             INSERT INTO psyche_corpus.datasets
              (name,version,criteria,episodes,steps,left_out,fingerprint,format,contents)
              VALUES ('set',1,'{}',1,1,'{}',sha256('print'),'sft','{\"files\":[]}');
             INSERT INTO psyche_ingest.accounts(holder,connector,account) VALUES ('ann','mail','box');
             INSERT INTO psyche_ingest.rooms(account,room)
              SELECT id,'inbox' FROM psyche_ingest.accounts;
             INSERT INTO psyche_ingest.messages(room,message,sent_ms,latest)
              SELECT id,'first',10,1 FROM psyche_ingest.rooms;
             INSERT INTO psyche_ingest.versions(message,version,at_ms,read_ms,deleted,sender,body)
              SELECT id,1,10,20,false,'bob','hello' FROM psyche_ingest.messages;
             INSERT INTO psyche_session.sessions(store,owner,name,session,last)
              VALUES ('home',repeat('a',64),'talk','{}',1);
             INSERT INTO psyche_session.lines(session,seq,body)
              SELECT id,1,'{\"note\":\"a line\"}' FROM psyche_session.sessions",
        )
        .await
        .unwrap();
    let set = dir.0.join("set");
    plan()
        .capture(&mut source, &files, &set, &log)
        .await
        .unwrap();
    plan().verify(&set, &log).await.unwrap();
    plan()
        .restore(&mut target, &set, &dir.0.join("restored"), &log)
        .await
        .unwrap();
    // The stores that only some installations have come back together.
    for table in [
        "psyche_corpus.scopes",
        "psyche_corpus.blobs",
        "psyche_corpus.episodes",
        "psyche_corpus.steps",
        "psyche_corpus.refs",
        "psyche_corpus.signals",
        "psyche_corpus.datasets",
        "psyche_ingest.accounts",
        "psyche_ingest.rooms",
        "psyche_ingest.messages",
        "psyche_ingest.versions",
        "psyche_session.sessions",
        "psyche_session.lines",
    ] {
        let sql =
            format!("SELECT count(*), md5(string_agg(t::text,'' ORDER BY t::text)) FROM {table} t");
        let [there, here] = [
            source.query_one(&*sql, &[]).await.unwrap(),
            target.query_one(&*sql, &[]).await.unwrap(),
        ];
        assert!(there.get::<_, i64>(0) > 0, "{table}");
        assert_eq!(
            there.get::<_, String>(1),
            here.get::<_, String>(1),
            "{table}"
        );
    }
    let held = "SELECT bool_and(relrowsecurity) FROM pg_class
        WHERE relnamespace='psyche_corpus'::regnamespace AND relkind='r' AND relname<>'migrations'";
    assert!(target.query_one(held, &[]).await.unwrap().get::<_, bool>(0));
    // A target that collected on its own is not written over.
    let again = plan()
        .restore(&mut target, &set, &dir.0.join("again"), &log)
        .await;
    assert!(again.is_err());
    // A table that a backup would leave out is an error and no silent gap.
    plan().check_registration(&mut source).await.unwrap();
    source
        .batch_execute("CREATE TABLE psyche_corpus.later (id bigint)")
        .await
        .unwrap();
    let left_out = plan().check_registration(&mut source).await;
    assert!(
        matches!(&left_out, Err(Error::Mismatch(why)) if why.contains("psyche_corpus.later")),
        "{left_out:?}"
    );
}

/// Somebody opens a conversation in a new folder just after the folders were read.
struct Bound(Config);

impl Sessions for Bound {
    fn lock(&self) -> Result<Box<dyn Send>, Error> {
        Ok(Box::new(()))
    }

    fn capture(
        &self,
        _: bool,
        journals: &[(String, String)],
    ) -> Result<(Vec<u8>, Box<dyn Send>), Error> {
        let config = self.0.clone();
        let bind = async move {
            let sql = "INSERT INTO psyche_seat.journals(seat) VALUES (2) ON CONFLICT DO NOTHING";
            connect(&config).await.batch_execute(sql).await.unwrap();
        };
        let runtime = || tokio::runtime::Runtime::new().unwrap().block_on(bind);
        std::thread::scope(|scope| scope.spawn(runtime).join().unwrap());
        Ok((serde_json::to_vec(journals).unwrap(), Box::new(())))
    }

    fn bindings(&self, bytes: &[u8]) -> Result<Vec<(String, String)>, Error> {
        Ok(serde_json::from_slice(bytes).unwrap())
    }

    fn restore(
        &self,
        _: Option<&[u8]>,
        _: &std::path::Path,
        _: &[(String, String)],
        _: &[(String, String, String)],
    ) -> Result<(), Error> {
        Ok(())
    }
}

#[tokio::test]
async fn a_folder_bound_during_the_capture_is_in_no_set_without_its_files() {
    databases(|mut source, mut target, dir| async move {
        let (log, files, _) = seed(&mut source, &dir).await;
        let name = source.query_one("SELECT current_database()", &[]).await;
        let url = env::var("PSYCHE_RECOVERY_TEST_URL").unwrap();
        let mut config: Config = url.parse().unwrap();
        config.dbname(name.unwrap().get::<_, &str>(0));
        let plan = plan().with_sessions(std::sync::Arc::new(Bound(config)));
        let first =
            "DELETE FROM psyche_seat.journals; INSERT INTO psyche_seat.journals(seat) VALUES (1)";

        source.batch_execute(first).await.unwrap();
        let set = dir.0.join("backup");
        let early = plan.capture(&mut source, &files, &set, &log).await;
        assert!(matches!(early, Err(Error::Busy)), "{early:?}");

        source.batch_execute(first).await.unwrap();
        let set = dir.0.join("update");
        let start = async |_: &tokio_postgres::Transaction<'_>| -> Result<(), Error> {
            panic!("the update began")
        };
        let early = plan.upgrade(&mut source, &mut target, &files, &set, &log, start);
        let early = early.await;
        assert!(matches!(early, Err(Error::Busy)), "{early:?}");

        // The next one knows the folder.
        let set = dir.0.join("again");
        plan.capture(&mut source, &files, &set, &log).await.unwrap();
    })
    .await;
}
