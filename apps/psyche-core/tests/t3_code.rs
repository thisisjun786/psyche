// SPDX-License-Identifier: AGPL-3.0-only
//! `psyche t3` with a stand-in for the `t3` command that answers as version 0.1.18 does.
#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    time::{Duration, Instant},
};

/// Its server leaves its session and ignores a polite end, as real helpers do.
const T3: &str = r##"#!/bin/sh
env | grep -qE '^(PSYCHE|ICARUS|T3CODE)_' && exit 9
case "$1 $2" in
serve*)
  while [ $# -gt 0 ]; do [ "$1" = --base-dir ] && base=$2; shift; done
  trap '' TERM
  setsid sh -c 'trap "" TERM; echo $$ >> "$PIDS"; sleep 600' &
  echo $$ >> "$PIDS"
  mkdir -p "$base/userdata" && echo '{}' > "$base/userdata/server-runtime.json"
  sleep 600 ;;
"project add") [ -d "$5" ] || exit 1 ;;
"thread start")
  task=$(cat)
  echo "$@" > "$SEEN"
  for tree in "$@"; do [ -d "$tree/.git" ] && cd "$tree"; done
  done='{"threadId":"t","runId":"r","status":"completed","reply":"Done.","error":null,"output":OUT}'
  case "$task" in
  Look*) cat a.txt new.txt >&2
    echo "$done" | sed 's/OUT/{"text":"# Report\\nAll is well."}/' ;;
  Change*) echo flood > a.txt; git add a.txt; git -c user.name=t -c user.email=t@t commit -qm x
    rm gone.txt; printf '\0\1\2' > bin; echo 2 >> new.txt; git push -q origin HEAD 2>/dev/null
    echo "$done" | sed 's/OUT/null/' ;;
  Kept*) echo new > kept.txt; echo "$done" | sed 's/OUT/null/' ;;
  Force*) echo made > done.log; echo made > staged.log; git add -f done.log; git -c user.name=t -c user.email=t@t commit -qm x
    git add -f staged.log; echo own > own.log; echo "$done" | sed 's/OUT/null/' ;;
  Build*) mkdir build; echo made > build/out; echo made > note.tmp; echo new > a.txt; echo "$done" | sed 's/OUT/null/' ;;
  Large*) seq 200000 > large.txt; echo "$done" | sed 's/OUT/null/' ;;
  Idle*) echo "$done" | sed 's/OUT/null/' ;;
  Ask*) exit 2 ;;
  Broken*) echo '{"status":"failed","reply":"","output":null}'; exit 1 ;;
  Wait*) echo late > a.txt; echo "$done" | sed 's/OUT/null/'; echo > "$READY"; sleep 600 ;;
  esac ;;
*) exit 1 ;;
esac
"##;

struct Site(tempfile::TempDir);

fn git(folder: &Path, args: &[&str]) -> String {
    let mut git = Command::new("git");
    git.arg("-C").arg(folder).args(["-c", "user.name=t"]);
    let out = git.args(["-c", "user.email=t@t"]).args(args).output();
    let out = out.unwrap();
    assert!(out.status.success(), "{args:?} {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

impl Site {
    fn new() -> Self {
        let site = Self(tempfile::tempdir().unwrap());
        fs::write(site.at("t3"), T3).unwrap();
        fs::set_permissions(site.at("t3"), fs::Permissions::from_mode(0o700)).unwrap();
        let project = site.at("project");
        fs::create_dir(&project).unwrap();
        git(&project, &["init", "-q"]);
        for (name, text) in [
            ("a.txt", "ebb\n"),
            ("gone.txt", "x\n"),
            (".gitignore", "key\n"),
        ] {
            fs::write(project.join(name), text).unwrap();
        }
        git(&project, &["add", "-A"]);
        git(&project, &["commit", "-qm", "first"]);
        fs::write(project.join("a.txt"), "ebb tide\n").unwrap();
        fs::write(project.join("new.txt"), "1\n").unwrap();
        fs::write(project.join("key"), "secret").unwrap();
        site
    }

    fn at(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    fn t3(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_psyche"));
        command
            .current_dir(self.at("project"))
            .arg("t3")
            .args(args)
            .env("PSYCHE_HOME", self.at("home"))
            .env("PSYCHE_POSTGRES_PROGRAMS", "")
            .env("T3CODE_HOME", "/nowhere")
            .env("PIDS", self.at("pids"))
            .env("SEEN", self.at("seen"))
            .env("READY", self.at("ready"));
        command
    }

    fn ask(&self, action: &str, id: &str, task: &str) -> Output {
        let program = self.at("t3");
        let options = ["--id", id, "--program", program.to_str().unwrap()];
        let args = [&[action], &options[..], &[task]].concat();
        self.t3(&args).output().unwrap()
    }

    /// Nothing that T3 Code started is left, neither a process nor its copy.
    fn clean(&self, id: &str) {
        let pids = fs::read_to_string(self.at("pids")).unwrap();
        for pid in pids.split_whitespace() {
            assert!(!Path::new("/proc").join(pid).exists(), "{pid} is alive");
        }
        for launch in fs::read_dir(self.at("home/t3").join(id)).unwrap() {
            let work = launch.unwrap().path().join("work");
            assert!(!work.join("tree").exists() && !work.join("t3").exists());
        }
    }
}

fn said(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn a_change_of_t3_code_comes_back_as_a_patch_of_the_folder_as_it_is() {
    let site = Site::new();
    let before = git(&site.at("project"), &["status", "--porcelain"]);
    let change = site.ask("patch", "change", "Change it");
    assert!(change.status.success(), "{}", said(&change));
    let project = site.at("project");
    // Neither the files nor the history moved, and no secret is in the patch.
    assert_eq!(git(&project, &["status", "--porcelain"]), before);
    assert_eq!(git(&project, &["log", "--all", "--format=%s"]), "first\n");
    assert!(!String::from_utf8_lossy(&change.stdout).contains("secret"));
    site.clean("change");

    let again = site.t3(&["recover", "change"]).output().unwrap();
    assert_eq!(again.stdout, change.stdout);
    fs::write(site.at("it.diff"), &change.stdout).unwrap();
    git(&project, &["apply", site.at("it.diff").to_str().unwrap()]);
    let read = |name: &str| fs::read(project.join(name)).ok();
    assert_eq!(read("a.txt").unwrap(), b"flood\n");
    assert_eq!(read("new.txt").unwrap(), b"1\n2\n");
    assert_eq!(read("bin").unwrap(), b"\0\x01\x02");
    assert_eq!(read("gone.txt"), None);

    // The name belongs to the task, so that nothing runs twice by mistake.
    let twice = site.ask("patch", "change", "Change it");
    assert!(said(&twice).contains("recover"), "{}", said(&twice));
}

#[test]
fn a_tracked_file_that_a_rule_ignores_is_in_the_patch() {
    let site = Site::new();
    let project = site.at("project");
    fs::write(project.join("kept.txt"), "old\n").unwrap();
    fs::write(project.join(".gitignore"), "key\nkept.txt\n").unwrap();
    git(&project, &["add", "-f", "kept.txt"]);
    // Only staged, and then also committed.
    for id in ["staged", "committed"] {
        let kept = site.ask("patch", id, "Kept");
        assert!(kept.status.success(), "{}", said(&kept));
        let patch = String::from_utf8(kept.stdout).unwrap();
        assert!(patch.contains("-old\n+new\n"), "{patch}");
        assert!(!patch.contains("secret"), "{patch}");
        git(&project, &["commit", "-qm", "kept", "--allow-empty"]);
    }
}

#[test]
fn an_ignored_file_that_t3_code_adds_itself_is_in_the_patch() {
    let site = Site::new();
    fs::write(site.at("project").join(".gitignore"), "key\n*.log\n").unwrap();
    let forced = site.ask("patch", "forced", "Force");
    assert!(forced.status.success(), "{}", said(&forced));
    let patch = String::from_utf8(forced.stdout).unwrap();
    // One is committed and the other only staged. The third stays ignored.
    assert!(
        patch.contains("b/done.log") && patch.contains("b/staged.log"),
        "{patch}"
    );
    assert!(
        !patch.contains("own.log") && !patch.contains("secret"),
        "{patch}"
    );
}

#[test]
fn what_only_the_repository_ignores_stays_out_of_the_patch() {
    let site = Site::new();
    let project = site.at("project");
    fs::write(project.join(".git/info/exclude"), "build/\n").unwrap();
    fs::write(site.at("rules"), "*.tmp\n").unwrap();
    let rules = site.at("rules");
    let named = ["config", "core.excludesFile", rules.to_str().unwrap()];
    git(&project, &named);
    let built = site.ask("patch", "built", "Build");
    assert!(built.status.success(), "{}", said(&built));
    let patch = String::from_utf8(built.stdout).unwrap();
    assert!(patch.contains("+new"), "{patch}");
    assert!(
        !patch.contains("build/") && !patch.contains("note.tmp"),
        "{patch}"
    );
}

#[test]
fn a_report_comes_back_from_the_chosen_model() {
    let site = Site::new();
    let program = site.at("t3");
    let mut look = site.t3(&["review", "--program", program.to_str().unwrap()]);
    look.args(["--provider", "codex", "--model", "m", "--option", "a=b"]);
    let look = look.arg("Look at it").output().unwrap();
    assert!(look.status.success(), "{}", said(&look));
    assert_eq!(look.stdout, b"# Report\nAll is well.\n");
    let seen = fs::read_to_string(site.at("seen")).unwrap();
    let chosen = "--provider codex --model m --option a=b --output-schema";
    assert!(seen.contains(chosen), "{seen}");
}

#[test]
fn a_change_of_any_length_arrives_whole() {
    let site = Site::new();
    let large = site.ask("patch", "large", "Large");
    assert!(large.status.success(), "{}", said(&large));
    assert!(large.stdout.len() > 1_200_000);
    assert!(large.stdout.ends_with(b"+200000\n"));
}

#[test]
fn a_run_without_a_result_says_why() {
    let site = Site::new();
    for (task, why) in [
        ("Idle", "changed no file"),
        ("Ask", "waits for an answer"),
        ("Broken", "failed with"),
    ] {
        let failed = site.ask("patch", task, task);
        assert_eq!(failed.status.code(), Some(1));
        assert!(failed.stdout.is_empty());
        assert!(said(&failed).contains(why), "{}", said(&failed));
        site.clean(task);
    }
    let none = site.t3(&["review", "--program", "/none", "Look"]).output();
    assert!(said(&none.unwrap()).contains("/none"));
}

#[test]
fn a_stop_ends_everything_and_a_late_result_does_not_count() {
    let site = Site::new();
    let program = site.at("t3");
    let args = ["patch", "--id", "late", "--program"];
    let mut wait = site.t3(&[&args[..], &[program.to_str().unwrap(), "Wait"]].concat());
    let wait = wait.stdout(Stdio::piped()).stderr(Stdio::piped());
    let wait = wait.spawn().unwrap();
    let start = Instant::now();
    // It has changed the file and said so, but its run has not ended.
    while !site.at("ready").exists() {
        assert!(start.elapsed() < Duration::from_secs(30));
        std::thread::sleep(Duration::from_millis(20));
    }
    let pid = rustix::process::Pid::from_child(&wait);
    rustix::process::kill_process(pid, rustix::process::Signal::INT).unwrap();
    let ended = wait.wait_with_output().unwrap();
    assert_eq!(ended.status.code(), Some(1));
    assert!(ended.stdout.is_empty());
    assert!(said(&ended).contains("stopped"), "{}", said(&ended));
    site.clean("late");
    let late = site.t3(&["recover", "late"]).output().unwrap();
    assert_eq!(late.status.code(), Some(1));
    assert!(late.stdout.is_empty());
    assert_eq!(
        fs::read_to_string(site.at("project/a.txt")).unwrap(),
        "ebb tide\n"
    );
}
