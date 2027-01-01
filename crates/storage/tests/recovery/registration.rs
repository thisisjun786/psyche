// SPDX-License-Identifier: AGPL-3.0-only
//! A table that a later version added is refused, and never left out in silence.
use super::*;
use psys_storage::{recovery::Backups, schema};
use std::num::{NonZeroU64, NonZeroUsize};

async fn install(db: &mut Client) {
    let tx = db.transaction().await.unwrap();
    schema::install_backend(&tx).await.unwrap();
    schema::install_files(&tx).await.unwrap();
    schema::install_session(&tx).await.unwrap();
    tx.commit().await.unwrap();
}

async fn refused(db: &mut Client, why: &str) {
    let found = plan().check_registration(db).await.unwrap_err();
    assert!(found.to_string().contains(why), "{found}");
}

#[tokio::test]
async fn a_table_of_a_later_version_stops_every_backup() {
    for store in ["psyche_backend", "psyche_files", "psyche_session"] {
        databases(move |mut db, mut target, dir| async move {
            let (log, files, _) = seed(&mut db, &dir).await;
            install(&mut db).await;
            install(&mut target).await;
            // Empty or in use, and with what the target makes for itself.
            plan().check_registration(&mut db).await.unwrap();
            db.batch_execute(
                "INSERT INTO psyche_backend.rows VALUES ('one','a',1,'kept');
                 INSERT INTO psyche_backend.restored VALUES ('one');
                 INSERT INTO psyche_backend.access VALUES (4242,'one');
                 INSERT INTO psyche_files.objects(bucket,sha256,size,kind,owner,holder,mime,name)
                 SELECT bucket,sha256,size,'forge','','repo','','' FROM app.files",
            )
            .await
            .unwrap();
            plan().check_registration(&mut db).await.unwrap();

            let sets = dir.0.join("sets");
            fs::create_dir(&sets).unwrap();
            let (one, keep) = (NonZeroU64::MIN, NonZeroUsize::MIN);
            let mut backups = Backups::open(&sets, plan(), log.clone(), one, keep).unwrap();
            let good = backups.run(&mut db, &files, true).await.unwrap().unwrap();

            let next = format!("INSERT INTO {store}.migrations SELECT max(version)+1 FROM {store}.migrations");
            let later = format!("{next}; CREATE TABLE {store}.extra (words text); INSERT INTO {store}.extra VALUES ('new')");
            db.batch_execute(&later).await.unwrap();
            let why = format!("unregistered table {store}.extra");
            refused(&mut db, &why).await;
            let found = backups.run(&mut db, &files, true).await.unwrap_err();
            assert!(found.to_string().contains(&why), "{found}");
            assert_eq!(backups.list().unwrap(), [good.as_str()]);
            let (plan, set) = (plan(), dir.0.join("set"));
            let found = plan.capture(&mut db, &files, &set, &log).await.unwrap_err();
            assert!(found.to_string().contains(&why), "{found}");
            // The earlier set cannot go over what a later version keeps either.
            target.batch_execute(&later).await.unwrap();
            let dest = dir.0.join("dest");
            assert!(backups.restore(&mut target, &good, &dest).await.is_err());
            assert!(!dest.exists());

            // A later version can also give a known table another meaning.
            let drop = format!("DROP TABLE {store}.extra");
            db.batch_execute(&drop).await.unwrap();
            refused(&mut db, &format!("{store} is newer than this version")).await;
        })
        .await;
    }
}

#[tokio::test]
async fn records_from_before_their_sources_are_not_left_out() {
    databases(|mut db, _, dir| async move {
        let (log, files, _) = seed(&mut db, &dir).await;
        db.batch_execute(concat!(
            "CREATE SCHEMA psyche_backend;
             CREATE TABLE psyche_backend.migrations (version integer PRIMARY KEY);",
            include_str!("../../migrations/backend/001.sql"),
            "INSERT INTO psyche_backend.migrations VALUES (1);"
        ))
        .await
        .unwrap();
        plan().check_registration(&mut db).await.unwrap();
        db.batch_execute("INSERT INTO psyche_backend.rows VALUES ('one','a',1,'old')")
            .await
            .unwrap();
        refused(&mut db, "psyche_backend is at an earlier version").await;
        install(&mut db).await;
        plan().check_registration(&mut db).await.unwrap();
        let set = dir.0.join("set");
        plan().capture(&mut db, &files, &set, &log).await.unwrap();
        assert!(set.join("psyche_backend.rows.copy").exists());
    })
    .await;
}
