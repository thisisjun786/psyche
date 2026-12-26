use super::Session;
use std::io::Write;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

// The original process waits for the final exec via a close-on-exec pipe.
// Neither output stream nor the parent chain can reveal the sleeper.
const DETACH: &str = r#"python3 -c '
import os, sys
r, w = os.pipe()
if os.fork() == 0:
    os.close(r)
    os.setsid()
    if os.fork() == 0:
        fd = os.open("/dev/null", os.O_RDWR)
        for i in range(3):
            os.dup2(fd, i)
        os.write(w, str(os.getpid()).encode())
        env = os.environ.copy()
        if sys.argv[1] == "clear":
            env.pop("PSYCHE_LAUNCH")
        os.execve("/bin/sleep", ["sleep", "5"], env)
    os._exit(0)
os.close(w)
os.wait()
print(int(os.fdopen(r).read()))
' "#;

fn detached(mode: &str) {
    let session = Session::new();
    let mut command = Command::new(env!("CARGO_BIN_EXE_psyche-worker"));
    command
        .current_dir(&session.0)
        .env(
            "PSYCHE_LAUNCH",
            format!("test-{}-{mode}", std::process::id()),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // SAFETY: setsid is async-signal-safe and takes no arguments.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut worker = command.spawn().unwrap();
    let args = serde_json::json!({"command": format!("{DETACH}{mode}")});
    let mut input = worker.stdin.take().unwrap();
    input.write_all(b"\0\0\0\x05shell").unwrap();
    write!(input, "{args}").unwrap();
    input.write_all(&[0xff]).unwrap();
    drop(input);
    let output = worker.wait_with_output().unwrap();
    let pid = String::from_utf8(output.stdout)
        .unwrap()
        .trim()
        .parse::<i32>()
        .unwrap();
    let note = String::from_utf8(output.stderr).unwrap();
    assert!(pid > 1 && note.contains("[exit status: 0]"), "{note}");
    if output.status.code() == Some(1) {
        assert!(
            note.contains("Background process exit unconfirmed."),
            "{note}"
        );
        return;
    }
    assert!(output.status.success(), "{note}");
    let deadline = Instant::now() + Duration::from_secs(1);
    // SAFETY: getsid only queries the PID reported by our own helper.
    while unsafe { libc::getsid(pid) } >= 0 {
        assert!(
            Instant::now() < deadline,
            "detached {mode} sleeper survived: {note}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::ESRCH)
    );
    assert!(note.contains("Background processes ended."), "{note}");
}

#[test]
fn detached_system_sleep_with_marker() {
    detached("keep");
}

#[test]
fn detached_system_sleep_without_marker() {
    detached("clear");
}

#[test]
fn listing_and_closing_descriptors_preserves_output() {
    let session = Session::new();
    let command = r#"python3 -c '
import os
for name in os.listdir("/dev/fd"):
    fd = int(name)
    if fd > 2:
        try:
            os.close(fd)
        except OSError:
            pass
os.write(1, b"first")
os.write(2, b"second")
'"#;
    let mut worker = session.gate("shell", serde_json::json!({"command":command}));
    worker.release().unwrap();
    assert_eq!(super::finish(&mut worker), "firstsecond\n[exit status: 0]");
    assert!(!worker.failed());
}
