#![cfg(target_os = "linux")]

use serde_json::json;
use std::fs::{self, File, TryLockError};
use std::io::{Read, Write};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn launch(dir: &Path, tool: &str, args: serde_json::Value, confined: bool) -> Child {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_psyche-worker"));
    if confined {
        cmd.arg("--confined");
    }
    cmd.current_dir(dir)
        .env_clear()
        .env("PSYCHE_LAUNCH", "supervision-test")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // SAFETY: setsid is async-signal-safe and affects only the new worker.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = cmd.spawn().unwrap();
    let mut input = child.stdin.take().unwrap();
    input.write_all(&(tool.len() as u32).to_be_bytes()).unwrap();
    input.write_all(tool.as_bytes()).unwrap();
    input.write_all(args.to_string().as_bytes()).unwrap();
    input.write_all(&[0xff]).unwrap();
    child
}

fn until(mut ready: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(5);
    while !ready() {
        assert!(Instant::now() < end, "worker did not make progress");
        std::thread::yield_now();
    }
}

#[cfg(all(target_arch = "x86_64", target_pointer_width = "64"))]
#[test]
fn confined_exec_reads_eof_and_merges_large_stderr_in_order() {
    // SAFETY: the ABI version query takes no input buffer.
    let abi = unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            std::ptr::null::<u8>(),
            0,
            1,
        )
    };
    let dir = std::env::temp_dir().join(format!("confined-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let command = "[ /dev/stdin -ef /dev/null ] || exit 8; if read -r line; then exit 9; fi; printf before; printf '%131072s' x >&2; printf after";
    let mut worker = launch(&dir, "shell", json!({"command":command}), true);
    // As in the parent, drain output while the command runs, leaving the
    // separate metadata pipe unread until exit. A wrong dup would block.
    let mut output = worker.stdout.take().unwrap();
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        output.read_to_end(&mut bytes).unwrap();
        bytes
    });
    until(|| worker.try_wait().unwrap().is_some());
    let status = worker.wait().unwrap();
    let bytes = reader.join().unwrap();
    eprintln!("Landlock ABI {abi}, {status}, {} output bytes", bytes.len());
    if abi < 6 {
        assert!(!status.success());
        assert!(bytes.starts_with(b"Tool refused"));
        fs::remove_dir(dir).unwrap();
        return;
    }
    assert!(status.success());
    assert_eq!(bytes.len(), 6 + 131072 + 5);
    assert!(bytes.starts_with(b"before"));
    assert!(bytes[6..6 + 131071].iter().all(|&b| b == b' '));
    assert!(bytes.ends_with(b"xafter"));
    fs::remove_dir(dir).unwrap();
}

fn limit(worker: &Child, new: Option<&libc::rlimit>) -> libc::rlimit {
    let mut old = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: the child has not been reaped. Both limit buffers are live.
    let rc = unsafe {
        libc::prlimit(
            worker.id() as _,
            libc::RLIMIT_NOFILE,
            new.map_or(std::ptr::null(), std::ptr::from_ref),
            &mut old,
        )
    };
    assert_eq!(rc, 0, "{}", std::io::Error::last_os_error());
    old
}

#[test]
fn uncertain_cleanup_holds_the_lock_until_the_last_child_is_reaped() {
    check_cleanup(true);
}

#[test]
fn natural_exit_releases_the_lock_even_if_procfs_stays_unavailable() {
    check_cleanup(false);
}

fn check_cleanup(restore: bool) {
    let dir = std::env::temp_dir().join(format!("cleanup-{}-{restore}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    // The /proc/<pid>/fd links below resolve symlinks in TMPDIR.
    let dir = dir.canonicalize().unwrap();
    let command = "i=0; (while [ ! -f finish ] && [ $i -lt 1500 ]; do sleep 0.01; i=$((i+1)); done) & echo $! > child; while [ ! -f go ]; do sleep 0.01; done";
    let mut worker = launch(&dir, "shell", json!({"command":command}), false);
    let child = dir.join("child");
    until(|| fs::read_to_string(&child).is_ok_and(|s| s.ends_with('\n')));
    let pid = fs::read_to_string(child).unwrap();
    let live = || Path::new(&format!("/proc/{}", pid.trim())).exists();
    let old = limit(&worker, None);
    // Prevent the worker from opening procfs during cleanup. The shell and
    // its child have already inherited normal descriptor limits.
    limit(&worker, Some(&libc::rlimit { rlim_cur: 3, ..old }));
    fs::write(dir.join("go"), "").unwrap();
    let mut metadata = worker.stderr.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        metadata
            .by_ref()
            .take(psyche_tools::CLEANUP_UNCONFIRMED.len() as u64)
            .read_to_end(&mut bytes)
            .unwrap();
        tx.send(bytes.clone()).unwrap();
        metadata.read_to_end(&mut bytes).unwrap();
        bytes
    });
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(5)).unwrap(),
        psyche_tools::CLEANUP_UNCONFIRMED.as_bytes()
    );
    assert!(live());
    let folder = File::open(&dir).unwrap();
    assert!(matches!(folder.try_lock(), Err(TryLockError::WouldBlock)));
    let mut write = launch(
        &dir,
        "write",
        json!({"path":"next","content":"done"}),
        false,
    );
    let fds = format!("/proc/{}/fd", write.id());
    until(|| {
        assert!(write.try_wait().unwrap().is_none());
        fs::read_dir(&fds)
            .unwrap()
            .flatten()
            .any(|fd| fs::read_link(fd.path()).is_ok_and(|p| p == dir))
    });
    assert!(!dir.join("next").exists());
    assert!(live());
    if restore {
        limit(&worker, Some(&old));
    } else {
        fs::write(dir.join("finish"), "").unwrap();
    }
    until(|| worker.try_wait().unwrap().is_some());
    assert_eq!(worker.wait().unwrap().code(), Some(1));
    assert!(!live());
    assert_eq!(
        reader.join().unwrap(),
        psyche_tools::CLEANUP_UNCONFIRMED.as_bytes()
    );
    until(|| write.try_wait().unwrap().is_some());
    assert!(write.wait().unwrap().success());
    assert_eq!(fs::read(dir.join("next")).unwrap(), b"done");
    folder.try_lock().unwrap();
    fs::remove_dir_all(dir).unwrap();
}
