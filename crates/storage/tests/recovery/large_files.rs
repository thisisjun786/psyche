// SPDX-License-Identifier: AGPL-3.0-only
//! Who holds a large file, in one table for every holder, and the pointers that the Forge commits for one.
use super::*;
use psys_storage::{
    forge::{Caller, Forge, ForgeError, Kind as Use, Threshold, Worktree},
    large_files::{
        StoreError, TakeError,
        catalog::{About, Catalog, CatalogError, Holder, Kind, pieces},
    },
    recovery::Backups,
};
use std::{
    collections::HashSet,
    path::Path,
    process::Command,
    sync::Arc,
    time::{Duration, SystemTime},
};

const WEEK: Duration = Duration::from_secs(7 * 24 * 3600);

async fn config(db: &Client) -> Config {
    let row = db.query_one("SELECT current_database()", &[]).await;
    let mut config: Config = env::var("PSYCHE_RECOVERY_TEST_URL")
        .unwrap()
        .parse()
        .unwrap();
    config.dbname(row.unwrap().get::<_, &str>(0));
    config
}

async fn catalog(db: &Client, root: &Path) -> Catalog {
    let files = Arc::new(LargeFiles::built_in(root.to_owned()));
    Catalog::open(config(db).await, files).await.unwrap()
}

fn holder<'a>(kind: Kind, owner: &'a str, id: &'a str) -> Holder<'a> {
    Holder { kind, owner, id }
}

async fn add(catalog: &Catalog, holder: Holder<'_>, bytes: &[u8]) -> Sha256 {
    let about = About {
        mime: "text/plain",
        name: "a.txt",
    };
    let added = catalog.add(holder, about, &mut pieces(bytes.into())).await;
    added.unwrap().0
}

async fn read(catalog: &Catalog, owner: &str, sha256: &Sha256) -> Result<Vec<u8>, CatalogError> {
    let mut reading = catalog.read(owner, sha256).await?;
    let mut bytes = vec![];
    while let Some(piece) = reading.next().await? {
        bytes.extend(piece);
    }
    Ok(bytes)
}

/// Let time pass for the rows and for the objects.
async fn age(db: &Client, root: &Path, by: Duration) {
    db.execute(
        "UPDATE psyche_files.objects SET released=released-make_interval(secs=>$1)",
        &[&by.as_secs_f64()],
    )
    .await
    .unwrap();
    for entry in fs::read_dir(root.join("files")).unwrap() {
        let file = fs::File::options()
            .write(true)
            .open(entry.unwrap().path())
            .unwrap();
        file.set_modified(SystemTime::now() - by).unwrap();
    }
}

fn kept(root: &Path) -> usize {
    fs::read_dir(root.join("files")).unwrap().count()
}

#[tokio::test]
async fn every_kind_of_holder_shares_one_copy_and_only_its_owner_reads_it() {
    databases(|db, _, dir| async move {
        let catalog = catalog(&db, &dir.0).await;
        let kinds = [
            Kind::Conversation,
            Kind::Mail,
            Kind::Capture,
            Kind::Desk,
            Kind::Run,
            Kind::Forge,
        ];
        let mut found = HashSet::new();
        for kind in kinds {
            for id in ["1", "2"] {
                found.insert(add(&catalog, holder(kind, "ann", id), b"one film").await);
            }
        }
        assert_eq!((found.len(), kept(&dir.0)), (1, 1));
        let sha256 = found.into_iter().next().unwrap();
        assert_eq!(read(&catalog, "ann", &sha256).await.unwrap(), b"one film");
        let other = read(&catalog, "bob", &sha256).await;
        assert!(matches!(other, Err(CatalogError::NotHeld(_))));
        // Bob sends the same film. Ann letting go of hers changes nothing for Bob.
        add(&catalog, holder(Kind::Mail, "bob", "1"), b"one film").await;
        for kind in kinds {
            for id in ["1", "2"] {
                catalog.keep(holder(kind, "ann", id), &[]).await.unwrap();
            }
        }
        assert!(read(&catalog, "ann", &sha256).await.is_err());
        assert_eq!(read(&catalog, "bob", &sha256).await.unwrap(), b"one film");
    })
    .await;
}

#[tokio::test]
async fn a_row_follows_the_complete_file_and_never_stands_for_a_missing_one() {
    databases(|db, _, dir| async move {
        let catalog = catalog(&db, &dir.0).await;
        let rows = async || {
            let row = db
                .query_one("SELECT count(*) FROM psyche_files.objects", &[])
                .await;
            row.unwrap().get::<_, i64>(0)
        };
        let chat = holder(Kind::Conversation, "ann", "chat");
        let cut = [Ok(b"half".to_vec()), Err(())];
        let stopped = catalog
            .add(chat, About::default(), &mut futures_util::stream::iter(cut))
            .await;
        assert!(matches!(
            stopped,
            Err(CatalogError::Take(TakeError::Interrupted))
        ));
        let here = add(&catalog, chat, b"here").await;
        // One missing object records none of them.
        let gone = Sha256(sha2::Sha256::digest(b"gone").into());
        let both = [(here, 4), (gone, 4)];
        let run = holder(Kind::Run, "ann", "run");
        let refused = catalog.record(run, About::default(), &both).await;
        assert!(matches!(
            refused,
            Err(CatalogError::Bytes(StoreError::Missing(sha256))) if sha256 == gone
        ));
        assert!(
            catalog
                .record(run, About::default(), &[(here, 5)])
                .await
                .is_err()
        );
        assert_eq!(rows().await, 1);
        // A recorded file that is gone or damaged fails at once.
        let path = dir.0.join("files").join(here.to_string());
        fs::write(&path, b"hErE").unwrap();
        assert!(read(&catalog, "ann", &here).await.is_err());
        fs::remove_file(path).unwrap();
        let missing = read(&catalog, "ann", &here).await;
        assert!(matches!(
            missing,
            Err(CatalogError::Bytes(StoreError::Missing(_)))
        ));
    })
    .await;
}

#[tokio::test]
async fn only_what_nobody_held_for_a_week_is_removed() {
    databases(|db, _, dir| async move {
        let catalog = catalog(&db, &dir.0).await;
        let (chat, mail) = (
            holder(Kind::Conversation, "ann", "chat"),
            holder(Kind::Mail, "ann", "mail"),
        );
        let old = add(&catalog, chat, b"held, however old").await;
        let shared = add(&catalog, chat, b"shared").await;
        add(&catalog, mail, b"shared").await;
        let released = add(&catalog, chat, b"released").await;
        let product = add(&catalog, chat, b"a product points to it").await;
        assert_eq!(catalog.keep(chat, &[old]).await.unwrap(), 3);
        // An upload whose record never came.
        let bytes: Arc<[u8]> = b"nobody"[..].into();
        let files = catalog.files();
        let (orphan, _) = files
            .add(Bucket::Files, &mut pieces(bytes.clone()))
            .await
            .unwrap();
        let held = HashSet::from([product]);

        age(&db, &dir.0, WEEK - Duration::from_secs(60)).await;
        assert!(catalog.collect(&held).await.unwrap().is_empty());
        age(&db, &dir.0, WEEK + Duration::from_secs(60)).await;
        let removed = catalog.collect(&held).await.unwrap();
        assert_eq!(
            HashSet::from_iter(removed),
            HashSet::from([released, orphan])
        );
        assert_eq!(kept(&dir.0), 3);
        for sha256 in [old, shared] {
            read(&catalog, "ann", &sha256).await.unwrap();
        }

        // What someone took up again stays too.
        let again = add(&catalog, chat, b"again").await;
        catalog.keep(chat, &[old]).await.unwrap();
        age(&db, &dir.0, WEEK * 2).await;
        add(&catalog, chat, b"again").await;
        assert!(catalog.collect(&held).await.unwrap().is_empty());
        read(&catalog, "ann", &again).await.unwrap();
        assert!(files.holds(Bucket::Files, &product, 22).await.unwrap());
    })
    .await;
}

#[tokio::test]
async fn a_file_that_arrives_again_during_a_collection_stays() {
    databases(|mut db, _, dir| async move {
        let catalog = Arc::new(catalog(&db, &dir.0).await);
        let chat = holder(Kind::Conversation, "ann", "chat");
        let sha256 = add(&catalog, chat, b"again").await;
        catalog.keep(chat, &[]).await.unwrap();
        age(&db, &dir.0, WEEK * 2).await;
        // Hold the collection back after it made its list.
        let gate = db.transaction().await.unwrap();
        gate.batch_execute("SELECT pg_advisory_xact_lock_shared(1886615909, 1818649957)")
            .await
            .unwrap();
        let collecting = Arc::clone(&catalog);
        let collecting =
            tokio::spawn(async move { collecting.collect(&HashSet::new()).await.unwrap() });
        let waits = "SELECT EXISTS (SELECT FROM pg_locks WHERE locktype='advisory' AND NOT granted
            AND database=(SELECT oid FROM pg_database WHERE datname=current_database()))";
        while !gate.query_one(waits, &[]).await.unwrap().get::<_, bool>(0) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let files = catalog.files();
        files
            .add(Bucket::Files, &mut pieces(b"again"[..].into()))
            .await
            .unwrap();
        gate.commit().await.unwrap();
        assert!(collecting.await.unwrap().is_empty());
        let again = [(sha256, 5)];
        let record = catalog.record(chat, About::default(), &again);
        record.await.unwrap();
        assert_eq!(read(&catalog, "ann", &sha256).await.unwrap(), b"again");
    })
    .await;
}

#[tokio::test]
async fn an_upgrade_holds_the_first_large_file_back_until_it_is_done() {
    databases(|mut db, mut target, dir| async move {
        let (log, _, _) = seed(&mut db, &dir).await;
        let root = dir.0.join("source");
        let chat = holder(Kind::Conversation, "ann", "chat");
        let other = connect(&config(&db).await).await;
        // Without the table, and then with an empty one.
        for turn in ["absent", "empty"] {
            let files = LargeFiles::built_in(root.clone());
            let set = dir.0.join(turn);
            plan()
                .upgrade(&mut db, &mut target, &files, &set, &log, async |_| {
                    let late = async { add(&catalog(&other, &root).await, chat, b"late").await };
                    let waited = tokio::time::timeout(Duration::from_millis(500), late).await;
                    assert!(waited.is_err(), "{turn}: stored, but not in the backup");
                    Ok(())
                })
                .await
                .unwrap();
            catalog(&db, &root).await;
        }
        add(&catalog(&db, &root).await, chat, b"late").await;
    })
    .await;
}

#[tokio::test]
async fn a_backup_carries_the_held_files_and_protects_what_products_point_to() {
    databases(|mut db, mut target, dir| async move {
        let (log, _, hashes) = seed(&mut db, &dir).await;
        let catalog = catalog(&db, &dir.0.join("source")).await;
        let chat = holder(Kind::Conversation, "ann", "chat");
        let held = add(&catalog, chat, b"a recording").await;
        let gone = add(&catalog, chat, b"let go").await;
        catalog.keep(chat, &[held]).await.unwrap();
        // No product names `psyche_files.objects`. The plan finds it.
        let (set, dest) = (dir.0.join("set"), dir.0.join("restored"));
        plan()
            .capture(&mut db, catalog.files(), &set, &log)
            .await
            .unwrap();
        plan()
            .restore(&mut target, &set, &dest, &log)
            .await
            .unwrap();
        let restored = self::catalog(&target, &dest).await;
        let bytes = read(&restored, "ann", &held).await.unwrap();
        assert_eq!(bytes, b"a recording");
        assert!(read(&restored, "ann", &gone).await.is_err());

        fs::create_dir(dir.0.join("sets")).unwrap();
        let (often, two) = (1.try_into().unwrap(), 2.try_into().unwrap());
        let backups = Backups::open(&dir.0.join("sets"), plan(), log, often, two);
        age(&db, &dir.0.join("source"), WEEK * 2).await;
        let removed = backups.unwrap().collect(&mut db, &catalog).await;
        assert_eq!(removed.unwrap(), 1);
        for sha256 in [held, hashes[0], hashes[1]] {
            let path = dir.0.join("source/files").join(sha256.to_string());
            assert!(path.exists(), "the product's own table protects it");
        }
    })
    .await;
}

fn git(dir: &Path, args: &[&str]) -> Vec<u8> {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?} failed");
    out.stdout
}

struct Repo {
    forge: Forge,
    log: Ledger,
    catalog: Arc<Catalog>,
    film: Vec<u8>,
    sha256: Sha256,
}

/// A Forge that commits pointers from 1 MiB on, with one film to commit.
async fn repo(db: &mut Client, target: &Client, dir: &Temp) -> Repo {
    let (log, _, _) = seed(db, dir).await;
    let catalog = Arc::new(catalog(db, &dir.0.join("source")).await);
    Forge::prepare(db).await.unwrap();
    Forge::prepare(target).await.unwrap();
    let threshold = Threshold::mebibytes(1).unwrap();
    let forge =
        Forge::new(dir.0.join("git"), log.clone()).with_large_files(catalog.clone(), threshold);
    forge.create(db, "design", Use::Code, None).await.unwrap();
    let film: Vec<u8> = (0..(1 << 20) + 1).map(|at| (at / 11) as u8).collect();
    let sha256 = Sha256(sha2::Sha256::digest(&film).into());
    Repo {
        forge,
        log,
        catalog,
        film,
        sha256,
    }
}

async fn main(repo: &Repo, db: &Client) -> Worktree {
    repo.forge
        .checkout(db, "design", "main", None)
        .await
        .unwrap()
}

#[tokio::test]
async fn history_keeps_three_lines_for_a_large_file_and_every_read_gives_its_bytes() {
    databases(|mut db, mut target, dir| async move {
        for (mebibytes, taken) in [(0, false), (1, true), (14, true), (15, false)] {
            assert_eq!(Threshold::mebibytes(mebibytes).is_some(), taken);
        }
        assert_eq!(Threshold::default().bytes(), 8 << 20);
        let repo = repo(&mut db, &target, &dir).await;
        let (film, sha256) = (&repo.film, repo.sha256);
        let mut work = main(&repo, &db).await;
        let at_threshold = &film[..1 << 20];
        work.write("film", film).unwrap();
        work.write("small", at_threshold).unwrap();
        fs::write(dir.0.join("outside"), film).unwrap();
        work.write_file("same", &dir.0.join("outside")).unwrap();
        assert_eq!(&work.read("film").await.unwrap(), film, "before the push");
        let head = work.commit().unwrap();
        work.push(&mut db).await.unwrap();

        let clone = dir.0.join("clone");
        let copy = repo.forge.clone_into(&mut db, "design", None, &clone);
        copy.await.unwrap();
        let text = format!("large-file 1\nsha256 {sha256}\nsize {}\n", film.len());
        for name in ["film", "same"] {
            let blob = git(&clone, &["cat-file", "blob", &format!("{head}:{name}")]);
            assert_eq!(String::from_utf8(blob).unwrap(), text);
            assert_eq!(&fs::read(clone.join(name)).unwrap(), film);
            assert_eq!(&work.show(&head, name).await.unwrap(), film);
        }
        assert_eq!(
            git(&clone, &["cat-file", "blob", &format!("{head}:small")]),
            at_threshold
        );
        // Another checkout starts from the pointer.
        let again = repo
            .forge
            .checkout(&db, "design", "other", Some("main"))
            .await
            .unwrap();
        assert_eq!(&again.read("film").await.unwrap(), film);

        // The history protects it, and a restore brings both back.
        let source = dir.0.join("source");
        age(&db, &source, WEEK * 2).await;
        let removed = plan().collect(&mut db, &repo.catalog).await;
        assert_eq!(removed.unwrap(), 0);
        let (set, dest) = (dir.0.join("set"), dir.0.join("dest"));
        let plan = plan().with_forge(&repo.forge);
        let log = &repo.log;
        plan.capture(&mut db, repo.catalog.files(), &set, log)
            .await
            .unwrap();
        plan.restore(&mut target, &set, &dest, log).await.unwrap();
        let restored = dest.join("files").join(sha256.to_string());
        assert_eq!(&fs::read(restored).unwrap(), film);
    })
    .await;
}

#[tokio::test]
async fn a_large_file_outlives_the_source_it_was_made_from() {
    databases(|mut db, target, dir| async move {
        let repo = repo(&mut db, &target, &dir).await;
        let mut work = main(&repo, &db).await;
        let film = &repo.film;
        work.write_from(&db, "film", film, "one", "message")
            .await
            .unwrap();
        work.commit().unwrap();
        work.push(&mut db).await.unwrap();
        let log = &repo.log;
        log.withdraw(&log.id().to_string(), "one", "message")
            .unwrap();
        let mut work = main(&repo, &db).await;
        assert_eq!(&work.read("film").await.unwrap(), film);
        work.write("copy", film).unwrap();
        work.commit().unwrap();
        work.push(&mut db).await.unwrap();
        let copy = repo.forge.read(&mut db, "design", "copy", None).await;
        assert_eq!(&copy.unwrap().bytes, film);
    })
    .await;
}

#[tokio::test]
async fn a_pointer_without_its_bytes_is_never_published_or_passed_off_as_the_file() {
    databases(|mut db, target, dir| async move {
        let repo = repo(&mut db, &target, &dir).await;
        let mut work = main(&repo, &db).await;
        // Someone commits the three lines by hand.
        let gone = Sha256(sha2::Sha256::digest(b"gone").into());
        let text = format!("large-file 1\nsha256 {gone}\nsize 4\n");
        work.write("film", text.as_bytes()).unwrap();
        work.commit().unwrap();
        let refused = work.push(&mut db).await;
        assert!(
            matches!(refused, Err(ForgeError::Invalid(_))),
            "{refused:?}"
        );
        let published = main(&repo, &db).await;
        assert!(published.read("film").await.is_err());

        let mut work = main(&repo, &db).await;
        work.write("film", &repo.film).unwrap();
        let head = work.commit().unwrap();
        work.push(&mut db).await.unwrap();
        let path = dir.0.join("source/files").join(repo.sha256.to_string());
        fs::remove_file(path).unwrap();
        let fresh = main(&repo, &db).await;
        assert!(fresh.read("film").await.is_err());
        assert!(fresh.show(&head, "film").await.is_err());
        let clone = dir.0.join("clone");
        let copy = repo.forge.clone_into(&mut db, "design", None, &clone);
        assert!(copy.await.is_err());
        assert!(!clone.exists());
    })
    .await;
}

#[tokio::test]
async fn files_and_merges_on_the_git_server_hold_the_large_files_they_point_to() {
    databases(|mut db, target, dir| async move {
        let repo = repo(&mut db, &target, &dir).await;
        let (forge, film, jo) = (&repo.forge, &repo.film, Caller::owner("jo"));
        let (version, head) = forge
            .write(&mut db, &jo, "design", None, "film", Some(film), None, None)
            .await
            .unwrap();
        let found = forge.read(&mut db, "design", "film", None).await.unwrap();
        assert_eq!((&found.bytes, Some(found.version)), (film, version));
        let work = main(&repo, &db).await;
        assert_eq!(&work.read("film").await.unwrap(), film);

        // Another program commits the three lines, as a clone of Git has them.
        let clone = dir.0.join("clone");
        let from = forge.folder(&mut db, "design").await.unwrap();
        git(&dir.0, &["clone", "-q", from.to_str().unwrap(), "clone"]);
        let commit = |text: &str| {
            fs::write(clone.join("copy"), text).unwrap();
            git(&clone, &["add", "copy"]);
            let who = ["-c", "user.name=Jo", "-c", "user.email=jo@example.org"];
            git(&clone, &[&who[..], &["commit", "-qm", "Copy"]].concat());
            let head = git(&clone, &["rev-parse", "HEAD"]);
            String::from_utf8(head).unwrap().trim().to_owned()
        };
        let gone = Sha256(sha2::Sha256::digest(b"gone").into());
        let bad = commit(&format!("large-file 1\nsha256 {gone}\nsize 4\n"));
        let taken = forge.take(&mut db, &jo, "design", "main", &clone, &bad);
        assert!(matches!(taken.await, Err(ForgeError::Invalid(_))));
        git(&clone, &["reset", "-q", "--hard", &head]);
        let text = fs::read_to_string(clone.join("film")).unwrap();
        let good = commit(&text);

        // Nobody holds the film any more, and the next change takes it up again.
        let released = "UPDATE psyche_files.objects SET released=now()";
        assert_eq!(db.execute(released, &[]).await.unwrap(), 1);
        let taken = forge.take(&mut db, &jo, "design", "main", &clone, &good);
        taken.await.unwrap();
        age(&db, &dir.0.join("source"), WEEK * 2).await;
        let removed = plan().collect(&mut db, &repo.catalog).await;
        assert_eq!(removed.unwrap(), 0);
        let found = forge.read(&mut db, "design", "copy", None).await.unwrap();
        assert_eq!(&found.bytes, film);
    })
    .await;
}

#[tokio::test]
async fn files_from_an_earlier_place_come_in_and_a_shared_place_keeps_its_own() {
    databases(|db, _, dir| async move {
        for own in [true, false] {
            let place = |name: &str| dir.0.join(format!("{name}-{own}"));
            let (root, old) = (place("new"), place("old"));
            let holder = holder(Kind::Conversation, "ann", "folder");
            let before = catalog(&db, &old).await;
            let film = add(&before, holder, b"film").await;
            let both = add(&before, holder, b"both").await;
            let former = LargeFiles::built_in(old.clone());
            let mut stranger = pieces(b"stranger"[..].into());
            former.add(Bucket::Files, &mut stranger).await.unwrap();

            let now = catalog(&db, &root).await;
            add(&now, holder, b"both").await;
            assert!(read(&now, "ann", &film).await.is_err());
            for _ in 0..2 {
                now.bring(&former, own).await.unwrap();
                for (sha256, bytes) in [(&film, b"film"), (&both, b"both")] {
                    assert_eq!(read(&now, "ann", sha256).await.unwrap(), bytes);
                }
                // Nobody here holds the last one, and somebody else may.
                let expected = if own { (3, 0) } else { (2, 3) };
                assert_eq!((kept(&root), kept(&old)), expected);
            }

            // A damaged one stays where it is, and the others come all the same.
            let lost = add(&before, holder, b"lost").await;
            let last = add(&before, holder, b"last").await;
            fs::write(old.join("files").join(lost.to_string()), b"tsol").unwrap();
            let brought = now.bring(&former, own).await;
            assert!(matches!(
                brought,
                Err(CatalogError::Bytes(StoreError::Differs(_)))
            ));
            assert_eq!(read(&now, "ann", &last).await.unwrap(), b"last");
            assert!(old.join("files").join(lost.to_string()).exists());

            // A damaged copy of the same size here does not cost the good one there.
            let good = add(&before, holder, b"good").await;
            fs::write(root.join("files").join(good.to_string()), b"doog").unwrap();
            assert!(now.bring(&former, own).await.is_err());
            assert_eq!(read(&before, "ann", &good).await.unwrap(), b"good");
        }
    })
    .await;
}
