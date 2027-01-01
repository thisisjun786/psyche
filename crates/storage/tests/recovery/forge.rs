// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use psys_storage::recovery::forge::{Forge, Mirror};
use std::{path::Path, process::Command};

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?} failed");
    String::from_utf8(out.stdout).unwrap()
}

async fn setup(db: &mut Client, target: &Client, dir: &Temp) -> (Forge, LargeFiles, [Sha256; 2]) {
    let (log, files, hashes) = seed(db, dir).await;
    Forge::prepare(db).await.unwrap();
    Forge::prepare(target).await.unwrap();
    let forge = Forge::new(dir.0.join("git"), log);
    forge.create(db, "design").await.unwrap();
    (forge, files, hashes)
}

#[tokio::test]
async fn offline_review_and_revert_are_isolated_from_another_branch() {
    databases(|mut db, target, dir| async move {
        let (forge, _, _) = setup(&mut db, &target, &dir).await;
        let mut main = forge.checkout(&db, "design", "main", None).await.unwrap();
        main.write("map", b"base").unwrap();
        let base = main.commit().unwrap();
        main.push(&db).await.unwrap();
        let issue = forge
            .open_issue(&db, "design", "mnemosyne/local-git-forge")
            .await
            .unwrap();
        let mut a = forge
            .checkout(&db, "design", "one", Some("main"))
            .await
            .unwrap();
        let b = forge
            .checkout(&db, "design", "two", Some("main"))
            .await
            .unwrap();
        a.write("map", b"first").unwrap();
        b.write("map", b"unfinished").unwrap();
        let head = a.commit().unwrap();
        a.push(&db).await.unwrap();
        let patch = forge.review(&db, issue, &base, &head).await.unwrap();
        assert!(patch.contains("-base") && patch.contains("+first"));
        forge.close_issue(&db, issue).await.unwrap();
        assert!(forge.review(&db, issue, &base, &head).await.is_err());
        a.revert(&head).unwrap();
        a.push(&db).await.unwrap();
        assert_eq!(a.read("map").await.unwrap(), b"base");
        assert_eq!(b.read("map").await.unwrap(), b"unfinished");
        assert!(b.write("../escape", b"bad").is_err());
        assert!(
            b.write(&format!("{}file", "d/".repeat(129)), b"too deep")
                .is_err()
        );
        assert!(forge.checkout(&db, "design", "--help", None).await.is_err());
        let remote = dir.0.join("mirror.git");
        git(&dir.0, &["init", "--bare", "mirror.git"]);
        forge.sync(&db, "design", None).await.unwrap();
        assert!(git(&remote, &["branch"]).is_empty());
        forge
            .sync(&db, "design", Some(Mirror::Local(&remote)))
            .await
            .unwrap();
        assert_eq!(git(&remote, &["rev-parse", "main"]).trim(), base);
        assert_eq!(
            git(&remote, &["rev-parse", "one"]).trim(),
            a.head().unwrap()
        );
    })
    .await;
}

#[tokio::test]
async fn capture_pins_issues_reviews_git_and_files_and_rejects_mixed_sets() {
    databases(|mut db, mut target, dir| async move {
        let (forge, files, hashes) = setup(&mut db, &target, &dir).await;
        // A reserved word is legal as a schema-qualified table name.
        let schemas = [(
            "product_docs".into(),
            vec!["CREATE TABLE order (title text)".into()],
        )]
        .into();
        for client in [&mut db, &mut target] {
            psys_storage::products::migrate(client, "docs", &schemas)
                .await
                .unwrap();
        }
        db.batch_execute("INSERT INTO product_docs.order VALUES (1, 'record:3', 'before')")
            .await
            .unwrap();
        let mut a = forge
            .checkout(&db, "design", "topic", Some("main"))
            .await
            .unwrap();
        let base = a.head().unwrap();
        a.write("map", b"before").unwrap();
        let first = a.commit().unwrap();
        a.push(&db).await.unwrap();
        let id = forge.open_issue(&db, "design", "group/card").await.unwrap();
        forge.review(&db, id, &base, &first).await.unwrap();
        let name: String = db
            .query_one("SELECT current_database()", &[])
            .await
            .unwrap()
            .get(0);
        let mut config: Config = env::var("PSYCHE_RECOVERY_TEST_URL")
            .unwrap()
            .parse()
            .unwrap();
        let other = connect(config.dbname(&name)).await;
        let set = dir.0.join("set");
        let newer = dir.0.join("newer");
        let dest = dir.0.join("dest");
        let plan = plan().with_forge(&forge);
        let log = forge.ledger();
        let change = async {
            while !set.join("psyche_seat.records.copy").exists() {
                tokio::task::yield_now().await;
            }
            a.write("map", b"after").unwrap();
            let next = a.commit().unwrap();
            a.push(&other).await.unwrap();
            forge.review(&other, id, &first, &next).await.unwrap();
            forge.close_issue(&other, id).await.unwrap();
            other
                .batch_execute("DELETE FROM app.files; UPDATE product_docs.order SET title='after'")
                .await
                .unwrap();
        };
        let (capture, ()) = tokio::time::timeout(std::time::Duration::from_secs(20), async {
            tokio::join!(plan.capture(&mut db, &files, &set, log), change)
        })
        .await
        .unwrap();
        capture.unwrap();
        plan.capture(&mut db, &files, &newer, log).await.unwrap();
        let bundle = |path: &Path| {
            fs::read_dir(path.join("git"))
                .unwrap()
                .next()
                .unwrap()
                .unwrap()
                .path()
        };
        let old = bundle(&set);
        let good = fs::read(&old).unwrap();
        for part in [
            old.clone(),
            set.join("psyche_forge.issues.copy"),
            set.join("product_docs.order.copy"),
            set.join("files").join(hashes[0].to_string()),
        ] {
            let bytes = fs::read(&part).unwrap();
            fs::remove_file(&part).unwrap();
            assert!(plan.restore(&mut target, &set, &dest, log).await.is_err());
            fs::write(&part, b"damaged").unwrap();
            assert!(plan.verify(&set, log).await.is_err());
            fs::write(&part, bytes).unwrap();
        }
        fs::copy(bundle(&newer), &old).unwrap();
        assert!(plan.restore(&mut target, &set, &dest, log).await.is_err());
        assert!(!dest.exists());
        assert_eq!(a.read("map").await.unwrap(), b"after");
        fs::write(old, good).unwrap();
        plan.restore(&mut target, &set, &dest, log).await.unwrap();
        let restored = Forge::new(dest.join("git"), log.clone());
        let work = restored
            .checkout(&target, "design", "topic", None)
            .await
            .unwrap();
        assert_eq!(work.head().unwrap(), first);
        assert_eq!(work.read("map").await.unwrap(), b"before");
        let note = target
            .query_one("SELECT title FROM product_docs.order", &[])
            .await
            .unwrap();
        assert_eq!(note.get::<_, &str>(0), "before");
        assert_eq!(
            fs::read(dest.join("files").join(hashes[0].to_string())).unwrap(),
            b"withdrawn file"
        );
        let row = target
            .query_one(
                "SELECT closed,head FROM psyche_forge.issues JOIN psyche_forge.reviews ON id=issue",
                &[],
            )
            .await
            .unwrap();
        assert!(!row.get::<_, bool>(0));
        assert_eq!(row.get::<_, String>(1), first);
    })
    .await;
}

#[tokio::test]
async fn withdrawals_scrub_old_objects_and_stale_worktrees_and_missing_ledger_blocks_exports() {
    databases(|mut db, mut target, dir| async move {
        let (forge, files, hashes) = setup(&mut db, &target, &dir).await;
        let mut a = forge.checkout(&db, "design", "main", None).await.unwrap();
        a.write("kept", b"independent").unwrap();
        let base = a.commit().unwrap();
        a.write_from(&db, "note", b"withdrawn words", "one", "message")
            .await
            .unwrap();
        a.write("copy", b"withdrawn words").unwrap();
        a.write_from(&db, "quote", b"direct quotation", "one", "message")
            .await
            .unwrap();
        let old = a.commit().unwrap();
        a.write("note", b"public").unwrap();
        let latest = a.commit().unwrap();
        a.push(&db).await.unwrap();
        let set = dir.0.join("set");
        let dest = dir.0.join("out");
        let plan = plan().with_forge(&forge);
        let log = forge.ledger();
        plan.capture(&mut db, &files, &set, log).await.unwrap();
        log.withdraw(&log.id().to_string(), "one", "message")
            .unwrap();
        assert!(a.read("copy").await.is_err());
        assert!(a.push(&db).await.is_err());
        let review = plan.restore(&mut target, &set, &dest, log).await.unwrap();
        assert!(!dest.join("files").join(hashes[0].to_string()).exists());
        assert_eq!(
            target
                .query_one("SELECT count(*) FROM app.chat WHERE seat=1", &[])
                .await
                .unwrap()
                .get::<_, i64>(0),
            0
        );
        let restored = Forge::new(dest.join("git"), log.clone());
        let mut work = restored
            .checkout(&target, "design", "main", None)
            .await
            .unwrap();
        assert!(work.read("copy").await.is_err());
        assert!(work.show(&old, "note").await.is_err());
        assert!(work.diff(&base, &latest).is_err());
        assert!(work.revert(&latest).is_err());
        assert_eq!(work.show(&base, "kept").await.unwrap(), b"independent");
        let clean = work.head().unwrap();
        assert!(!work.diff(&base, &clean).unwrap().contains("withdrawn"));
        work.revert(&clean).unwrap();
        assert!(work.read("note").await.is_err());
        let clone = dir.0.join("clone");
        restored
            .clone_into(&target, "design", &clone)
            .await
            .unwrap();
        let history = git(&clone, &["log", "--all", "-p"]);
        assert!(history.contains("independent"));
        assert!(!history.contains("withdrawn") && !history.contains("direct quotation"));
        assert!(
            !git(
                &clone,
                &["cat-file", "--batch-all-objects", "--batch-check"]
            )
            .contains(&old)
        );
        let remote = dir.0.join("outbound.git");
        git(&dir.0, &["init", "--bare", "outbound.git"]);
        assert!(
            restored
                .sync(&target, "design", Some(Mirror::Local(&remote)))
                .await
                .is_err()
        );
        log.confirm(review).unwrap();
        fs::remove_file(dir.0.join("recovery.head")).unwrap();
        assert!(work.read("kept").await.is_err());
        assert!(
            restored
                .clone_into(&target, "design", &dir.0.join("blocked"))
                .await
                .is_err()
        );
        assert!(
            restored
                .sync(&target, "design", Some(Mirror::Local(&remote)))
                .await
                .is_err()
        );
        assert!(git(&remote, &["branch"]).is_empty());
    })
    .await;
}

#[tokio::test]
async fn cross_repository_provenance_survives_a_restore_and_mirror_refresh() {
    databases(|mut db, mut target, dir| async move {
        let (forge, files, _) = setup(&mut db, &target, &dir).await;
        forge.create(&db, "notes").await.unwrap();
        let mut original = forge.checkout(&db, "design", "main", None).await.unwrap();
        original
            .write_from(&db, "original", b"withdrawn words", "one", "message")
            .await
            .unwrap();
        original
            .write_from(&db, "short", b"a", "one", "message")
            .await
            .unwrap();
        original.write("independent", b"data").unwrap();
        original.commit().unwrap();
        original.push(&db).await.unwrap();
        let mut notes = forge.checkout(&db, "notes", "main", None).await.unwrap();
        let base = notes.head().unwrap();
        notes
            .write_from(
                &db,
                "excerpt",
                b"quotation: withdrawn words",
                "one",
                "record:2",
            )
            .await
            .unwrap();
        notes.write("copy", b"withdrawn words").unwrap();
        notes
            .write("embedded", b"prior text: withdrawn words and more")
            .unwrap();
        notes.write("public", b"preserved").unwrap();
        let old = notes.commit().unwrap();
        notes.push(&db).await.unwrap();
        let issue = forge
            .open_issue(&db, "notes", "design/notes")
            .await
            .unwrap();
        forge.review(&db, issue, &base, &old).await.unwrap();
        let mirror = dir.0.join("mirror.git");
        git(&dir.0, &["init", "--bare", "mirror.git"]);
        forge
            .sync(&db, "notes", Some(Mirror::Local(&mirror)))
            .await
            .unwrap();
        assert_eq!(git(&mirror, &["show", "main:copy"]), "withdrawn words");
        let set = dir.0.join("set");
        let dest = dir.0.join("restored");
        let plan = plan().with_forge(&forge);
        let log = forge.ledger();
        plan.capture(&mut db, &files, &set, log).await.unwrap();
        log.withdraw(&log.id().to_string(), "one", "message")
            .unwrap();
        forge
            .sync(&db, "notes", Some(Mirror::Local(&mirror)))
            .await
            .unwrap();
        assert!(
            !git(
                &mirror,
                &["cat-file", "--batch-all-objects", "--batch-check"]
            )
            .contains(&old)
        );
        let review = plan.restore(&mut target, &set, &dest, log).await.unwrap();
        log.confirm(review).unwrap();
        let live = Forge::new(dest.join("git"), log.clone());
        let design = live
            .checkout(&target, "design", "main", None)
            .await
            .unwrap();
        assert_eq!(design.read("independent").await.unwrap(), b"data");
        let notes = live.checkout(&target, "notes", "main", None).await.unwrap();
        assert!(notes.read("excerpt").await.is_err() && notes.read("copy").await.is_err());
        assert!(notes.read("embedded").await.is_err());
        assert_eq!(notes.read("public").await.unwrap(), b"preserved");
        let row = target
            .query_one(
                "SELECT head,visible_head FROM psyche_forge.reviews WHERE issue=$1",
                &[&issue],
            )
            .await
            .unwrap();
        assert_eq!(row.get::<_, String>(0), old);
        assert_eq!(row.get::<_, String>(1), notes.head().unwrap());
    })
    .await;
}

#[tokio::test]
async fn revert_cannot_synthesize_an_unlinked_copy_or_leave_conflicts() {
    databases(|mut db, target, dir| async move {
        let (forge, _, _) = setup(&mut db, &target, &dir).await;
        let mut work = forge.checkout(&db, "design", "main", None).await.unwrap();
        let mut commits = Vec::new();
        for (first, last) in [("A", "A"), ("A", "B"), ("C", "B")] {
            let bytes = format!("private-{first}\r\n1\r\n2\r\n3\r\n4\r\n5\r\nend-{last}\r\n");
            work.write_from(&db, "note", bytes.as_bytes(), "one", "message")
                .await
                .unwrap();
            let head = work.commit().unwrap();
            assert_eq!(work.show(&head, "note").await.unwrap(), bytes.as_bytes());
            commits.push(head);
        }
        let before = work.read("note").await.unwrap();
        assert!(work.revert(&commits[1]).is_err());
        assert_eq!(work.read("note").await.unwrap(), before);
        assert!(work.commit().is_err());
        work.push(&db).await.unwrap();
        let log = forge.ledger();
        log.withdraw(&log.id().to_string(), "one", "message")
            .unwrap();
        let clean = forge.checkout(&db, "design", "main", None).await.unwrap();
        assert!(clean.read("note").await.is_err());
        assert!(clean.write("copy", &before).is_err());
    })
    .await;
}

#[tokio::test]
async fn a_review_between_two_withdrawals_follows_the_surviving_commits() {
    databases(|mut db, mut target, dir| async move {
        let (forge, files, _) = setup(&mut db, &target, &dir).await;
        let log = forge.ledger();
        let mut work = forge.checkout(&db, "design", "main", None).await.unwrap();
        let base = work.head().unwrap();
        work.write_from(&db, "first", b"first private", "one", "message")
            .await
            .unwrap();
        work.write_from(&db, "second", b"second private", "two", "message")
            .await
            .unwrap();
        work.write("keep", b"kept").unwrap();
        work.commit().unwrap();
        work.push(&db).await.unwrap();
        log.withdraw(&log.id().to_string(), "one", "message")
            .unwrap();
        let reviewed = forge
            .checkout(&db, "design", "main", None)
            .await
            .unwrap()
            .head()
            .unwrap();
        let issue = forge.open_issue(&db, "design", "group/item").await.unwrap();
        let patch = forge.review(&db, issue, &base, &reviewed).await.unwrap();
        assert!(patch.contains("second private") && !patch.contains("first private"));
        let plan = plan().with_forge(&forge);
        let set = dir.0.join("set");
        let dest = dir.0.join("restored");
        plan.capture(&mut db, &files, &set, log).await.unwrap();
        log.withdraw(&log.id().to_string(), "two", "message")
            .unwrap();
        plan.restore(&mut target, &set, &dest, log).await.unwrap();
        let live = Forge::new(dest.join("git"), log.clone());
        let clean = live
            .checkout(&target, "design", "main", None)
            .await
            .unwrap();
        let row = target
            .query_one(
                "SELECT head,visible_head FROM psyche_forge.reviews WHERE issue=$1",
                &[&issue],
            )
            .await
            .unwrap();
        assert_eq!(row.get::<_, String>(0), reviewed);
        assert_eq!(row.get::<_, String>(1), clean.head().unwrap());
        assert!(clean.read("first").await.is_err() && clean.read("second").await.is_err());
    })
    .await;
}
