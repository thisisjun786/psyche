// SPDX-License-Identifier: AGPL-3.0-only
//! Two repositories move forward together, and neither loses a commit.
#![cfg(unix)]
use psys_git_sync::checkout::Checkout;
use psys_git_sync::journal::{Act, Journal, Kind};
use psys_git_sync::mirror::{Standing, sync};
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;

fn git(folder: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(folder)
        .args(["-c", "user.name=T", "-c", "user.email=t@example.org"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "{args:?} {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().into()
}

struct Pair {
    dir: tempfile::TempDir,
    journal: Journal,
    here: Checkout,
}

impl Pair {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        for name in ["there.git", "here.git"] {
            let init = ["init", "--quiet", "--bare", "--initial-branch=main", name];
            git(dir.path(), &init);
        }
        let here = dir.path().join("here.git");
        git(&here, &["remote", "add", "outside", "../there.git"]);
        Self {
            journal: Journal::open(&dir.path().join("outward.jsonl")).unwrap(),
            here: Checkout::open(&here, "outside").unwrap(),
            dir,
        }
    }

    fn at(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// A commit on top of `parent`, made in one repository alone.
    fn commit(&self, name: &str, parent: Option<&str>, text: &str) -> String {
        let dir = self.at(name);
        let tree = git(&dir, &["hash-object", "-t", "tree", "-w", "/dev/null"]);
        let mut args = vec!["commit-tree", &tree, "-m", text];
        args.extend(parent.iter().flat_map(|parent| ["-p", parent]));
        let commit = git(&dir, &args);
        git(&dir, &["update-ref", "refs/heads/main", &commit]);
        commit
    }

    fn sync(&mut self, ours: Option<&str>) -> Standing {
        sync(&self.here, &mut self.journal, "there", "main", ours).unwrap()
    }

    fn there(&self) -> String {
        git(&self.at("there.git"), &["rev-parse", "main"])
    }
}

#[test]
fn a_branch_only_moves_forward_and_the_work_of_others_is_brought_in() {
    let mut pair = Pair::new();
    let one = pair.commit("here.git", None, "one");
    let sent = |before: Option<&String>, commit: &String| Standing::Sent {
        before: before.cloned(),
        commit: commit.clone(),
    };
    assert_eq!(pair.sync(Some(&one)), sent(None, &one));
    assert_eq!(pair.sync(Some(&one)), Standing::Same(one.clone()));
    let two = pair.commit("there.git", Some(&one), "two");
    assert_eq!(pair.sync(Some(&one)), Standing::Ahead(two.clone()));
    assert_eq!(pair.sync(None), Standing::Ahead(two.clone()));
    let own = pair.commit("here.git", Some(&one), "own");
    let apart = Standing::Apart {
        ours: own.clone(),
        theirs: two.clone(),
    };
    assert_eq!(pair.sync(Some(&own)), apart);
    assert_eq!(pair.there(), two, "nobody's commit was pushed over");
    // The commits of the other side are here, so they can be merged.
    let message = ["-p", &own, "-p", &two, "-m", "both"];
    let tree = git(&pair.at("here.git"), &["rev-parse", "main^{tree}"]);
    let args = [&["commit-tree", &tree][..], &message].concat();
    let both = git(&pair.at("here.git"), &args);
    assert_eq!(pair.sync(Some(&both)), sent(Some(&two), &both));
    assert!(pair.journal.unsettled("there").is_empty());
}

#[test]
fn a_refused_push_is_no_act_and_an_open_one_is_looked_up_first() {
    let mut pair = Pair::new();
    let one = pair.commit("here.git", None, "one");
    let hook = pair.at("there.git/hooks/pre-receive");
    fs::create_dir_all(hook.parent().unwrap()).unwrap();
    fs::write(&hook, "#!/bin/sh\necho closed >&2\nexit 1\n").unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    let refused = pair.sync(Some(&one));
    assert!(matches!(&refused, Standing::Refused(why) if why.contains("closed")));
    assert!(pair.journal.unsettled("there").is_empty());
    fs::remove_file(hook).unwrap();

    // The program ended after the push went out and before the answer came.
    let act = |commit: &str| Act {
        kind: Kind::Push,
        place: "there".into(),
        branch: "main".into(),
        before: None,
        commit: commit.into(),
    };
    pair.journal.begin(act(&one)).unwrap();
    git(&pair.at("here.git"), &["push", "outside", "main"]);
    assert_eq!(pair.sync(Some(&one)), Standing::Same(one.clone()));
    assert!(pair.journal.unsettled("there").is_empty());
    // It ended before the push went out.
    let two = pair.commit("here.git", Some(&one), "two");
    pair.journal.begin(act(&two)).unwrap();
    assert!(matches!(pair.sync(Some(&two)), Standing::Sent { .. }));
    assert!(pair.journal.unsettled("there").is_empty());
    assert_eq!(pair.there(), two);
}
