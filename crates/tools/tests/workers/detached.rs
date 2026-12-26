use super::Session;
use std::io::Write;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[test]
fn leaderless_system_commands_are_listed_but_not_stopped() {
    use super::tree;
    let session = Session::new();
    let mut worker = session.gate("shell", serde_json::json!({
        "command": "test -n \"$PSYCHE_LAUNCH\" || exit 1; /bin/sleep 2 & n=$!; echo $$ $n > ready; wait $n && : > ended"
    }));
    let pid = worker.pid();
    let start = worker.start;
    let nonce = worker.nonce.clone();
    worker.release().unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let before = loop {
        assert!(Instant::now() < deadline, "system commands did not start");
        // The shell creates the file before it writes the IDs.
        if std::fs::read_to_string(session.0.join("ready")).is_ok_and(|ids| ids.ends_with('\n'))
            && let Ok(names) = tree::survivors(pid, start, &nonce)
            && names.len() == 2
            && names.iter().any(|(_, name)| name == "sleep")
        {
            break names;
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let mut ids = std::fs::read_to_string(session.0.join("ready"))
        .unwrap()
        .split_whitespace()
        .map(|s| s.parse::<u32>().unwrap())
        .collect::<Vec<_>>();
    let shell = ids[0];
    ids.sort_unstable();
    assert_eq!(tree::started(pid).unwrap(), start);
    worker.child.kill().unwrap();
    worker.child.wait().unwrap();
    let found = tree::survivors(pid, start, &nonce);
    eprintln!("After worker exit: {found:?}");
    let inspect = tree::inspect(pid, start, &nonce);
    let too_late = tree::survivors(pid, tree::started(shell).unwrap() + 1, &nonce);
    let stop = tree::stop(pid, start, &nonce);
    while tree::started(shell).is_ok() {
        assert!(Instant::now() < deadline, "shell did not exit");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(session.0.join("ended").exists());
    assert!(stop.is_err());
    assert!(inspect.is_err());
    assert!(too_late.is_err());
    assert!(tree::survivors(pid, start, &nonce).unwrap().is_empty());
    assert_eq!(before.iter().map(|t| t.0).collect::<Vec<_>>(), ids);
    assert_eq!(found.unwrap(), before);
}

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
