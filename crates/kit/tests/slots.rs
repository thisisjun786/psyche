// SPDX-License-Identifier: AGPL-3.0-only
//! Jobs on one worker never meet, and a finished one leaves only what would
//! otherwise be lost.
use psys_contract::outbound::OutboundPolicy;
use psys_kit::hands::slot_hands;
use psys_kit::outbound::Outbound;
use psys_kit::slots::{Finished, Keep, Slot, SlotError, Slots};
use psys_permission::{Decision, Gate, Rules};
use psys_session_journal::{Session, Sessions};
use psys_tools::catalog::WORKER_HELLO;
use psys_types::{Act, Call, Kind, Owner, RunId, SessionKey};
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

fn open(root: &Path, max: u32) -> Slots {
    let (slots, left) = Slots::open(root, max).unwrap();
    assert!(left.is_empty(), "{left:?}");
    slots
}

fn git(folder: &Path, args: &[&str]) {
    let status = Command::new("git")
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
    assert!(status.status.success(), "{args:?} {status:?}");
}

/// A bare repository with one commit, as a server would hold it.
fn origin(dir: &Path) -> PathBuf {
    let (seed, origin) = (dir.join("seed"), dir.join("origin.git"));
    fs::create_dir(&seed).unwrap();
    git(&seed, &["init", "--quiet", "--initial-branch=main"]);
    fs::write(seed.join("log.txt"), "one\n").unwrap();
    git(&seed, &["add", "--all"]);
    git(&seed, &["commit", "--quiet", "-m", "Start"]);
    git(dir, &["clone", "--quiet", "--bare", "seed", "origin.git"]);
    origin
}

fn checkout(slot: &Slot, origin: &Path) -> PathBuf {
    git(
        &slot.work(),
        &["clone", "--quiet", origin.to_str().unwrap(), "repo"],
    );
    slot.work().join("repo")
}

fn entries(folder: PathBuf) -> usize {
    fs::read_dir(folder).unwrap().count()
}

/// A program that leaves its parent, as a development server might. Returns its number.
fn detached(slot: &Slot) -> u32 {
    let pid = slot.tmp().join("pid");
    let status = slot
        .command("/bin/sh", &Outbound::default())
        .args(["-c", r#"sh -c 'trap "" HUP; echo $$ > pid; mv pid "$TMPDIR/pid"; exec /bin/sleep 300' >/dev/null 2>&1 &"#])
        .status()
        .unwrap();
    assert!(status.success());
    for _ in 0..500 {
        if let Ok(pid) = fs::read_to_string(&pid) {
            return pid.trim().parse().unwrap();
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("the program did not start");
}

fn running(pid: u32) -> bool {
    let output = Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .unwrap();
    let state = String::from_utf8(output.stdout).unwrap();
    !state.trim().is_empty() && !state.trim().starts_with('Z')
}

#[test]
fn two_jobs_on_one_repository_never_share_a_file() {
    let dir = tempfile::tempdir().unwrap();
    let origin = origin(dir.path());
    let slots = open(&dir.path().join("slots"), 2);
    let (a, b) = (slots.acquire("a").unwrap(), slots.acquire("b").unwrap());
    for slot in [&a, &b] {
        let repo = checkout(slot, &origin);
        fs::write(repo.join("log.txt"), slot.job()).unwrap();
        let status = slot
            .command("/bin/sh", &Outbound::default())
            .args([
                "-c",
                "echo $0 > \"$TMPDIR/same-name\"; mktemp \"$TMPDIR/made.XXXXXX\"",
                slot.job(),
            ])
            .output()
            .unwrap();
        let made = String::from_utf8(status.stdout).unwrap();
        assert!(Path::new(made.trim()).starts_with(slot.tmp()));
        let mode = |path: PathBuf| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        for folder in [slot.work(), slot.tmp(), slot.out()] {
            assert_eq!(mode(folder), 0o700);
        }
    }
    for slot in [&a, &b] {
        let read = |path: PathBuf| fs::read_to_string(path).unwrap().trim().to_owned();
        assert_eq!(read(slot.work().join("repo/log.txt")), slot.job());
        assert_eq!(read(slot.tmp().join("same-name")), slot.job());
    }
    let a_code = a.work().join("repo");
    assert!(matches!(a.finish_sent(&a_code).unwrap(), Finished::Removed));
    assert!(b.work().join("repo/log.txt").exists());
}

#[test]
fn the_limit_holds_under_a_rush_and_a_finished_slot_is_free_again() {
    let dir = tempfile::tempdir().unwrap();
    let slots = open(dir.path(), 3);
    let taken: Vec<_> = std::thread::scope(|scope| {
        let tries: Vec<_> = (0..16)
            .map(|n| {
                let slots = slots.clone();
                scope.spawn(move || slots.acquire(&format!("job{n}")))
            })
            .collect();
        tries.into_iter().map(|t| t.join().unwrap()).collect()
    });
    let (got, refused): (Vec<_>, Vec<_>) = taken.into_iter().partition(Result::is_ok);
    assert_eq!((got.len(), slots.active()), (3, 3));
    assert!(refused.iter().all(|r| matches!(r, Err(SlotError::Full))));
    let mut got: Vec<_> = got.into_iter().map(Result::unwrap).collect();
    let paths: std::collections::BTreeSet<_> = got.iter().map(Slot::work).collect();
    assert_eq!(paths.len(), 3);
    assert_eq!(got.pop().unwrap().finish().unwrap(), Finished::Removed);
    let again = slots.acquire("late").unwrap();
    drop(got);
    assert!(matches!(slots.acquire("late"), Err(SlotError::Taken)));
    drop(again);
    assert_eq!(slots.active(), 0);
    assert_eq!(entries(dir.path().join("active")), 0);
}

#[test]
fn finishing_ends_what_the_job_started_and_removes_only_its_place() {
    let dir = tempfile::tempdir().unwrap();
    let outside = dir.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("precious"), "intact").unwrap();
    let slots = open(&dir.path().join("slots"), 2);
    let neighbour = slots.acquire("neighbour").unwrap();
    let beside = detached(&neighbour);
    let slot = slots.acquire("job").unwrap();
    let path = slot.work();
    let started = detached(&slot);
    symlink(&outside, slot.work().join("link")).unwrap();
    // Module caches look like this.
    let cache = slot.tmp().join("cache/module");
    fs::create_dir_all(&cache).unwrap();
    fs::write(cache.join("file"), "x").unwrap();
    symlink(&outside, cache.join("link")).unwrap();
    fs::set_permissions(&cache, fs::Permissions::from_mode(0o555)).unwrap();
    assert_eq!(slot.finish().unwrap(), Finished::Removed);
    assert!(!path.exists() && !running(started));
    assert_eq!(fs::read(outside.join("precious")).unwrap(), b"intact");
    let mode = fs::metadata(&outside).unwrap().permissions().mode();
    assert_eq!(mode & 0o200, 0o200);
    assert!(running(beside) && neighbour.work().exists());
}

/// macOS hides the environment of its own programs, so what they do counts.
#[cfg(target_os = "macos")]
#[test]
fn system_programs_end_with_their_slot_and_a_visitor_stays() {
    let dir = tempfile::tempdir().unwrap();
    let slots = open(&dir.path().join("slots"), 1);
    let slot = slots.acquire("job").unwrap();
    // This one left the folder, but its parent still runs in it.
    let mut parent = slot
        .command("/bin/sh", &Outbound::default())
        .args([
            "-c",
            r#"(cd / && exec /bin/sleep 300) & echo $! > "$TMPDIR/away"; wait"#,
        ])
        .spawn()
        .unwrap();
    // Someone else's shell, whose own parent lives elsewhere.
    let mut visitor = Command::new("/bin/sh")
        .args([
            "-c",
            r#"(cd "$0" && exec /bin/sleep 300) & echo $! > visitor; wait"#,
        ])
        .arg(slot.work())
        .current_dir(dir.path())
        .spawn()
        .unwrap();
    let pid = |path: PathBuf| -> u32 {
        for _ in 0..500 {
            if let Some(pid) = fs::read_to_string(&path)
                .ok()
                .and_then(|text| text.trim().parse().ok())
            {
                return pid;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("the program did not start");
    };
    let away = pid(slot.tmp().join("away"));
    let guest = pid(dir.path().join("visitor"));
    // Let both change their folder first.
    std::thread::sleep(Duration::from_millis(300));
    let finished = slot.finish();
    let stayed = running(guest) && visitor.try_wait().unwrap().is_none();
    let _ = Command::new("kill").arg(guest.to_string()).status();
    visitor.wait().unwrap();
    parent.wait().unwrap();
    assert_eq!(finished.unwrap(), Finished::Removed);
    assert!(!running(away));
    assert!(stayed);
}

#[test]
fn unsent_git_work_is_kept_until_someone_discards_it() {
    let dir = tempfile::tempdir().unwrap();
    let origin = origin(dir.path());
    let slots = open(&dir.path().join("slots"), 1);
    let commit = |repo: &Path| {
        fs::write(repo.join("log.txt"), "two\n").unwrap();
        git(repo, &["commit", "--quiet", "--all", "-m", "Two"]);
    };
    type Change<'a> = &'a dyn Fn(&Path);
    let cases: [(Change, Option<&str>); 12] = [
        (&|_| (), None),
        // Git was told not to look at the file again.
        (
            &|repo| {
                git(repo, &["update-index", "--skip-worktree", "log.txt"]);
                git(repo, &["update-index", "--assume-unchanged", "log.txt"]);
            },
            None,
        ),
        (
            &|repo| {
                git(repo, &["update-index", "--skip-worktree", "log.txt"]);
                fs::write(repo.join("log.txt"), "mine\n").unwrap();
            },
            Some("uncommitted changes"),
        ),
        (
            &|repo| {
                git(repo, &["update-index", "--assume-unchanged", "log.txt"]);
                fs::write(repo.join("log.txt"), "mine\n").unwrap();
            },
            Some("uncommitted changes"),
        ),
        (
            &|repo| fs::write(repo.join("new.txt"), "x").unwrap(),
            Some("uncommitted changes"),
        ),
        (&commit, Some("commits that were not pushed")),
        (
            &|repo| {
                git(repo, &["switch", "--quiet", "-c", "side"]);
                commit(repo);
                git(repo, &["switch", "--quiet", "main"]);
            },
            Some("commits that were not pushed"),
        ),
        (
            &|repo| {
                fs::write(repo.join("log.txt"), "two\n").unwrap();
                git(repo, &["stash", "--quiet"]);
            },
            Some("a stash"),
        ),
        (
            &|repo| {
                git(repo, &["switch", "--quiet", "-c", "done"]);
                commit(repo);
                git(repo, &["push", "--quiet", "origin", "done"]);
            },
            None,
        ),
        (
            &|repo| {
                git(repo, &["switch", "--quiet", "--detach"]);
                fs::write(repo.join("try.txt"), "x").unwrap();
                git(repo, &["add", "--all"]);
                git(repo, &["commit", "--quiet", "-m", "Try"]);
                git(repo, &["tag", "try"]);
                git(repo, &["switch", "--quiet", "main"]);
            },
            Some("commits that were not pushed"),
        ),
        // A release that the server has on no branch. It was only looked at.
        (
            &|repo| {
                git(repo, &["switch", "--quiet", "--detach", "release"]);
                git(repo, &["switch", "--quiet", "main"]);
            },
            None,
        ),
        // A repository deep inside a folder that the outer one ignores.
        (
            &|repo| {
                fs::write(repo.join(".git/info/exclude"), "/deps/\n").unwrap();
                fs::create_dir_all(repo.join("deps/src")).unwrap();
                git(repo, &["clone", "--quiet", ".", "deps/src/app"]);
                commit(&repo.join("deps/src/app"));
            },
            Some("commits that were not pushed"),
        ),
    ];
    let release = dir.path().join("release");
    git(dir.path(), &["clone", "--quiet", "origin.git", "release"]);
    git(&release, &["switch", "--quiet", "--detach"]);
    git(
        &release,
        &["commit", "--quiet", "--allow-empty", "-m", "Release"],
    );
    git(&release, &["tag", "release"]);
    git(&release, &["push", "--quiet", "origin", "release"]);
    for (n, (change, expected)) in cases.into_iter().enumerate() {
        let slot = slots.acquire(&format!("job{n}")).unwrap();
        let repo = checkout(&slot, &origin);
        change(&repo);
        match (slot.finish().unwrap(), expected) {
            (Finished::Removed, None) => {}
            (Finished::Kept { path, why }, Some(reason)) => {
                assert_eq!(why, Keep::Unsent(reason.into()));
                assert!(path.join("work/repo/log.txt").exists());
            }
            other => panic!("job{n}: {other:?}"),
        }
    }
    let kept = slots.kept().unwrap();
    assert_eq!(kept.len(), 8);
    assert_eq!(slots.active(), 0, "kept work takes no slot");
    for left in &kept {
        assert!(slots.discard(left).unwrap());
        assert!(!slots.discard(left).unwrap());
    }
    assert_eq!(slots.kept().unwrap(), []);
}

/// A submodule and a linked worktree both have a `.git` file. Only the
/// repository of the second can live outside the slot.
#[test]
fn a_git_file_counts_as_kept_elsewhere_only_when_its_repository_is() {
    let dir = tempfile::tempdir().unwrap();
    let origin = origin(dir.path());
    let library = dir.path().join("library.git");
    git(
        dir.path(),
        &["clone", "--quiet", "--bare", "seed", "library.git"],
    );
    let slots = open(&dir.path().join("slots"), 1);
    let commit = |repo: &Path| {
        fs::write(repo.join("log.txt"), "two\n").unwrap();
        git(repo, &["commit", "--quiet", "--all", "-m", "Two"]);
    };
    let unsent = Keep::Unsent("commits that were not pushed".into());

    // The parent is pushed in both. Its record of the submodule holds no commit.
    for pushed in [false, true] {
        let slot = slots.acquire("submodule").unwrap();
        let repo = checkout(&slot, &origin);
        let branch = format!("with-{pushed}");
        let library = library.to_str().unwrap();
        let add = ["submodule", "--quiet", "add", library, "lib"];
        git(
            &repo,
            &[&["-c", "protocol.file.allow=always"], &add[..]].concat(),
        );
        let lib = repo.join("lib");
        git(&lib, &["switch", "--quiet", "-c", &branch]);
        commit(&lib);
        if pushed {
            git(&lib, &["push", "--quiet", "origin", &branch]);
        }
        git(&repo, &["switch", "--quiet", "-c", &branch]);
        git(&repo, &["add", "--all"]);
        git(&repo, &["commit", "--quiet", "-m", "Use the library"]);
        git(&repo, &["push", "--quiet", "origin", &branch]);
        match slot.finish().unwrap() {
            Finished::Removed => assert!(pushed),
            Finished::Kept { why, .. } => assert!(!pushed && why == unsent, "{why:?}"),
        }
    }

    // A worktree of a repository outside the slot, and of one inside it.
    for outside in [true, false] {
        let slot = slots.acquire("worktree").unwrap();
        let home = if outside {
            dir.path().join("seed")
        } else {
            let bare = slot.work().join("home.git");
            let args = ["clone", "--quiet", "--bare", origin.to_str().unwrap()];
            git(
                &slot.work(),
                &[&args[..], &[bare.to_str().unwrap()]].concat(),
            );
            bare
        };
        let tree = slot.work().join("tree");
        let tree_path = tree.to_str().unwrap();
        git(
            &home,
            &["worktree", "add", "--quiet", "-b", "side", tree_path],
        );
        commit(&tree);
        match slot.finish().unwrap() {
            Finished::Removed => assert!(outside),
            Finished::Kept { why, .. } => assert!(!outside && why == unsent, "{why:?}"),
        }
    }
}

/// Commits can be in a repository that has no files beside it.
#[test]
fn repositories_without_a_checkout_are_looked_at_too() {
    let dir = tempfile::tempdir().unwrap();
    let origin = origin(dir.path());
    let slots = open(&dir.path().join("slots"), 1);
    let commit = |repo: &Path| {
        git(
            repo,
            &["commit", "--quiet", "--allow-empty", "-m", "Only here"],
        );
    };
    let bare = |repo: &Path, name: &str| {
        let args = ["init", "--quiet", "--bare", "--initial-branch=main", name];
        git(repo, &args);
    };
    let submodule = |repo: &Path| {
        let args = ["-c", "protocol.file.allow=always", "submodule", "--quiet"];
        let url = origin.to_str().unwrap();
        git(repo, &[&args[..], &["add", url, "lib"]].concat());
        git(repo, &["switch", "--quiet", "-c", "with-lib"]);
        git(repo, &["commit", "--quiet", "--all", "-m", "Library"]);
        git(repo, &["push", "--quiet", "--force", "origin", "with-lib"]);
    };
    type Change<'a> = &'a dyn Fn(&Path);
    let cases: [(&str, Change, bool); 8] = [
        ("empty", &|repo| bare(repo, "../store.git"), false),
        (
            "a branch beside a HEAD without a commit",
            &|repo| {
                bare(repo, "../store.git");
                git(repo, &["push", "--quiet", "../store.git", "HEAD:side"]);
            },
            true,
        ),
        (
            "only a tag",
            &|repo| {
                bare(repo, "../store.git");
                git(
                    repo,
                    &["push", "--quiet", "../store.git", "HEAD:refs/tags/a"],
                );
            },
            true,
        ),
        (
            "fetched as remote branches",
            &|repo| {
                bare(repo, "../store.git");
                let store = repo.join("../store.git");
                let all = "refs/heads/*:refs/remotes/origin/*";
                git(&store, &["fetch", "--quiet", origin.to_str().unwrap(), all]);
            },
            false,
        ),
        (
            "test data of the checkout",
            &|repo| {
                bare(repo, "data.git");
                git(repo, &["push", "--quiet", "./data.git", "HEAD:side"]);
                fs::write(repo.join("data.git/refs/keep"), "").unwrap();
                git(repo, &["switch", "--quiet", "-c", "data"]);
                git(repo, &["add", "--all", "--force"]);
                git(repo, &["commit", "--quiet", "-m", "Data"]);
                git(repo, &["push", "--quiet", "origin", "data"]);
            },
            false,
        ),
        (
            "a branch beside an orphan",
            &|repo| {
                git(repo, &["switch", "--quiet", "-c", "side"]);
                commit(repo);
                git(repo, &["switch", "--quiet", "--orphan", "fresh"]);
            },
            true,
        ),
        (
            "a submodule that is put away",
            &|repo| {
                submodule(repo);
                git(repo, &["submodule", "--quiet", "deinit", "--all"]);
            },
            false,
        ),
        (
            "a submodule that is put away with a commit",
            &|repo| {
                submodule(repo);
                git(&repo.join("lib"), &["switch", "--quiet", "-c", "side"]);
                commit(&repo.join("lib"));
                git(&repo.join("lib"), &["switch", "--quiet", "main"]);
                git(repo, &["submodule", "--quiet", "deinit", "--all"]);
            },
            true,
        ),
    ];
    for (name, change, kept) in cases {
        let slot = slots.acquire("store").unwrap();
        change(&checkout(&slot, &origin));
        match slot.finish().unwrap() {
            Finished::Removed => assert!(!kept, "{name}"),
            Finished::Kept { why, .. } => {
                let unsent = Keep::Unsent("commits that were not pushed".into());
                assert!(kept && why == unsent, "{name}: {why:?}");
            }
        }
    }
}

#[test]
fn results_and_marked_slots_stay_and_delivered_code_does_not() {
    let dir = tempfile::tempdir().unwrap();
    let slots = open(dir.path(), 2);
    let slot = slots.acquire("build").unwrap();
    fs::write(slot.work().join("scratch"), "x").unwrap();
    fs::write(slot.out().join("app.tar"), "bytes").unwrap();
    let Finished::Kept { path, why } = slot.finish().unwrap() else {
        panic!("the result is gone");
    };
    assert_eq!(why, Keep::Results);
    assert_eq!(fs::read(path.join("out/app.tar")).unwrap(), b"bytes");
    assert!(!path.join("work").exists() && !path.join("tmp").exists());

    let slot = slots.acquire("odd").unwrap();
    slot.retain("the crash is being studied").unwrap();
    assert!(matches!(slot.finish().unwrap(), Finished::Kept { .. }));

    let slot = slots.acquire("sent").unwrap();
    git(&slot.work(), &["init", "--quiet"]);
    fs::write(slot.work().join("new"), "in the parcel").unwrap();
    let code = slot.work();
    assert_eq!(slot.finish_sent(&code).unwrap(), Finished::Removed);

    let reasons: Vec<_> = slots.kept().unwrap();
    let mut jobs: Vec<_> = reasons.iter().map(|k| k.job.as_str()).collect();
    jobs.sort_unstable();
    assert_eq!(jobs, ["build", "odd"]);
}

/// Runs in a process of its own and dies without cleaning up.
#[test]
fn a_worker_that_crashes() {
    let Some(root) = std::env::var_os("SLOTS_CRASH") else {
        return;
    };
    let slots = open(Path::new(&root), 4);
    let plain = slots.acquire("plain").unwrap();
    let started = detached(&plain);
    let marked = slots.acquire("marked").unwrap();
    marked.retain("spool").unwrap();
    let edited = slots.acquire("edited").unwrap();
    git(&edited.work(), &["init", "--quiet"]);
    fs::write(edited.work().join("draft"), "half").unwrap();
    println!("slot:{started}:");
    std::process::abort();
}

#[test]
fn the_next_start_clears_what_a_crashed_worker_left_and_nothing_else() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("slots");
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "a_worker_that_crashes", "--nocapture"])
        .env("SLOTS_CRASH", &root)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    let started: u32 = text
        .split("slot:")
        .nth(1)
        .and_then(|rest| rest.split(':').next()?.parse().ok())
        .unwrap_or_else(|| panic!("{output:?}"));
    assert!(running(started), "the program outlived its worker");

    // None of these is a slot, whatever it looks like.
    let outside = dir.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("precious"), "intact").unwrap();
    symlink(&outside, root.join("active").join("a".repeat(32))).unwrap();
    symlink(&outside, root.join("trash").join("b".repeat(32))).unwrap();
    fs::create_dir(root.join("active/notes")).unwrap();
    // A removal the crash cut short.
    fs::create_dir_all(root.join("trash").join("c".repeat(32)).join("work")).unwrap();

    let (slots, mut left) = Slots::open(&root, 4).unwrap();
    left.sort_by(|a, b| a.job.cmp(&b.job));
    let jobs: Vec<_> = left.iter().map(|l| l.job.as_str()).collect();
    assert_eq!(jobs, ["edited", "marked", "plain"]);
    let why = |n: usize| match left[n].result.as_ref().unwrap() {
        Finished::Kept { why, .. } => Some(why.clone()),
        Finished::Removed => None,
    };
    assert_eq!(why(0), Some(Keep::Unsent("uncommitted changes".into())));
    assert_eq!(why(1), Some(Keep::Asked("spool".into())));
    assert_eq!(why(2), None);
    assert!(!running(started));
    assert_eq!(slots.active(), 0);
    assert_eq!(fs::read(outside.join("precious")).unwrap(), b"intact");
    assert!(root.join("active/notes").exists());
    assert_eq!(entries(root.join("trash")), 1, "only the foreign link");
    assert!(slots.reclaim().unwrap().is_empty());
}

#[test]
fn one_folder_serves_one_worker() {
    let dir = tempfile::tempdir().unwrap();
    let slots = open(dir.path(), 1);
    assert!(matches!(Slots::open(dir.path(), 1), Err(SlotError::InUse)));
    drop(slots);
    open(dir.path(), 1);
}

/// Any tool of any session may run.
struct Allow;
impl Rules for Allow {
    fn may(&self, _: &SessionKey, _: &Call, _: bool) -> Option<bool> {
        Some(true)
    }
}

/// A worker that only writes down how it was started.
fn worker(dir: &Path) -> PathBuf {
    let path = dir.join("worker");
    let text = format!(
        r#"#!/bin/sh
if [ "$1" = --outbound ]; then
    gate="$2"
    shift 2
    [ $# = 0 ] && exit 0
    GATE="$gate" exec "$@"
fi
/usr/bin/env > '{}'
printf '%s\n' '{}' >&2
"#,
        dir.join("started").display(),
        std::str::from_utf8(WORKER_HELLO).unwrap().trim()
    );
    // Another program writes it, so that no test running beside this one can
    // hold it open while it starts.
    let status = Command::new("/bin/sh")
        .args(["-c", r#"printf %s "$1" > "$0" && chmod 700 "$0""#])
        .arg(&path)
        .arg(text)
        .status();
    assert!(status.unwrap().success());
    path
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_in_a_slot_starts_its_tools_there_and_behind_its_gate() {
    let dir = tempfile::tempdir().unwrap();
    let slots = open(&dir.path().join("slots"), 1);
    let slot = slots.acquire("survey").unwrap();
    let worker = worker(dir.path());
    let journals = dir.path().join("journals");
    let key = SessionKey {
        owner: Owner::new("harbor", "keeper", "captain").unwrap(),
        name: "watch".into(),
    };
    let gate = Gate::new(Box::new(Allow));
    let store = Sessions::at(&journals).create(&key).unwrap();
    let mut session = Session::open(key.clone(), RunId(1), &gate, store)
        .await
        .unwrap();
    let policies = [OutboundPolicy::Unrestricted, OutboundPolicy::DenyAll];
    for (index, policy) in policies.into_iter().enumerate() {
        let outbound = Arc::new(Outbound::open(&policy, worker.clone()).unwrap());
        let hands = slot_hands(key.clone(), &slot, &journals, &worker, outbound).unwrap();
        let call = Call {
            act: Act {
                id: index as u64,
                rev: 1,
                kind: Kind::Outward,
            },
            tool: "shell".into(),
            args: r#"{"command":"true"}"#.into(),
        };
        let Decision::Allowed(token) = gate.decide(&key, session.run(), call, None) else {
            panic!("refused");
        };
        let begun = session.begin(vec![token]).await.unwrap().pop().unwrap();
        // The worker does nothing with the request, so only its start counts.
        if let Ok((_, mut running)) = session.launch(&*hands, begun).await {
            running.finish().await;
        }
        let started = fs::read_to_string(dir.path().join("started")).unwrap();
        for (name, value) in slot.environment() {
            let line = format!("{name}={}", value.to_str().unwrap());
            assert!(started.lines().any(|had| had == line), "{line}\n{started}");
        }
        let gated = started.lines().any(|line| line == "GATE=none");
        assert_eq!(gated, policy.restricts());
        fs::remove_file(dir.path().join("started")).unwrap();
    }
}

#[test]
fn a_sent_checkout_keeps_what_did_not_travel() {
    let dir = tempfile::tempdir().unwrap();
    let origin = origin(dir.path());
    let slots = open(&dir.path().join("slots"), 1);
    let change = |repo: &Path| fs::write(repo.join("log.txt"), "two\n").unwrap();
    type Change<'a> = &'a dyn Fn(&Path);
    let cases: [(Change, Option<&str>); 4] = [
        (&|_| (), None),
        (
            &|repo| {
                change(repo);
                git(repo, &["stash", "--quiet"]);
            },
            Some("a stash"),
        ),
        (
            &|repo| {
                git(repo, &["switch", "--quiet", "-c", "side"]);
                change(repo);
                git(repo, &["commit", "--quiet", "--all", "-m", "Side"]);
                git(repo, &["switch", "--quiet", "main"]);
            },
            Some("commits that were not pushed"),
        ),
        (
            &|repo| git(repo, &["clone", "--quiet", ".", "../other"]),
            None,
        ),
    ];
    for (n, (left, expected)) in cases.into_iter().enumerate() {
        let slot = slots.acquire(&format!("job{n}")).unwrap();
        let repo = checkout(&slot, &origin);
        left(&repo);
        // The commit and the files that travelled.
        fs::write(repo.join("new.txt"), "x").unwrap();
        git(&repo, &["add", "--all"]);
        git(&repo, &["commit", "--quiet", "-m", "New"]);
        fs::write(repo.join("new.txt"), "y").unwrap();
        match (slot.finish_sent(&repo).unwrap(), expected) {
            (Finished::Removed, None) => {}
            (Finished::Kept { why, .. }, Some(reason)) => {
                assert_eq!(why, Keep::Unsent(reason.into()));
            }
            other => panic!("job{n}: {other:?}"),
        }
    }
}
