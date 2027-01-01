// SPDX-License-Identifier: AGPL-3.0-only
//! A checkout and a real bare repository stay in step, and work is merged only
//! on the checks of its own commit.
#![cfg(unix)]
use psys_git_sync::checkout::*;
use psys_git_sync::landing::*;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant};

fn git(folder: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(folder)
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "{args:?} {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().into()
}

struct Yard {
    dir: tempfile::TempDir,
}

impl Yard {
    /// A bare repository with one commit on `main`.
    fn new() -> Self {
        let yard = Self {
            dir: tempfile::tempdir().unwrap(),
        };
        let bare = ["init", "--quiet", "--bare", "--initial-branch=main"];
        git(yard.dir.path(), &[&bare[..], &["origin.git"]].concat());
        let seed = yard.clone_as("seed");
        commit(&seed, "log.txt", "one\n");
        git(&seed, &["push", "--quiet", "origin", "HEAD:main"]);
        yard
    }

    fn clone_as(&self, name: &str) -> PathBuf {
        git(self.dir.path(), &["clone", "--quiet", "origin.git", name]);
        let folder = self.dir.path().join(name);
        git(&folder, &["config", "user.name", "Keeper"]);
        git(&folder, &["config", "user.email", "keeper@localhost"]);
        folder
    }

    fn origin(&self) -> PathBuf {
        self.dir.path().join("origin.git")
    }

    /// The server refuses every push through its hook.
    fn hook(&self, script: &str) {
        self.hook_at("pre-receive", script);
    }

    /// Each push arrives, someone adds a commit on top and the answer is lost.
    fn lose_answers(&self) {
        let script = r#"[ "$1" = committed ] && [ -z "$NESTED" ] || exit 0
read -r _ new name
export NESTED=1 GIT_AUTHOR_NAME=x GIT_AUTHOR_EMAIL=x@localhost
export GIT_COMMITTER_NAME=x GIT_COMMITTER_EMAIL=x@localhost
git update-ref "$name" "$(git commit-tree "$new^{tree}" -p "$new" -m Next)"
kill -9 "$PPID""#;
        self.hook_at("reference-transaction", script);
    }

    fn hook_at(&self, name: &str, script: &str) {
        use std::os::unix::fs::PermissionsExt;
        let hook = self.origin().join("hooks").join(name);
        fs::create_dir_all(hook.parent().unwrap()).unwrap();
        fs::write(&hook, format!("#!/bin/sh\n{script}\n")).unwrap();
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o700)).unwrap();
    }
}

fn commit(folder: &Path, file: &str, text: &str) -> String {
    fs::write(folder.join(file), text).unwrap();
    git(folder, &["add", "--all"]);
    git(folder, &["commit", "--quiet", "-m", "Change"]);
    git(folder, &["rev-parse", "HEAD"])
}

fn open(folder: &Path) -> Checkout {
    Checkout::open(folder, "origin").unwrap()
}

#[test]
fn a_working_copy_hook_only_runs_on_the_persons_own_push() {
    use std::os::unix::fs::PermissionsExt;
    let yard = Yard::new();
    let ours = yard.clone_as("ours");
    let hook = ours.join(".git/hooks/pre-push");
    fs::create_dir_all(hook.parent().unwrap()).unwrap();
    fs::write(&hook, "#!/bin/sh\ntouch ran-locally\n").unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o700)).unwrap();
    open(&ours).push("internal", None).unwrap();
    assert!(!ours.join("ran-locally").exists());
    git(&ours, &["push", "origin", "HEAD:manual"]);
    assert!(ours.join("ran-locally").exists());
}

#[test]
fn a_branch_is_fetched_rebased_and_pushed() {
    let yard = Yard::new();
    let (ours, theirs) = (yard.clone_as("ours"), yard.clone_as("theirs"));
    git(&ours, &["switch", "--quiet", "-c", "feat/tide"]);
    commit(&ours, "tide.txt", "high\n");
    let moved = commit(&theirs, "log.txt", "two\n");
    git(&theirs, &["push", "--quiet", "origin", "HEAD:main"]);

    let checkout = open(&ours);
    assert_eq!(checkout.fetch("main").unwrap(), moved);
    let apart = |ahead, behind| Standing { ahead, behind };
    assert_eq!(checkout.standing("main").unwrap(), apart(1, 1));
    assert_eq!(checkout.conflicts("main").unwrap(), Vec::<String>::new());
    let head = checkout.rebase("main").unwrap();
    assert_eq!(checkout.standing("main").unwrap(), apart(1, 0));

    let pushed = checkout.push("feat/tide", None).unwrap();
    assert_eq!((pushed.commit.as_str(), pushed.before), (&*head, None));
    let there = checkout.remote_head("feat/tide").unwrap();
    assert_eq!(there.as_deref(), Some(&*head));
    // The name on the server is matched whole.
    assert_eq!(checkout.remote_head("tide").unwrap(), None);

    // After a rebase the branch is replaced, because we name what is there.
    git(&ours, &["commit", "--quiet", "--amend", "-m", "Better"]);
    let again = checkout.push("feat/tide", Some(&head)).unwrap();
    assert_eq!(again.before.as_deref(), Some(&*head));
}

#[test]
fn a_conflict_is_named_and_the_checkout_is_as_before() {
    let yard = Yard::new();
    let (ours, theirs) = (yard.clone_as("ours"), yard.clone_as("theirs"));
    let mine = commit(&ours, "log.txt", "ours\n");
    commit(&theirs, "log.txt", "theirs\n");
    git(&theirs, &["push", "--quiet", "origin", "HEAD:main"]);
    fs::write(ours.join("notes"), "untracked").unwrap();
    let checkout = open(&ours);
    checkout.fetch("main").unwrap();
    assert_eq!(checkout.conflicts("main").unwrap(), ["log.txt"]);
    for change in [Checkout::rebase, Checkout::merge] {
        let error = change(&checkout, "main").unwrap_err();
        assert!(matches!(&error, SyncError::Conflict(f) if f == &["log.txt"]));
        assert_eq!(checkout.head().unwrap(), mine);
        assert_eq!(git(&ours, &["status", "--porcelain"]), "?? notes");
        assert_eq!(git(&ours, &["branch", "--show-current"]), "main");
    }
    fs::write(ours.join("log.txt"), "half").unwrap();
    assert!(matches!(checkout.rebase("main"), Err(SyncError::Dirty)));
    assert_eq!(fs::read(ours.join("log.txt")).unwrap(), b"half");
}

#[test]
fn a_merge_is_committed_whatever_the_branch_prefers() {
    for options in ["--no-commit", "--no-commit --no-ff", "--squash"] {
        let yard = Yard::new();
        let (ours, theirs) = (yard.clone_as("ours"), yard.clone_as("theirs"));
        let mine = commit(&ours, "a.txt", "a");
        let other = commit(&theirs, "b.txt", "b");
        git(&theirs, &["push", "--quiet", "origin", "HEAD:main"]);
        git(&ours, &["config", "branch.main.mergeOptions", options]);
        let checkout = open(&ours);
        checkout.fetch("main").unwrap();
        let merged = checkout.merge("main").unwrap();
        assert_eq!(git(&ours, &["rev-parse", "HEAD"]), merged);
        let parents = git(&ours, &["log", "-1", "--format=%P"]);
        assert_eq!(parents, format!("{mine} {other}"), "{options}");
        assert_eq!(git(&ours, &["status", "--porcelain"]), "");
    }
}

#[test]
fn a_rebase_that_someone_paused_is_left_alone() {
    let yard = Yard::new();
    let ours = yard.clone_as("ours");
    let checkout = open(&ours);
    checkout.fetch("main").unwrap();
    commit(&ours, "a.txt", "a");
    // Stops with a clean tree in the middle.
    let paused = Command::new("git")
        .current_dir(&ours)
        .args(["rebase", "--quiet", "--exec", "false", "HEAD^"])
        .output()
        .unwrap();
    assert!(!paused.status.success());
    git(
        &ours,
        &["commit", "--quiet", "--allow-empty", "-m", "Amended"],
    );
    let head = git(&ours, &["rev-parse", "HEAD"]);
    assert!(matches!(checkout.rebase("main"), Err(SyncError::UnderWay)));
    assert!(matches!(checkout.merge("main"), Err(SyncError::UnderWay)));
    assert_eq!(git(&ours, &["rev-parse", "HEAD"]), head);
    assert!(ours.join(".git/rebase-merge").exists());
}

#[test]
fn a_push_never_replaces_what_it_did_not_expect() {
    let yard = Yard::new();
    let (ours, theirs) = (yard.clone_as("ours"), yard.clone_as("theirs"));
    let checkout = open(&ours);
    let old = checkout.fetch("main").unwrap();
    commit(&ours, "a.txt", "a");
    let newer = commit(&theirs, "b.txt", "b");
    git(&theirs, &["push", "--quiet", "origin", "HEAD:main"]);
    for expected in [Some(&*old), None] {
        match checkout.push("main", expected) {
            Err(PushError::Moved { found }) => assert_eq!(found.as_deref(), Some(&*newer)),
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(git(&yard.origin(), &["rev-parse", "main"]), newer);
    // Pushing what is already there is a success, so a repeat is harmless.
    let theirs = open(&theirs);
    assert_eq!(theirs.push("main", Some(&old)).unwrap().commit, newer);
}

#[test]
fn settings_cannot_widen_a_push_or_a_rebase() {
    let yard = Yard::new();
    let (ours, theirs) = (yard.clone_as("ours"), yard.clone_as("theirs"));
    for (name, value) in [
        ("push.followTags", "true"),
        ("push.recurseSubmodules", "on-demand"),
        ("rebase.updateRefs", "true"),
    ] {
        git(&ours, &["config", name, value]);
    }
    let checkout = open(&ours);
    let old = checkout.fetch("main").unwrap();
    let first = commit(&ours, "a.txt", "a");
    git(&ours, &["branch", "other"]);
    git(&ours, &["tag", "--annotate", "-m", "Mine", "v1"]);
    commit(&ours, "b.txt", "b");
    commit(&theirs, "c.txt", "c");
    git(&theirs, &["push", "--quiet", "origin", "HEAD:main"]);
    let moved = checkout.push("main", Some(&old));
    assert!(matches!(moved, Err(PushError::Moved { .. })), "{moved:?}");
    let newest = checkout.fetch("main").unwrap();
    checkout.rebase("main").unwrap();
    assert_eq!(git(&ours, &["rev-parse", "other"]), first);
    checkout.push("main", Some(&newest)).unwrap();
    assert_eq!(git(&yard.origin(), &["tag"]), "");
}

#[test]
fn a_failed_push_says_whether_anything_changed() {
    let yard = Yard::new();
    let ours = yard.clone_as("ours");
    let checkout = open(&ours);
    let old = checkout.fetch("main").unwrap();
    commit(&ours, "a.txt", "a");
    yard.hook("echo 'the branch is protected' >&2; exit 1");
    match checkout.push("main", Some(&old)) {
        Err(PushError::Refused(why)) => assert!(why.contains("protected"), "{why}"),
        other => panic!("{other:?}"),
    }
    fs::rename(yard.origin(), yard.dir.path().join("away")).unwrap();
    assert!(matches!(
        checkout.push("main", Some(&old)),
        Err(PushError::Unknown(_))
    ));
}

#[tokio::test]
async fn an_answer_lost_before_someone_else_pushed_is_not_a_refusal() {
    let yard = Yard::new();
    let ours = yard.clone_as("ours");
    let checkout = open(&ours);
    let old = checkout.fetch("main").unwrap();
    git(&ours, &["switch", "--quiet", "-c", "feat"]);
    let head = commit(&ours, "a.txt", "a");
    checkout.push("feat", None).unwrap();
    yard.lose_answers();
    let host = Branches {
        checkout,
        base: "main".into(),
        runs: |_: &str| Vec::new(),
    };
    // The merge is there, below the commit of someone else.
    let landed = land(&host, "feat", &head, &Required::Nothing)
        .await
        .unwrap();
    let main = |name: &str| git(&yard.origin(), &["rev-parse", name]);
    assert_eq!(landed.merge_commit, main("main^"));
    assert_eq!(main("main^^1"), old);

    commit(&ours, "b.txt", "b");
    let lost = host.checkout.push("feat", Some(&head));
    assert!(matches!(lost, Err(PushError::Unknown(_))), "{lost:?}");
}

#[test]
fn a_server_that_hangs_is_given_up_in_time() {
    let yard = Yard::new();
    let ours = yard.clone_as("ours");
    let old = open(&ours).fetch("main").unwrap();
    commit(&ours, "a.txt", "a");
    yard.hook("exec sleep 60");
    let checkout = open(&ours).with_limit(Duration::from_secs(3));
    let start = Instant::now();
    match checkout.push("main", Some(&old)) {
        // The server may still be working on it.
        Err(PushError::Unknown(why)) => assert!(why.contains("in time"), "{why}"),
        other => panic!("{other:?}"),
    }
    assert!(start.elapsed() < Duration::from_secs(20));
}

#[test]
fn names_cannot_become_options() {
    let yard = Yard::new();
    let ours = yard.clone_as("ours");
    let checkout = open(&ours);
    for name in ["--all", "", "a..b", "a b", "x.lock", "a:b"] {
        assert!(
            matches!(checkout.fetch(name), Err(SyncError::Name(_))),
            "{name}"
        );
    }
    assert!(Checkout::open(&ours, "--upload-pack=x").is_err());
    assert!(Checkout::open(&ours, "nowhere").is_err());
}

fn run(name: &str, commit: &str, order: u64, state: CheckState) -> CheckRun {
    CheckRun {
        name: name.into(),
        source: "ci".into(),
        commit: commit.into(),
        order,
        state,
    }
}

fn set(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|name| (*name).into()).collect()
}

#[test]
fn only_the_newest_run_on_the_very_commit_counts() {
    use CheckState::*;
    let named = Required::Named(set(&["test", "lint"]));
    let judge = |required: &Required, runs: &[CheckRun]| evaluate("new", required, runs);
    let old = [run("test", "old", 9, Passed), run("lint", "old", 8, Failed)];
    let stale = judge(&named, &old);
    assert_eq!(stale.verdict, Verdict::Pending(set(&["lint", "test"])));
    assert_eq!(stale.stale, set(&["lint", "test"]));

    let mut runs = old.to_vec();
    runs.extend([
        run("test", "new", 1, Passed),
        run("lint", "new", 2, Pending),
    ]);
    let waits = judge(&named, &runs);
    assert_eq!(waits.verdict, Verdict::Pending(set(&["lint"])));
    assert_eq!(waits.stale, set(&[]));
    runs.push(run("lint", "new", 5, Passed));
    assert_eq!(judge(&named, &runs).verdict, Verdict::Passed);
    // A run listed late but started earlier does not win.
    runs.push(run("lint", "new", 4, Failed));
    assert_eq!(judge(&named, &runs).verdict, Verdict::Passed);
    runs.push(run("test", "new", 6, Failed));
    assert_eq!(
        judge(&named, &runs).verdict,
        Verdict::Failed(set(&["test"]))
    );

    // An optional check counts only if everything does.
    let extra = [
        run("test", "new", 1, Passed),
        run("lint", "new", 1, Passed),
        run("docs", "new", 1, Failed),
    ];
    assert_eq!(judge(&named, &extra).verdict, Verdict::Passed);
    let all = judge(&Required::Everything, &extra).verdict;
    assert_eq!(all, Verdict::Failed(set(&["docs"])));
    let none = judge(&Required::Everything, &[]).verdict;
    assert_eq!(none, Verdict::Pending(set(&["any check"])));
    assert_eq!(judge(&Required::Nothing, &extra).verdict, Verdict::Passed);

    // Another service with the same name has to pass as well.
    let mut twin = run("test", "new", 9, Failed);
    twin.source = "other".into();
    let both = [run("test", "new", 1, Passed), twin];
    let required = Required::Named(set(&["test"]));
    assert_eq!(
        judge(&required, &both).verdict,
        Verdict::Failed(set(&["test"]))
    );
}

#[tokio::test]
async fn finished_work_is_merged_once_with_a_merge_commit() {
    let yard = Yard::new();
    let (ours, theirs) = (yard.clone_as("ours"), yard.clone_as("theirs"));
    git(&ours, &["switch", "--quiet", "-c", "feat"]);
    let first = commit(&ours, "tide.txt", "high\n");
    open(&ours).push("feat", None).unwrap();
    commit(&theirs, "log.txt", "two\n");
    git(&theirs, &["push", "--quiet", "origin", "HEAD:main"]);

    let runs = Mutex::new(vec![run("test", &first, 1, CheckState::Passed)]);
    let host = Branches {
        checkout: open(&ours),
        base: "main".into(),
        runs: |_: &str| runs.lock().unwrap().clone(),
    };
    let required = Required::Named(set(&["test"]));
    let main = || git(&yard.origin(), &["rev-parse", "main"]);
    let before = main();

    let second = commit(&ours, "tide.txt", "low\n");
    open(&ours).push("feat", Some(&first)).unwrap();
    match land(&host, "feat", &first, &required).await {
        Err(NotLanded::Moved { now }) => assert_eq!(now, second),
        other => panic!("{other:?}"),
    }
    // The success of the older commit is not used.
    let waits = land(&host, "feat", &second, &required).await;
    assert!(matches!(waits, Err(NotLanded::Pending(_))), "{waits:?}");
    runs.lock()
        .unwrap()
        .push(run("test", &second, 2, CheckState::Failed));
    let failed = land(&host, "feat", &second, &required).await;
    assert!(matches!(failed, Err(NotLanded::Failed(_))), "{failed:?}");
    assert_eq!(main(), before);

    runs.lock()
        .unwrap()
        .push(run("test", &second, 3, CheckState::Passed));
    let landed = land(&host, "feat", &second, &required).await.unwrap();
    assert_eq!(
        (main(), landed.already),
        (landed.merge_commit.clone(), false)
    );
    let parents = git(&yard.origin(), &["log", "-1", "--format=%P", "main"]);
    assert_eq!(parents, format!("{before} {second}"), "a regular merge");
    // The checkout itself was not touched.
    assert_eq!(git(&ours, &["rev-parse", "HEAD"]), second);
    assert_eq!(git(&ours, &["status", "--porcelain"]), "");

    let again = land(&host, "feat", &second, &required).await.unwrap();
    assert!(again.already);
    assert_eq!(again.merge_commit, landed.merge_commit);
    // Nor by an attempt that saw it open before the other one was done.
    let late = host.merge("feat", &second).await.unwrap();
    assert_eq!(late, landed.merge_commit);
    assert_eq!(main(), landed.merge_commit);
}

#[tokio::test]
async fn work_that_arrived_without_a_merge_gets_no_receipt() {
    let yard = Yard::new();
    let ours = yard.clone_as("ours");
    git(&ours, &["switch", "--quiet", "-c", "feat"]);
    let head = commit(&ours, "tide.txt", "high\n");
    git(
        &ours,
        &["push", "--quiet", "origin", "feat", "HEAD:refs/heads/main"],
    );
    let host = Branches {
        checkout: open(&ours),
        base: "main".into(),
        runs: |_: &str| Vec::new(),
    };
    // Right after the fast-forward, and with a commit or a merge of others on top.
    for step in 0..3 {
        if step > 0 {
            git(&ours, &["switch", "--quiet", "--detach", "origin/main"]);
        }
        if step == 1 {
            commit(&ours, "other.txt", "other\n");
        } else if step == 2 {
            git(&ours, &["switch", "--quiet", "-c", "side"]);
            commit(&ours, "side.txt", "side\n");
            git(&ours, &["switch", "--quiet", "--detach", "origin/main"]);
            git(&ours, &["merge", "--quiet", "--no-ff", "--no-edit", "side"]);
        }
        git(
            &ours,
            &["push", "--quiet", "origin", "HEAD:refs/heads/main"],
        );
        let before = git(&yard.origin(), &["rev-parse", "main"]);
        let landed = land(&host, "feat", &head, &Required::Nothing).await;
        match landed {
            Err(NotLanded::Before(HostError::Refused(why))) => {
                assert!(why.contains("no merge commit"), "{why}");
            }
            other => panic!("{step}: {other:?}"),
        }
        assert!(host.merge("feat", &head).await.is_err());
        assert_eq!(git(&yard.origin(), &["rev-parse", "main"]), before);
    }
}

#[tokio::test]
async fn work_that_conflicts_or_is_refused_changes_nothing() {
    let yard = Yard::new();
    let (ours, theirs) = (yard.clone_as("ours"), yard.clone_as("theirs"));
    git(&ours, &["switch", "--quiet", "-c", "feat"]);
    let head = commit(&ours, "log.txt", "ours\n");
    open(&ours).push("feat", None).unwrap();
    let host = Branches {
        checkout: open(&ours),
        base: "main".into(),
        runs: |_: &str| Vec::new(),
    };
    let main = || git(&yard.origin(), &["rev-parse", "main"]);
    let before = main();
    yard.hook("exit 1");
    let refused = land(&host, "feat", &head, &Required::Nothing).await;
    assert!(matches!(refused, Err(NotLanded::Before(_))), "{refused:?}");
    assert_eq!(main(), before);
    yard.hook("exit 0");
    commit(&theirs, "log.txt", "theirs\n");
    git(&theirs, &["push", "--quiet", "origin", "HEAD:main"]);
    let before = main();
    let conflict = land(&host, "feat", &head, &Required::Nothing).await;
    let text = conflict.unwrap_err().to_string();
    assert!(text.contains("log.txt"), "{text}");
    assert_eq!(main(), before);
}
