// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use psys_storage::forge::{Caller, Forge, Kind};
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

async fn setup(
    db: &mut Client,
    target: &Client,
    dir: &Temp,
) -> (Forge, Ledger, LargeFiles, [Sha256; 2]) {
    let (log, files, hashes) = seed(db, dir).await;
    Forge::prepare(db).await.unwrap();
    Forge::prepare(target).await.unwrap();
    let forge = Forge::new(dir.0.join("git"), log.clone());
    forge.create(db, "design", Kind::Code, None).await.unwrap();
    (forge, log, files, hashes)
}

#[tokio::test]
async fn a_revert_is_isolated_from_another_branch() {
    databases(|mut db, target, dir| async move {
        let (forge, _, _, _) = setup(&mut db, &target, &dir).await;
        let mut main = forge.checkout(&db, "design", "main", None).await.unwrap();
        main.write("map", b"base").unwrap();
        let base = main.commit().unwrap();
        main.push(&mut db).await.unwrap();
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
        a.push(&mut db).await.unwrap();
        let patch = a.diff(&base, &head).unwrap();
        assert!(patch.contains("-base") && patch.contains("+first"));
        a.revert(&head).unwrap();
        a.push(&mut db).await.unwrap();
        assert_eq!(a.read("map").await.unwrap(), b"base");
        assert_eq!(b.read("map").await.unwrap(), b"unfinished");
        assert!(b.write("../escape", b"bad").is_err());
        assert!(
            b.write(&format!("{}file", "d/".repeat(129)), b"too deep")
                .is_err()
        );
        assert!(forge.checkout(&db, "design", "--help", None).await.is_err());
    })
    .await;
}

#[tokio::test]
async fn capture_pins_issues_pulls_git_and_files_and_rejects_mixed_sets() {
    databases(|mut db, mut target, dir| async move {
        let (forge, log, files, hashes) = setup(&mut db, &target, &dir).await;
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
        a.write("map", b"before").unwrap();
        let first = a.commit().unwrap();
        a.push(&mut db).await.unwrap();
        let me = Caller::owner("jo");
        let id = forge
            .open_issue(&mut db, &me, "design", "a map", "", Some("group/card"))
            .await
            .unwrap();
        let pull = forge
            .open_pull(&mut db, &me, "design", "topic", None, "draw it", "", &[id])
            .await
            .unwrap();
        forge
            .review(&mut db, &me, "design", pull, &first, true, "")
            .await
            .unwrap();
        let name: String = db
            .query_one("SELECT current_database()", &[])
            .await
            .unwrap()
            .get(0);
        let mut config: Config = env::var("PSYCHE_RECOVERY_TEST_URL")
            .unwrap()
            .parse()
            .unwrap();
        let mut other = connect(config.dbname(&name)).await;
        let set = dir.0.join("set");
        let newer = dir.0.join("newer");
        let dest = dir.0.join("dest");
        let plan = plan().with_forge(&forge);
        let log = &log;
        let change = async {
            while !set.join("psyche_seat.records.copy").exists() {
                tokio::task::yield_now().await;
            }
            a.write("map", b"after").unwrap();
            let next = a.commit().unwrap();
            a.push(&mut other).await.unwrap();
            forge
                .review(&mut other, &me, "design", pull, &next, true, "")
                .await
                .unwrap();
            forge
                .merge(&mut other, &me, "design", pull, &next)
                .await
                .unwrap();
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
            set.join("psyche_forge.verdicts.copy"),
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
        let found = restored.pull(&mut target, "design", pull).await.unwrap();
        assert_eq!(found.issue.state, "open");
        assert_eq!(found.head.as_ref(), Some(&first));
        assert!(found.blockers.is_empty(), "{:?}", found.blockers);
        let issue = restored.issue(&target, "design", id).await.unwrap();
        assert_eq!(issue.state, "open");
        // The next number is free, and the restored server goes on.
        let next = restored
            .open_issue(
                &mut target,
                &Caller::owner("jo"),
                "design",
                "later",
                "",
                None,
            )
            .await
            .unwrap();
        assert_eq!(next, 3);
    })
    .await;
}

#[tokio::test]
async fn a_withdrawal_leaves_open_worktrees_and_every_commit_as_they_are() {
    databases(|mut db, mut target, dir| async move {
        let (forge, log, files, hashes) = setup(&mut db, &target, &dir).await;
        let mut a = forge.checkout(&db, "design", "main", None).await.unwrap();
        a.write("kept", b"independent").unwrap();
        let base = a.commit().unwrap();
        a.write_from(&db, "note", b"withdrawn words", "one", "message")
            .await
            .unwrap();
        a.write("copy", b"before withdrawn words after").unwrap();
        let old = a.commit().unwrap();
        a.write("note", b"public").unwrap();
        let latest = a.commit().unwrap();
        a.push(&mut db).await.unwrap();
        let set = dir.0.join("set");
        let dest = dir.0.join("out");
        let plan = plan().with_forge(&forge);
        let log = &log;
        plan.capture(&mut db, &files, &set, log).await.unwrap();
        log.withdraw(&log.id().to_string(), "one", "message")
            .unwrap();
        // Work that was under way goes on, also on a file that quotes the source.
        a.write("copy", b"before withdrawn words, edited").unwrap();
        let edited = a.commit().unwrap();
        a.push(&mut db).await.unwrap();
        let read = forge.read(&mut db, "design", "copy", None).await.unwrap();
        assert_eq!(read.commit, edited);

        let review = plan.restore(&mut target, &set, &dest, log).await.unwrap();
        // The rows of the product still follow the source.
        assert!(!dest.join("files").join(hashes[0].to_string()).exists());
        let restored = Forge::new(dest.join("git"), log.clone());
        let mut work = restored
            .checkout(&target, "design", "main", None)
            .await
            .unwrap();
        assert_eq!(work.head().unwrap(), latest);
        assert_eq!(work.show(&base, "kept").await.unwrap(), b"independent");
        assert_eq!(work.show(&old, "note").await.unwrap(), b"withdrawn words");
        assert!(work.diff(&old, &latest).unwrap().contains("+public"));
        work.revert(&latest).unwrap();
        assert_eq!(work.read("note").await.unwrap(), b"withdrawn words");
        let clone = dir.0.join("clone");
        restored
            .clone_into(&mut target, "design", None, &clone)
            .await
            .unwrap();
        assert_eq!(git(&clone, &["rev-parse", "HEAD"]).trim(), latest);
        log.confirm(review).unwrap();
    })
    .await;
}

#[tokio::test]
async fn a_restore_keeps_quotations_in_every_repository() {
    databases(|mut db, mut target, dir| async move {
        let (forge, log, files, _) = setup(&mut db, &target, &dir).await;
        forge
            .create(&mut db, "notes", Kind::Research, None)
            .await
            .unwrap();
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
        original.push(&mut db).await.unwrap();
        let mut notes = forge.checkout(&db, "notes", "main", None).await.unwrap();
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
        notes.push(&mut db).await.unwrap();
        let (version, commit) = forge
            .write(
                &mut db,
                &Caller::owner("jo"),
                "notes",
                None,
                "later",
                Some(b"a second document"),
                None,
                None,
            )
            .await
            .unwrap();
        assert_ne!(commit, old);
        let set = dir.0.join("set");
        let dest = dir.0.join("restored");
        let plan = plan().with_forge(&forge);
        let log = &log;
        plan.capture(&mut db, &files, &set, log).await.unwrap();
        log.withdraw(&log.id().to_string(), "one", "message")
            .unwrap();
        let review = plan.restore(&mut target, &set, &dest, log).await.unwrap();
        log.confirm(review).unwrap();
        let live = Forge::new(dest.join("git"), log.clone());
        let design = live
            .checkout(&target, "design", "main", None)
            .await
            .unwrap();
        assert_eq!(design.read("independent").await.unwrap(), b"data");
        assert_eq!(design.read("original").await.unwrap(), b"withdrawn words");
        let notes = live.checkout(&target, "notes", "main", None).await.unwrap();
        for (path, text) in [
            ("excerpt", "quotation: withdrawn words"),
            ("copy", "withdrawn words"),
            ("embedded", "prior text: withdrawn words and more"),
            ("public", "preserved"),
        ] {
            assert_eq!(notes.read(path).await.unwrap(), text.as_bytes(), "{path}");
        }
        // A memory finds its document at the very commit it was made from.
        let versions = live.versions(&mut target, None, 0, 10).await.unwrap();
        let of = |path: &str| versions.iter().find(|v| v.path == path).unwrap();
        assert_eq!(of("public").commit, old);
        assert_eq!(of("embedded").commit, old);
        assert_eq!(of("later").commit, notes.head().unwrap());
        assert_eq!(of("later").commit, commit);
        let read = notes.show(&old, "public").await.unwrap();
        assert_eq!(read, b"preserved");
        assert_eq!(of("later").blob, version);
    })
    .await;
}

#[tokio::test]
async fn a_revert_that_cannot_restore_whole_files_changes_nothing() {
    databases(|mut db, target, dir| async move {
        let (forge, _, _, _) = setup(&mut db, &target, &dir).await;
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
    })
    .await;
}

#[tokio::test]
async fn forgetting_a_source_keeps_old_addresses_and_a_deletion_takes_one_file() {
    databases(|mut db, mut target, dir| async move {
        let (forge, log, files, _) = setup(&mut db, &target, &dir).await;
        let (log, jo) = (&log, Caller::owner("jo"));
        let mut work = forge.checkout(&db, "design", "main", None).await.unwrap();
        work.write_from(&db, "first", b"first private", "one", "message")
            .await
            .unwrap();
        work.write("keep", b"kept").unwrap();
        let old = work.commit().unwrap();
        work.write("keep", b"kept and edited").unwrap();
        let latest = work.commit().unwrap();
        work.push(&mut db).await.unwrap();
        let folder = forge.folder(&mut db, "design").await.unwrap();
        log.withdraw(&log.id().to_string(), "one", "message")
            .unwrap();
        // Nothing is rewritten: the same folder, commits and words.
        assert_eq!(forge.folder(&mut db, "design").await.unwrap(), folder);
        let now = forge.read(&mut db, "design", "keep", None).await.unwrap();
        assert_eq!(
            (now.bytes.as_slice(), &now.commit),
            (&b"kept and edited"[..], &latest)
        );
        let before = forge.read(&mut db, "design", "keep", Some(&old)).await;
        assert_eq!(before.unwrap().bytes, b"kept");
        let first = forge.read(&mut db, "design", "first", None).await.unwrap();
        assert_eq!(first.bytes, b"first private");

        // Someone asks for that one file to go.
        let version = Some(first.version.as_str());
        let (_, gone) = forge
            .write(&mut db, &jo, "design", None, "first", None, version, None)
            .await
            .unwrap();
        let plan = plan().with_forge(&forge);
        let (set, dest) = (dir.0.join("set"), dir.0.join("restored"));
        plan.capture(&mut db, &files, &set, log).await.unwrap();
        log.withdraw(&log.id().to_string(), "two", "message")
            .unwrap();
        plan.restore(&mut target, &set, &dest, log).await.unwrap();
        let live = Forge::new(dest.join("git"), log.clone());
        for (forge, db) in [(&forge, &mut db), (&live, &mut target)] {
            assert!(forge.read(db, "design", "first", None).await.is_err());
            let now = forge.read(db, "design", "keep", None).await.unwrap();
            assert_eq!(
                (now.bytes.as_slice(), &now.commit),
                (&b"kept and edited"[..], &gone)
            );
            let before = forge.read(db, "design", "keep", Some(&old)).await;
            assert_eq!(before.unwrap().bytes, b"kept");
        }
    })
    .await;
}

#[tokio::test]
async fn a_git_server_from_before_an_update_is_not_left_out_of_a_backup() {
    databases(|mut db, target, dir| async move {
        let (forge, log, files, _) = setup(&mut db, &target, &dir).await;
        let plan = plan().with_forge(&forge);
        db.batch_execute("DROP TABLE psyche_forge.versions")
            .await
            .unwrap();
        let set = dir.0.join("set");
        let found = plan.capture(&mut db, &files, &set, &log).await.unwrap_err();
        let why = "psyche_forge is at an earlier version";
        assert!(found.to_string().contains(why), "{found}");
        // Opening it brings the table.
        Forge::prepare(&db).await.unwrap();
        plan.capture(&mut db, &files, &set, &log).await.unwrap();
        assert!(set.join("psyche_forge.areas.copy").exists());
    })
    .await;
}
