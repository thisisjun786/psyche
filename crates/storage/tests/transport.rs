// SPDX-License-Identifier: AGPL-3.0-only
//! A job stops on one worker and goes on where it was on another.
#![cfg(unix)]
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path as Name, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::get;
use psys_contract::handoff::{Notes, Parcel, ParcelLimits, Refusal};
use psys_storage::large_files::{Address, LargeFiles};
use psys_storage::transport::*;
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

const LIMITS: ParcelLimits = ParcelLimits {
    files: 100,
    file_bytes: 1 << 30,
    total_bytes: 1 << 31,
};

fn git(folder: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(folder)
        .args([
            "-c",
            "user.name=Keeper",
            "-c",
            "user.email=keeper@localhost",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "{args:?} {out:?}");
    String::from_utf8(out.stdout).unwrap().trim_end().into()
}

fn notes() -> Notes {
    Notes {
        decisions: vec!["keep the old format".into()],
        next_action: "run the tests".into(),
        ..Notes::default()
    }
}

struct Desk {
    dir: tempfile::TempDir,
}

impl Desk {
    /// A checkout in the middle of its work, with a session beside it.
    fn new() -> Self {
        let desk = Self {
            dir: tempfile::tempdir().unwrap(),
        };
        let work = desk.at("work");
        fs::create_dir(&work).unwrap();
        git(&work, &["init", "--quiet", "--initial-branch=main"]);
        fs::write(work.join("log.txt"), "one\n").unwrap();
        fs::write(work.join("gone.txt"), "x\n").unwrap();
        fs::write(work.join(".gitignore"), "/model.bin\n/cache/\n").unwrap();
        git(&work, &["add", "--all"]);
        git(&work, &["commit", "--quiet", "-m", "Start"]);
        git(&work, &["switch", "--quiet", "-c", "feat/tide"]);
        fs::write(work.join("log.txt"), "two\n").unwrap();
        git(&work, &["commit", "--quiet", "--all", "-m", "Two"]);
        // Not committed yet: a change, a removal, a new script.
        fs::write(work.join("log.txt"), "three\n").unwrap();
        fs::remove_file(work.join("gone.txt")).unwrap();
        fs::create_dir(work.join("bin")).unwrap();
        fs::write(work.join("bin/run"), "#!/bin/sh\n").unwrap();
        let run = fs::Permissions::from_mode(0o755);
        fs::set_permissions(work.join("bin/run"), run).unwrap();
        // Ignored: only one of them is worth taking along.
        fs::write(work.join("model.bin"), vec![7; 3 << 20]).unwrap();
        fs::create_dir(work.join("cache")).unwrap();
        fs::write(work.join("cache/junk"), "junk").unwrap();
        fs::create_dir_all(desk.at("state/runs")).unwrap();
        fs::write(desk.at("state/runs/journal.jsonl"), "{\"turn\":4}\n").unwrap();
        desk
    }

    fn at(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn store(&self, name: &str) -> LargeFiles {
        LargeFiles::built_in(self.at(name))
    }

    async fn pack(&self, store: &LargeFiles, files: &[&str]) -> Result<Parcel, TransportError> {
        let files: Vec<String> = files.iter().map(|name| (*name).into()).collect();
        let contents = Contents {
            job: "tide",
            notes: &notes(),
            work: &self.at("work"),
            files: &files,
            session: Some((&self.at("state"), &["runs/journal.jsonl".into()])),
        };
        Ok(pack(store, contents, &LIMITS).await?.parcel)
    }

    /// Nothing but these names is left beside the job.
    fn holds_only(&self, names: &[&str]) {
        let mut found: Vec<_> = fs::read_dir(self.dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        found.sort();
        assert_eq!(found, names);
    }
}

/// As if the file had been written a while ago.
fn set_back(path: &Path) {
    let then = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
    let file = fs::File::options().write(true).open(path).unwrap();
    file.set_modified(then).unwrap();
}

fn status(work: &Path) -> String {
    git(work, &["status", "--porcelain", "--untracked-files=all"])
}

#[tokio::test]
async fn a_job_goes_on_elsewhere_exactly_where_it_was() {
    let desk = Desk::new();
    let work = desk.at("work");
    let (head, before) = (git(&work, &["rev-parse", "HEAD"]), status(&work));
    let refs = git(&work, &["for-each-ref"]);
    let (here, there) = (desk.store("here"), desk.store("there"));
    let parcel = desk.pack(&here, &["model.bin"]).await.unwrap();
    assert_eq!(
        (status(&work), git(&work, &["for-each-ref"])),
        (before.clone(), refs)
    );

    // The manifest crosses as text, the bytes from store to store.
    let parcel: Parcel = serde_json::from_str(&serde_json::to_string(&parcel).unwrap()).unwrap();
    drop(carry(&parcel, &here, &there, &LIMITS).await.unwrap());
    fs::remove_dir_all(desk.at("here")).unwrap();
    fs::remove_dir_all(&work).unwrap();

    let moved = unpack(&there, &parcel, &desk.at("job"), &LIMITS)
        .await
        .unwrap();
    assert_eq!(moved.work, desk.at("job/work"));
    assert_eq!(git(&moved.work, &["rev-parse", "HEAD"]), head);
    assert_eq!(git(&moved.work, &["branch", "--show-current"]), "feat/tide");
    assert_eq!(status(&moved.work), before);
    assert_eq!(git(&moved.work, &["for-each-ref", "refs/psyche"]), "");
    assert_eq!(fs::read(moved.work.join("log.txt")).unwrap(), b"three\n");
    assert_eq!(
        fs::read(moved.work.join("model.bin")).unwrap(),
        vec![7; 3 << 20]
    );
    assert!(!moved.work.join("cache").exists() && !moved.work.join("gone.txt").exists());
    let mode = |path: PathBuf| fs::metadata(path).unwrap().permissions().mode();
    assert_eq!(mode(moved.work.join("bin/run")) & 0o100, 0o100);
    assert_eq!(mode(desk.at("job")) & 0o777, 0o700);
    let journal = fs::read_to_string(moved.session.join("runs/journal.jsonl")).unwrap();
    assert_eq!(journal, "{\"turn\":4}\n");
    assert_eq!(parcel.notes, notes());
    // It is an ordinary checkout and can be moved again.
    git(&moved.work, &["fsck", "--strict"]);
    git(&moved.work, &["add", "--all"]);
    git(&moved.work, &["commit", "--quiet", "-m", "Three"]);
    desk.holds_only(&["job", "state", "there"]);
}

#[tokio::test]
async fn damaged_or_missing_content_restores_nothing() {
    let desk = Desk::new();
    let store = desk.store("store");
    let parcel = desk.pack(&store, &["model.bin"]).await.unwrap();
    let names = ["state", "store", "work"];
    for blob in parcel.blobs() {
        let object = desk.at("store/files").join(&blob.sha256);
        let good = fs::read(&object).unwrap();
        let mut flipped = good.clone();
        flipped[good.len() / 2] ^= 1;
        let longer = [&good[..], b"x"].concat();
        for bad in [&flipped, &longer, &good[..good.len() - 1].to_vec()] {
            fs::write(&object, bad).unwrap();
            let result = unpack(&store, &parcel, &desk.at("job"), &LIMITS).await;
            assert!(
                matches!(result, Err(TransportError::Damaged(_))),
                "{result:?}"
            );
            desk.holds_only(&names);
            // A copy of the same length does not reach another store either.
            let other = desk.store("other");
            let carried = carry(&parcel, &store, &other, &LIMITS).await;
            assert!(matches!(carried, Err(TransportError::Damaged(_))));
            assert!(!desk.at("other/files").join(&blob.sha256).exists());
            // A wrong length is refused before the other store is even made.
            if desk.at("other").exists() {
                fs::remove_dir_all(desk.at("other")).unwrap();
            }
        }
        fs::remove_file(&object).unwrap();
        let result = unpack(&store, &parcel, &desk.at("job"), &LIMITS).await;
        assert!(
            matches!(result, Err(TransportError::Missing(_))),
            "{result:?}"
        );
        desk.holds_only(&names);
        fs::write(&object, good).unwrap();
    }
    unpack(&store, &parcel, &desk.at("job"), &LIMITS)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_changed_manifest_cannot_write_outside_or_over_the_code() {
    let desk = Desk::new();
    let outside = desk.at("outside");
    fs::create_dir(&outside).unwrap();
    symlink(&outside, desk.at("work/exit")).unwrap();
    let store = desk.store("store");
    let parcel = desk.pack(&store, &["model.bin"]).await.unwrap();
    let dest = desk.at("job");
    for (name, inside) in [
        ("../escape", false),
        ("/tmp/escape", false),
        ("a/../../escape", false),
        (".git/hooks/post-checkout", false),
        ("exit/escape", true),
        ("log.txt/escape", true),
        ("log.txt", true),
        ("bin", true),
    ] {
        let mut changed = parcel.clone();
        changed.files[0].name = name.into();
        let result = unpack(&store, &changed, &dest, &LIMITS).await;
        match result {
            Err(TransportError::Refused(Refusal::Invalid(_))) if !inside => {}
            Err(TransportError::InTheWay(_)) if inside => {}
            other => panic!("{name}: {other:?}"),
        }
        assert!(!dest.exists() && fs::read_dir(&outside).unwrap().next().is_none());
    }
    let mut other = parcel.clone();
    other.code.as_mut().unwrap().head = "0".repeat(40);
    let result = unpack(&store, &other, &dest, &LIMITS).await;
    assert!(matches!(result, Err(TransportError::Code(_))), "{result:?}");
    desk.holds_only(&["outside", "state", "store", "work"]);
}

#[tokio::test]
async fn limits_an_existing_destination_and_links_are_refused() {
    let desk = Desk::new();
    let store = desk.store("store");
    symlink("/etc/hostname", desk.at("work/cache/link")).unwrap();
    symlink("/etc", desk.at("work/cache/folder")).unwrap();
    for name in [
        "cache/link",
        "cache/folder/hostname",
        "cache",
        "nothing",
        "../state",
    ] {
        let result = desk.pack(&store, &[name]).await;
        assert!(matches!(result, Err(TransportError::NotAFile(_))), "{name}");
    }
    let parcel = desk.pack(&store, &["model.bin"]).await.unwrap();
    let small = ParcelLimits {
        file_bytes: 1 << 20,
        ..LIMITS
    };
    let result = unpack(&store, &parcel, &desk.at("job"), &small).await;
    assert!(matches!(
        result,
        Err(TransportError::Refused(Refusal::ParcelTooLarge))
    ));
    fs::create_dir(desk.at("job")).unwrap();
    let result = unpack(&store, &parcel, &desk.at("job"), &LIMITS).await;
    assert!(matches!(result, Err(TransportError::Occupied)));
    assert!(fs::read_dir(desk.at("job")).unwrap().next().is_none());
}

#[tokio::test]
async fn a_cleanup_of_the_store_cannot_take_a_parcel_that_is_being_recorded() {
    let desk = Desk::new();
    let store = desk.store("store");
    let work = desk.at("work");
    let contents = Contents {
        job: "tide",
        notes: &notes(),
        work: &work,
        files: &[],
        session: None,
    };
    let packed = pack(&store, contents, &LIMITS).await.unwrap();
    let key = packed.parcel.code.as_ref().unwrap().bundle.sha256.clone();
    drop(packed.guard);
    let bucket = psys_storage::large_files::Bucket::Files;
    assert!(!store.delete_if_unpinned(bucket, &key).await.unwrap());
}

#[tokio::test]
async fn shallow_detached_and_plain_folders_travel_too() {
    let desk = Desk::new();
    let work = desk.at("work");
    git(&work, &["commit", "--quiet", "--all", "-m", "Three"]);
    let url = format!("file://{}", work.display());
    let args = ["clone", "--quiet", "--depth=1", &url, "shallow"];
    git(desk.dir.path(), &args);
    let shallow = desk.at("shallow");
    git(&shallow, &["checkout", "--quiet", "--detach"]);
    let plain = desk.at("plain");
    fs::create_dir(&plain).unwrap();
    fs::write(plain.join("data.csv"), "1,2").unwrap();
    let store = desk.store("store");
    let session = desk.at("state");
    for (n, (folder, files)) in [(&shallow, vec![]), (&plain, vec!["data.csv".to_owned()])]
        .into_iter()
        .enumerate()
    {
        let contents = Contents {
            job: "tide",
            notes: &notes(),
            work: folder,
            files: &files,
            session: Some((&session, &[])),
        };
        let parcel = pack(&store, contents, &LIMITS).await.unwrap().parcel;
        let dest = desk.at(&format!("job{n}"));
        let moved = unpack(&store, &parcel, &dest, &LIMITS).await.unwrap();
        if parcel.code.is_some() {
            let head = |at: &Path| git(at, &["rev-parse", "HEAD"]);
            assert_eq!(head(&moved.work), head(&shallow));
            assert_eq!(git(&moved.work, &["branch", "--show-current"]), "");
            assert_eq!(git(&moved.work, &["rev-list", "--count", "HEAD"]), "1");
        } else {
            assert_eq!(fs::read(moved.work.join("data.csv")).unwrap(), b"1,2");
        }
    }
}

#[tokio::test]
async fn what_the_person_ignores_in_every_repository_does_not_travel() {
    let desk = Desk::new();
    let work = desk.at("work");
    fs::write(desk.at("ignore"), ".env\n").unwrap();
    let rules = desk.at("ignore");
    let rules = rules.to_str().unwrap();
    git(&work, &["config", "core.excludesFile", rules]);
    fs::write(work.join(".env"), "TOKEN=x\n").unwrap();
    let store = desk.store("store");
    let parcel = desk.pack(&store, &[]).await.unwrap();
    let moved = unpack(&store, &parcel, &desk.at("job"), &LIMITS)
        .await
        .unwrap();
    assert!(moved.work.join("bin/run").exists());
    assert!(!moved.work.join(".env").exists());
}

#[tokio::test]
async fn a_named_file_travels_once_whether_git_knows_it_or_not() {
    let desk = Desk::new();
    let work = desk.at("work");
    // Untracked and not ignored, with characters that mean something to Git.
    fs::create_dir(work.join("data")).unwrap();
    for name in ["data/set[1]*.csv", "data/set1.csv"] {
        fs::write(work.join(name), name).unwrap();
    }
    let before = status(&work);
    let store = desk.store("store");
    let named = ["data/set[1]*.csv", "log.txt", "model.bin"];
    let parcel = desk.pack(&store, &named).await.unwrap();
    let apart: Vec<_> = parcel.files.iter().map(|file| file.name.as_str()).collect();
    assert_eq!(apart, ["data/set[1]*.csv", "model.bin"]);
    let moved = unpack(&store, &parcel, &desk.at("job"), &LIMITS)
        .await
        .unwrap();
    for name in ["data/set[1]*.csv", "data/set1.csv", "log.txt", "model.bin"] {
        let read = |work: &Path| fs::read(work.join(name)).unwrap();
        assert!(read(&moved.work) == read(&work), "{name}");
    }
    assert_eq!(status(&moved.work), before);
    // The code does not hold the bytes a second time.
    let code = parcel.code.unwrap().uncommitted.unwrap();
    let tree = git(&moved.work, &["ls-tree", "-r", "--name-only", &code]);
    assert!(
        !tree.contains("set[1]") && tree.contains("set1.csv"),
        "{tree}"
    );
}

/// Git LFS commits a pointer. The bytes are only in the folder of the job.
#[tokio::test]
async fn the_content_of_lfs_files_travels_and_replaces_only_its_pointer() {
    use sha2::Digest as _;
    let desk = Desk::new();
    let work = desk.at("work");
    let content = vec![9; 2 << 20];
    let sha256: String = sha2::Sha256::digest(&content)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let pointer = |sha256: &str, size: usize| {
        format!("version https://git-lfs.github.com/spec/v1\noid sha256:{sha256}\nsize {size}\n")
    };
    let (named, unnamed, absent) = ("a b.weights", "deep/c.weights", "absent.weights");
    fs::create_dir(work.join("deep")).unwrap();
    fs::write(work.join(".gitattributes"), "*.weights filter=lfs -text\n").unwrap();
    for name in [named, unnamed] {
        fs::write(work.join(name), &content).unwrap();
        set_back(&work.join(name));
    }
    // As long as what it stands for, which must not be mistaken for it.
    let not_here = pointer(&"0".repeat(64), 128);
    assert_eq!(not_here.len(), 128);
    fs::write(work.join(absent), &not_here).unwrap();
    // Git LFS commits through a filter like this one.
    let filter = format!(
        "filter.lfs.clean=cat >/dev/null; printf '{}'",
        pointer(&sha256, content.len()).replace('\n', "\\n")
    );
    git(&work, &["-c", &filter, "add", named, unnamed]);
    git(&work, &["add", "--all"]);
    git(&work, &["commit", "--quiet", "-m", "Weights"]);
    let store = desk.store("store");
    let parcel = desk.pack(&store, &[named]).await.unwrap();
    let apart: Vec<_> = parcel.files.iter().map(|file| file.name.as_str()).collect();
    assert_eq!(apart, [named, unnamed]);
    let moved = unpack(&store, &parcel, &desk.at("job"), &LIMITS)
        .await
        .unwrap();
    for name in [named, unnamed] {
        assert!(
            fs::read(moved.work.join(name)).unwrap() == content,
            "{name}"
        );
        let committed = git(&moved.work, &["show", &format!("HEAD:{name}")]);
        assert_eq!(committed, pointer(&sha256, content.len()).trim_end());
    }
    let left = fs::read_to_string(moved.work.join(absent)).unwrap();
    assert_eq!(left, not_here);
    let objects = moved.work.join(".git/lfs/objects");
    let object = objects.join(&sha256[..2]).join(&sha256[2..4]).join(&sha256);
    assert!(fs::read(object).unwrap() == content);

    // It can go on from there, still with its content.
    let contents = Contents {
        job: "tide",
        notes: &notes(),
        work: &moved.work,
        files: &[],
        session: None,
    };
    let next = pack(&store, contents, &LIMITS).await.unwrap().parcel;
    let third = unpack(&store, &next, &desk.at("third"), &LIMITS)
        .await
        .unwrap();
    for name in [named, unnamed] {
        assert!(
            fs::read(third.work.join(name)).unwrap() == content,
            "{name}"
        );
    }

    // Other bytes do not take the place of the pointer.
    let mut changed = parcel.clone();
    changed.files[0].blob = changed.code.as_ref().unwrap().bundle.clone();
    let result = unpack(&store, &changed, &desk.at("other"), &LIMITS).await;
    assert!(
        matches!(result, Err(TransportError::InTheWay(_))),
        "{result:?}"
    );
    // Nor does a damaged object leave here as what the pointer names.
    let zeros = "0".repeat(64);
    let object = work.join(".git/lfs/objects/00/00").join(zeros);
    fs::create_dir_all(object.parent().unwrap()).unwrap();
    fs::write(object, "damaged").unwrap();
    let result = desk.pack(&store, &[]).await;
    assert!(
        matches!(result, Err(TransportError::Damaged(_))),
        "{result:?}"
    );
}

/// Git LFS keeps what was staged or committed once, even if no file shows it.
#[tokio::test]
async fn lfs_content_that_no_file_shows_travels_unless_a_remote_has_it() {
    use sha2::Digest as _;
    for moved_store in [false, true] {
        let desk = Desk::new();
        let work = desk.at("work");
        fs::write(work.join(".gitattributes"), "*.weights filter=lfs -text\n").unwrap();
        let mut objects = work.join(".git/lfs/objects");
        if moved_store {
            objects = desk.at("lfs/objects");
            let to = desk.at("lfs");
            git(&work, &["config", "lfs.storage", to.to_str().unwrap()]);
        }
        // Stage as the filter of Git LFS does.
        let stage = |content: &str| {
            let sha256: String = sha2::Sha256::digest(content)
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect();
            let object = objects.join(&sha256[..2]).join(&sha256[2..4]).join(&sha256);
            fs::create_dir_all(object.parent().unwrap()).unwrap();
            fs::write(object, content).unwrap();
            let pointer = format!(
                "version https://git-lfs.github.com/spec/v1\noid sha256:{sha256}\nsize {}\n",
                content.len()
            );
            fs::write(work.join("a.weights"), pointer).unwrap();
            git(&work, &["add", "--all"]);
            sha256
        };
        let commit = || git(&work, &["commit", "--quiet", "-m", "Weights"]);
        stage("on the server");
        commit();
        git(&work, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
        let mut expected = vec![stage("in an older commit")];
        commit();
        expected.push(stage("in the last commit"));
        commit();
        expected.push(stage("only staged"));
        fs::remove_file(work.join("a.weights")).unwrap();
        expected.sort();

        let store = desk.store("store");
        let parcel = desk.pack(&store, &[]).await.unwrap();
        let large = &parcel.code.as_ref().unwrap().large;
        let large: Vec<_> = large.iter().map(|blob| blob.sha256.clone()).collect();
        assert_eq!(large, expected);
        let moved = unpack(&store, &parcel, &desk.at("job"), &LIMITS)
            .await
            .unwrap();
        for sha256 in &expected {
            let object = Path::new(&sha256[..2]).join(&sha256[2..4]).join(sha256);
            let arrived = moved.work.join(".git/lfs/objects").join(&object);
            assert_eq!(
                fs::read(arrived).unwrap(),
                fs::read(objects.join(&object)).unwrap()
            );
        }
        assert_eq!(status(&moved.work), status(&work));
    }
}

#[tokio::test]
async fn a_change_that_git_does_not_show_travels_too() {
    let desk = Desk::new();
    let work = desk.at("work");
    git(&work, &["add", "--all"]);
    for name in ["same.txt", "skipped.txt", "trusted.txt", "sparse.txt"] {
        fs::write(work.join(name), "old\n").unwrap();
        set_back(&work.join(name));
    }
    git(&work, &["add", "--all"]);
    git(&work, &["commit", "--quiet", "-m", "Four"]);
    for name in ["skipped.txt", "sparse.txt"] {
        git(&work, &["update-index", "--skip-worktree", name]);
    }
    git(
        &work,
        &["update-index", "--assume-unchanged", "trusted.txt"],
    );
    fs::remove_file(work.join("sparse.txt")).unwrap();
    // `same.txt` has the size and the time of the file that was committed.
    for name in ["same.txt", "skipped.txt", "trusted.txt"] {
        fs::write(work.join(name), "new\n").unwrap();
        set_back(&work.join(name));
    }
    set_back(&work.join(".git/index"));
    let flags = git(&work, &["ls-files", "-v"]);
    let store = desk.store("store");
    let parcel = desk.pack(&store, &["skipped.txt"]).await.unwrap();
    assert_eq!(git(&work, &["ls-files", "-v"]), flags);
    let moved = unpack(&store, &parcel, &desk.at("job"), &LIMITS)
        .await
        .unwrap();
    for name in ["same.txt", "skipped.txt", "trusted.txt"] {
        let text = fs::read_to_string(moved.work.join(name)).unwrap();
        assert_eq!(text, "new\n", "{name}");
    }
    // It was only not checked out, not removed.
    let text = fs::read_to_string(moved.work.join("sparse.txt")).unwrap();
    assert_eq!(text, "old\n");
}

#[tokio::test]
async fn staged_work_stays_staged_even_where_the_files_differ() {
    let desk = Desk::new();
    let work = desk.at("work");
    // Staged and then taken back, staged and changed again, staged and removed.
    git(&work, &["add", "log.txt"]);
    fs::write(work.join("log.txt"), "two\n").unwrap();
    fs::write(work.join("next.txt"), "first\n").unwrap();
    fs::write(work.join("only-staged.txt"), "kept\n").unwrap();
    git(&work, &["add", "next.txt", "only-staged.txt"]);
    fs::write(work.join("next.txt"), "second\n").unwrap();
    fs::remove_file(work.join("only-staged.txt")).unwrap();
    let look = |folder: &Path| {
        let shown = [":log.txt", ":next.txt", ":only-staged.txt"]
            .map(|name| git(folder, &["cat-file", "-p", name]));
        (status(folder), shown)
    };
    let before = look(&work);
    let store = desk.store("store");
    let parcel = desk.pack(&store, &[]).await.unwrap();
    assert_eq!(look(&work), before);
    let moved = unpack(&store, &parcel, &desk.at("job"), &LIMITS)
        .await
        .unwrap();
    assert_eq!(look(&moved.work), before);
    assert_eq!(fs::read(moved.work.join("log.txt")).unwrap(), b"two\n");
    assert_eq!(fs::read(moved.work.join("next.txt")).unwrap(), b"second\n");
}

#[tokio::test]
async fn work_that_would_be_lost_is_named_instead() {
    let desk = Desk::new();
    let work = desk.at("work");
    let store = desk.store("store");
    let inner = work.join("inner");
    fs::create_dir(&inner).unwrap();
    git(&inner, &["init", "--quiet"]);
    git(
        &inner,
        &["commit", "--quiet", "--allow-empty", "-m", "Inner"],
    );
    let error = desk.pack(&store, &[]).await.unwrap_err().to_string();
    assert!(error.contains("inner"), "{error}");
    fs::remove_dir_all(&inner).unwrap();

    git(&work, &["commit", "--quiet", "--all", "-m", "Three"]);
    git(&work, &["switch", "--quiet", "main"]);
    fs::write(work.join("log.txt"), "other\n").unwrap();
    git(&work, &["commit", "--quiet", "--all", "-m", "Other"]);
    let merge = Command::new("git")
        .current_dir(&work)
        .args([
            "-c",
            "user.name=Keeper",
            "-c",
            "user.email=keeper@localhost",
        ])
        .args(["merge", "--quiet", "feat/tide"])
        .output()
        .unwrap();
    assert!(!merge.status.success());
    let error = desk.pack(&store, &[]).await.unwrap_err().to_string();
    assert!(error.contains("under way"), "{error}");
}

type Objects = Arc<Mutex<BTreeMap<String, (Bytes, String)>>>;

/// As much of S3 as a parcel needs, checksums included.
async fn bucket() -> (LargeFiles, Objects) {
    use base64::Engine as _;
    use sha2::Digest as _;
    let objects = Objects::default();
    async fn read(
        State(objects): State<Objects>,
        Name(key): Name<String>,
    ) -> Result<(HeaderMap, Bytes), StatusCode> {
        let objects = objects.lock().unwrap();
        let (bytes, sum) = objects.get(&key).ok_or(StatusCode::NOT_FOUND)?;
        let mut headers = HeaderMap::new();
        headers.insert("x-amz-checksum-sha256", sum.parse().unwrap());
        Ok((headers, bytes.clone()))
    }
    async fn write(
        State(objects): State<Objects>,
        Name(key): Name<String>,
        headers: HeaderMap,
        bytes: Bytes,
    ) -> StatusCode {
        let sum = headers["x-amz-checksum-sha256"]
            .to_str()
            .unwrap()
            .to_owned();
        let digest = sha2::Sha256::digest(&bytes);
        let length = headers["content-length"].to_str().unwrap();
        if base64::engine::general_purpose::STANDARD.encode(digest) != sum
            || length != bytes.len().to_string()
        {
            return StatusCode::BAD_REQUEST;
        }
        objects.lock().unwrap().insert(key, (bytes, sum));
        StatusCode::OK
    }
    let router = Router::new()
        .route("/files/{key}", get(read).put(write))
        .layer(axum::extract::DefaultBodyLimit::disable())
        .with_state(objects.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/files", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await });
    let address = Address::parse(&base).unwrap();
    let store = LargeFiles::new(address, "us-east-1", "id".into(), "secret".into());
    (store, objects)
}

#[tokio::test]
async fn an_external_store_carries_a_parcel_and_its_damage_is_seen() {
    let desk = Desk::new();
    let (remote, objects) = bucket().await;
    let parcel = desk.pack(&remote, &["model.bin"]).await.unwrap();
    assert_eq!(objects.lock().unwrap().len(), 3);
    let local = desk.store("local");
    drop(carry(&parcel, &remote, &local, &LIMITS).await.unwrap());
    unpack(&local, &parcel, &desk.at("near"), &LIMITS)
        .await
        .unwrap();
    unpack(&remote, &parcel, &desk.at("far"), &LIMITS)
        .await
        .unwrap();

    // Only what is missing is sent again.
    let model = parcel.files[0].blob.sha256.clone();
    objects.lock().unwrap().remove(&model);
    let result = unpack(&remote, &parcel, &desk.at("again"), &LIMITS).await;
    assert!(
        matches!(result, Err(TransportError::Missing(_))),
        "{result:?}"
    );
    drop(carry(&parcel, &local, &remote, &LIMITS).await.unwrap());
    let good = objects.lock().unwrap().len();
    assert_eq!(good, 3);
    let wrong = Bytes::from(vec![8; 3 << 20]);
    objects.lock().unwrap().get_mut(&model).unwrap().0 = wrong;
    let result = unpack(&remote, &parcel, &desk.at("again"), &LIMITS).await;
    assert!(
        matches!(result, Err(TransportError::Damaged(_))),
        "{result:?}"
    );
    assert!(!desk.at("again").exists());
}
