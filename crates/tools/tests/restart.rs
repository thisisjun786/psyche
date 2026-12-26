#![cfg(target_os = "linux")]

#[path = "../src/process.rs"]
mod process;
#[path = "../src/tree.rs"]
mod tree;

use process::Process;
use psyche_tools::{CLEANUP_UNCONFIRMED, TOOL_FAILED, catalog, output};
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

const LOOP_EXIT: i32 = 73;

struct Session(PathBuf);

impl Session {
    fn restart(test: &str, action: &str) -> Self {
        if std::env::var("PSYCHE_TEST_LOOP").as_deref() == Ok(test) {
            launch_loop(action);
        }
        let path = std::env::temp_dir().join(format!(
            "restart-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        fs::create_dir(&path).unwrap();
        let session = Self(path);
        let status = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test])
            .current_dir(&session.0)
            .env("PSYCHE_TEST_LOOP", test)
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(LOOP_EXIT));
        session
    }

    fn identity(&self) -> (u32, u64, String) {
        serde_json::from_slice(&fs::read(self.0.join("identity")).unwrap()).unwrap()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn launch_loop(action: &str) -> ! {
    let args = match action {
        "write" => json!({"path":"effect","content":"unexpected"}),
        "shell" => json!({"command":"echo $$ > ready; sleep 20 && printf done > effect"}),
        _ => panic!("unexpected action"),
    };
    let mut worker = Process::gated(
        Path::new(env!("CARGO_BIN_EXE_psyche-worker")),
        Path::new("."),
        action,
        &args.to_string(),
    )
    .unwrap();
    let identity = (worker.pid(), worker.start, &worker.nonce);
    fs::write("identity", serde_json::to_vec(&identity).unwrap()).unwrap();
    if action == "shell" {
        worker.release().unwrap();
        let until = Instant::now() + Duration::from_secs(8);
        while !fs::read("ready").is_ok_and(|bytes| bytes.ends_with(b"\n")) {
            assert_eq!(
                worker.poll().unwrap(),
                None,
                "shell exited before readiness"
            );
            assert!(Instant::now() < until, "shell never became ready");
        }
    }
    // Lose the loop's descriptors without running any Rust destructors.
    std::process::exit(LOOP_EXIT);
}

#[test]
fn loop_exit_before_release() {
    let session = Session::restart("loop_exit_before_release", "write");
    let (pid, start, nonce) = session.identity();
    let until = Instant::now() + Duration::from_secs(8);
    while tree::inspect(pid, start, &nonce).unwrap() {
        assert!(Instant::now() < until, "worker survived gate EOF");
    }
    assert!(!session.0.join("effect").try_exists().unwrap());
}

#[test]
fn restart_stops_live_shell() {
    let session = Session::restart("restart_stops_live_shell", "shell");
    let (pid, start, nonce) = session.identity();
    let shell: u32 = fs::read_to_string(session.0.join("ready"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(tree::inspect(pid, start, &nonce).unwrap());
    assert!(tree::started(shell).unwrap() >= start);
    assert!(tree::stop(pid, start, &nonce).unwrap());
    assert!(!tree::inspect(pid, start, &nonce).unwrap());
    assert_eq!(
        tree::started(shell).unwrap_err().kind(),
        std::io::ErrorKind::NotFound
    );
    assert!(!session.0.join("effect").try_exists().unwrap());
}
