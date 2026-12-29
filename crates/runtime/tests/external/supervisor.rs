// SPDX-License-Identifier: AGPL-3.0-only
mod fixture;

use std::{
    fs,
    io::Write,
    os::{fd::AsRawFd, unix::process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const ID: &str = "0123456789abcdef0123456789abcdef";

fn wait(mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !ready() {
        assert!(Instant::now() < deadline, "supervisor timed out");
        thread::sleep(Duration::from_millis(5));
    }
}

fn setup(root: &Path) {
    fixture::build(&root.join("worker"));
    fs::create_dir(root.join("work")).unwrap();
    fs::write(root.join("private"), "private").unwrap();
}

fn start(root: &Path, input: Stdio) -> Child {
    let mut command = Command::new(env!("CARGO_BIN_EXE_psyche-supervisor"));
    let private = fs::File::open(root.join("private")).unwrap();
    // SAFETY: dup2 is async-signal-safe. The worker must not inherit this file.
    unsafe {
        command.pre_exec(move || {
            if libc::dup2(private.as_raw_fd(), 200) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = command
        .arg("--psyche-supervise-worker")
        .arg(root.join("worker"))
        .arg(root.join("proof"))
        .env_clear()
        .env("PSYCHE_LAUNCH", ID)
        .env("PSYCHE_HOST_PID", std::process::id().to_string())
        .current_dir(root.join("work"))
        .stdin(input)
        .spawn()
        .unwrap();
    let stat = fs::read_to_string(format!("/proc/{}/stat", child.id())).unwrap();
    let birth = stat
        .rsplit_once(')')
        .unwrap()
        .1
        .split_whitespace()
        .nth(19)
        .unwrap();
    fs::write(
        root.join("expected"),
        format!("{ID} {} {birth}", child.id()),
    )
    .unwrap();
    child
}

fn proof(root: &Path) {
    let expected = fs::read(root.join("expected")).unwrap();
    wait(|| fs::read(root.join("proof")).is_ok_and(|bytes| bytes == expected));
}

fn finish(child: &mut Child, success: bool) {
    wait(|| child.try_wait().unwrap().is_some());
    assert_eq!(child.wait().unwrap().success(), success);
}

#[test]
fn incomplete_oversize_or_multiple_frames_never_release() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    setup(root);
    for frame in [b"".as_slice(), b"{}", &[b'x'; 4097], b"{}\n{}\n"] {
        let mut child = start(root, Stdio::piped());
        child.stdin.as_mut().unwrap().write_all(frame).unwrap();
        if frame.is_empty() {
            drop(child.stdin.take());
        }
        finish(&mut child, false);
        proof(root);
        assert!(root.join("work").read_dir().unwrap().next().is_none());
        fs::remove_file(root.join("proof")).unwrap();
    }
}

#[test]
fn setup_failure_never_runs_unconfined_and_still_confirms_exit() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    setup(root);
    fs::remove_file(root.join("worker")).unwrap();
    let mut child = start(root, Stdio::piped());
    child.stdin.as_mut().unwrap().write_all(b"probe\n").unwrap();
    finish(&mut child, false);
    proof(root);
    assert!(root.join("work").read_dir().unwrap().next().is_none());
}

#[test]
fn supervisor_confines_real_workers() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    setup(root);
    let mut child = start(root, Stdio::piped());
    let frame = format!("{:<4095}\n", "probe");
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(frame.as_bytes())
        .unwrap();
    finish(&mut child, true);
    proof(root);
    assert_eq!(fs::read(root.join("work/result")).unwrap(), b"ok");
}

fn tree(root: &Path) -> Vec<PathBuf> {
    let mut pids = Vec::new();
    wait(|| {
        if let Ok(s) = fs::read_to_string(root.join("work/pids")) {
            pids = s
                .split_whitespace()
                .map(|pid| Path::new("/proc").join(pid))
                .collect();
        }
        pids.len() == 2
    });
    assert!(pids.iter().all(|p| p.exists()));
    assert!(!root.join("proof").exists());
    pids
}

#[test]
fn reaps_adopted_grandchildren_before_proof_on_exit_crash_and_cancel() {
    for mode in ["exit", "crash", "cancel"] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        setup(root);
        let mut child = start(root, Stdio::piped());
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(format!("tree-{mode}\n").as_bytes())
            .unwrap();
        let pids = tree(root);
        if mode == "cancel" {
            drop(child.stdin.take());
        } else {
            fs::write(root.join("work/finish"), "").unwrap();
        }
        proof(root);
        assert!(pids.iter().all(|p| !p.exists()));
        finish(&mut child, mode == "exit");
    }
}

#[test]
fn parent_death_reaps_the_tree_even_with_a_surviving_writer() {
    const HOST: &str = "PSYCHE_TEST_SUPERVISOR_HOST";
    if let Some(root) = std::env::var_os(HOST) {
        let mut child = start(Path::new(&root), Stdio::inherit());
        let _ = child.wait();
        panic!("host was not killed");
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    setup(root);
    // Retain the writer in the test process across host death. EOF alone
    // would leave this tree running indefinitely.
    let (reader, mut writer) = std::io::pipe().unwrap();
    let mut host = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", std::thread::current().name().unwrap()])
        .env(HOST, root)
        .stdin(reader)
        .spawn()
        .unwrap();
    writer.write_all(b"tree-cancel\n").unwrap();
    let pids = tree(root);
    host.kill().unwrap();
    host.wait().unwrap();
    proof(root);
    assert!(pids.iter().all(|p| !p.exists()));
    drop(writer);
}
