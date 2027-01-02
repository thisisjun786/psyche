#![cfg(target_os = "linux")]

#[path = "../src/idle.rs"]
#[allow(dead_code)]
mod idle;
#[path = "../src/process.rs"]
#[allow(dead_code)] // Each test uses part of this module.
mod process;
#[path = "../src/tree.rs"]
mod tree;

use process::Process;
use psys_session_journal::tools::{Identity, Survivors, Tools};
use psys_tools::{CLEANUP_UNCONFIRMED, Kept, TOOL_FAILED, catalog, excerpt, output, searches};
use psys_types::{Owner, SessionKey};
use serde_json::json;
use std::fs;
use std::os::unix::process::ExitStatusExt;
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
        if action == "orphan" {
            assert_eq!(status.signal(), Some(libc::SIGKILL));
        } else {
            assert_eq!(status.code(), Some(LOOP_EXIT));
        }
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
    let tool = if action == "orphan" { "shell" } else { action };
    let args = match action {
        "write" => json!({"path":"effect","content":"unexpected"}),
        "shell" => json!({"command":"echo $$ > ready; sleep 20 && printf done > effect"}),
        "orphan" => json!({"command":r#"exec python3 -c '
import os, time
with open("ready", "w") as f:
    print(os.getpid(), os.path.basename(os.readlink("/proc/self/exe")), file=f)
end = time.monotonic() + 15
while time.monotonic() < end:
    if os.path.exists("finish"):
        open("effect", "w").close()
        break
    time.sleep(0.01)
'"#}),
        _ => panic!("unexpected action"),
    };
    let mut worker = Process::gated(
        process::Start {
            command: Command::new(env!("CARGO_BIN_EXE_psyche-worker")),
            prepare: &|_| (),
        },
        Path::new("."),
        tool,
        &args.to_string(),
        psys_tools::Access::Session,
        &[],
        &Kept::default(),
    )
    .unwrap();
    let identity = (worker.pid(), worker.start, &worker.nonce);
    fs::write("identity", serde_json::to_vec(&identity).unwrap()).unwrap();
    if tool == "shell" {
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
    if action == "orphan" {
        // SAFETY: only this disposable loop process is targeted.
        unsafe { libc::raise(libc::SIGKILL) };
    }
    // Lose the loop's descriptors without running any Rust destructors.
    std::process::exit(LOOP_EXIT);
}

fn probe(tools: &dyn Tools, identity: &Identity) -> Survivors {
    let until = Instant::now() + Duration::from_secs(2);
    let mut future = tools.survivors(identity);
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    loop {
        if let std::task::Poll::Ready(result) = future.as_mut().poll(&mut cx) {
            assert!(Instant::now() < until);
            return result;
        }
        assert!(Instant::now() < until, "probe waited for the command");
        std::thread::yield_now();
    }
}

#[test]
fn surviving_command_after_separate_host_and_worker_deaths() {
    let session = Session::restart(
        "surviving_command_after_separate_host_and_worker_deaths",
        "orphan",
    );
    let (pid, start, nonce) = session.identity();
    let ready = fs::read_to_string(session.0.join("ready")).unwrap();
    let (command, name) = ready.trim().split_once(' ').unwrap();
    let command: u32 = command.parse().unwrap();
    let hands = psys_tools::Hands::new(
        SessionKey {
            owner: Owner::new("app", "test", "agent").unwrap(),
            name: "probe".into(),
        },
        session.0.clone(),
        env!("CARGO_BIN_EXE_psyche-worker").into(),
    );
    let id = Identity {
        pid,
        start_time: start,
        launch_id: u128::from_str_radix(&nonce, 16).unwrap().to_be_bytes(),
    };
    let before = probe(&hands, &id);
    assert_eq!(tree::started(pid).unwrap(), start);
    // The worker lives on, but a dead host leaves the folder to other sessions.
    let folder = fs::File::open(&session.0).unwrap();
    let freed = Instant::now() + Duration::from_secs(2);
    while folder.try_lock().is_err() {
        assert!(Instant::now() < freed, "the folder stays locked");
        std::thread::sleep(Duration::from_millis(5));
    }
    folder.unlock().unwrap();
    // SAFETY: the fixture's worker is waiting for our command.
    assert_eq!(unsafe { libc::kill(pid as i32, libc::SIGKILL) }, 0);
    let end = Instant::now() + Duration::from_secs(5);
    while tree::started(pid).is_ok() {
        assert!(Instant::now() < end);
        std::thread::yield_now();
    }
    folder.try_lock().unwrap();
    let mut outsider = Command::new("cat")
        .env("PSYCHE_LAUNCH", &nonce)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    assert!(tree::inspect(pid, start, &nonce).unwrap());
    eprintln!("Host and worker killed separately, live command {command} {name}");
    let found = probe(&hands, &id);
    let mut wrong = id.clone();
    wrong.launch_id[0] ^= 1;
    let uncertain = probe(&hands, &wrong);
    fs::write(session.0.join("finish"), "").unwrap();
    while tree::inspect(pid, start, &nonce).unwrap() {
        assert!(Instant::now() < end);
    }
    assert!(session.0.join("effect").exists());
    let gone = probe(&hands, &id);
    assert!(outsider.try_wait().unwrap().is_none());
    assert!(outsider.wait().unwrap().success());
    assert_eq!(found, Some(vec![(command, name.to_owned())]));
    assert_eq!(before, found);
    assert_eq!(uncertain, None);
    assert_eq!(gone, Some(vec![]));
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
