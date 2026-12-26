// SPDX-License-Identifier: MIT
#![cfg(target_os = "macos")]

use serde_json::json;
use std::fs::{self, File, TryLockError};
use std::io::{Read, Write};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn launch(root: &Path, name: &str, args: serde_json::Value) -> Child {
    let mut command = Command::new(env!("CARGO_BIN_EXE_psyche-worker"));
    command
        .current_dir(root)
        .env(
            "PSYCHE_LAUNCH",
            format!(
                "{}-{:?}-{name}",
                std::process::id(),
                std::thread::current().id()
            ),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // SAFETY: setsid is async-signal-safe and affects only the worker.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut worker = command.spawn().unwrap();
    let mut input = worker.stdin.take().unwrap();
    input.write_all(&(name.len() as u32).to_be_bytes()).unwrap();
    write!(input, "{name}{args}").unwrap();
    input.write_all(&[0xff]).unwrap();
    worker
}

#[test]
fn shell_reads_eof_and_merges_large_stderr_in_order() {
    let root = std::env::temp_dir().join(format!("streams-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let command =
        "if read -r line; then exit 9; fi; printf before; printf '%131072s' x >&2; printf after";
    let result = launch(&root, "shell", json!({"command":command}))
        .wait_with_output()
        .unwrap();
    fs::remove_dir(root).unwrap();
    assert!(result.status.success());
    assert_eq!(
        result.stdout,
        format!("before{}xafter", " ".repeat(131071)).as_bytes()
    );
    assert_eq!(result.stderr, b"\n[exit status: 0]");
}

// The kernel holds the only writer in a socket queue. No PID owns it until
// our detached helper receives it. The worker must keep its original reader
// across retries, including when the helper simply closes the socket.
const QUEUE: &str = r#"python3 -c '
import array, os, socket, stat, subprocess, sys
receiver, sender = socket.socketpair()
writers = [int(n) for n in os.listdir("/dev/fd") if int(n) >= 10 and os.path.exists("/dev/fd/"+n) and stat.S_ISFIFO(os.fstat(int(n)).st_mode)]
assert len(writers) == 1
sender.sendmsg([b"x"], [(socket.SOL_SOCKET, socket.SCM_RIGHTS, array.array("i", writers))])
helper = """
import os, socket, sys, time, array
s = socket.socket(fileno=int(sys.argv[1]))
end = time.monotonic()+8
while not os.path.exists("go"):
    if time.monotonic() >= end: sys.exit(2)
    time.sleep(0.01)
if os.path.exists("receive"):
    _, ancillary, _, _ = s.recvmsg(1, socket.CMSG_SPACE(4))
    fd = array.array("i", ancillary[0][2])[0]
    os.set_inheritable(fd, True)
    os.execl("/bin/sleep", "sleep", "8")
"""
p = subprocess.Popen([sys.executable, "-c", helper, str(receiver.fileno())], pass_fds=[receiver.fileno()], start_new_session=True, env={}, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
open("pid", "w").write(str(p.pid))
'"#;

fn retry(receive: bool) {
    let root = std::env::temp_dir().join(format!("retry-{}-{receive}", std::process::id()));
    fs::create_dir(&root).unwrap();
    if receive {
        fs::write(root.join("receive"), "").unwrap();
    }
    let mut worker = launch(&root, "shell", json!({"command": QUEUE}));
    let mut metadata = worker.stderr.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        let mut bytes = vec![0; psyche_tools::CLEANUP_UNCONFIRMED.len()];
        metadata.read_exact(&mut bytes).unwrap();
        tx.send(bytes.clone()).unwrap();
        metadata.read_to_end(&mut bytes).unwrap();
        bytes
    });
    let notice = rx.recv_timeout(Duration::from_secs(3)).unwrap();
    assert_eq!(notice, psyche_tools::CLEANUP_UNCONFIRMED.as_bytes());
    let pid: i32 = fs::read_to_string(root.join("pid"))
        .unwrap()
        .parse()
        .unwrap();
    let folder = File::open(&root).unwrap();
    assert!(matches!(folder.try_lock(), Err(TryLockError::WouldBlock)));
    let mut write = launch(&root, "write", json!({"path":"next","content":"done"}));
    assert!(worker.try_wait().unwrap().is_none());
    assert!(write.try_wait().unwrap().is_none());
    assert!(!root.join("next").exists());
    fs::write(root.join("go"), "").unwrap();
    let until = Instant::now() + Duration::from_secs(4);
    while worker.try_wait().unwrap().is_none() {
        assert!(Instant::now() < until, "worker never confirmed cleanup");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(worker.wait().unwrap().code(), Some(1));
    assert_eq!(reader.join().unwrap(), notice);
    // SAFETY: getsid only queries our detached helper's PID.
    assert_eq!(unsafe { libc::getsid(pid) }, -1);
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::ESRCH)
    );
    assert!(write.wait().unwrap().success());
    assert_eq!(fs::read(root.join("next")).unwrap(), b"done");
    folder.try_lock().unwrap();
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn retry_finds_newly_visible_writer() {
    retry(true);
}

#[test]
fn retry_confirms_natural_close() {
    retry(false);
}
