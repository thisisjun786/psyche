// SPDX-License-Identifier: AGPL-3.0-only
#![cfg(any(target_os = "linux", target_os = "macos"))]

#[path = "../src/idle.rs"]
#[allow(dead_code)]
mod idle;
#[path = "../src/process.rs"]
#[allow(dead_code)] // Each test uses part of this module.
mod process;
#[path = "../src/tree.rs"]
mod tree;

#[cfg(target_os = "macos")]
#[path = "workers/detached.rs"]
mod detached;
#[path = "workers/kept.rs"]
mod kept;

use process::Process;
use psys_tools::{
    Access, CLEANUP_UNCONFIRMED, Kept, SEARCH_URL, TOOL_FAILED, catalog, excerpt, output, searches,
    stencil,
};
use serde_json::json;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

fn gated(
    worker: &Path,
    root: &Path,
    name: &str,
    args: &str,
    access: Access,
    search: &[(&str, &str)],
    kept: &Kept,
) -> std::io::Result<Process> {
    let command = std::process::Command::new(worker);
    let start = process::Start {
        command,
        prepare: &|_| (),
    };
    Process::gated(start, root, name, args, access, search, kept)
}

struct Session(PathBuf);

impl Session {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "worker-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn gate(&self, name: &str, args: serde_json::Value) -> Process {
        self.with(Access::Session, name, args)
    }

    fn with(&self, access: Access, name: &str, args: serde_json::Value) -> Process {
        gated(
            Path::new(env!("CARGO_BIN_EXE_psyche-worker")),
            &self.0,
            name,
            &args.to_string(),
            access,
            &[],
            &Kept::default(),
        )
        .unwrap()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn finish(worker: &mut Process) -> String {
    let until = Instant::now() + Duration::from_secs(8);
    loop {
        if let Some(text) = worker.poll().unwrap() {
            return text;
        }
        assert!(Instant::now() < until, "worker failed to exit");
    }
}

#[test]
fn byte_cuts_come_from_the_worker_and_end_on_complete_characters() {
    use psys_tools::output::MAX_BYTES;
    let session = Session::new();
    let file = session.0.join("text");
    let notice = format!("[Partial output: {MAX_BYTES}-byte limit reached]");
    let reserve = notice.len()
        + " [remainder of line omitted]".len()
        + format!("[next offset: {}]\n", usize::MAX).len();
    let mut data = "x".repeat(MAX_BYTES - reserve - 1);
    data.push('日');
    data.push_str(&"x".repeat(MAX_BYTES - data.len() - 1));
    data.push('日');
    fs::write(&file, &data).unwrap();
    let mut worker = session.gate("read", json!({"path":"text"}));
    worker.release().unwrap();
    let text = finish(&mut worker);
    assert_eq!(
        text.split_once('\n').unwrap().1,
        &data[..MAX_BYTES - reserve - 1]
    );
    assert!(!worker.interrupted && !worker.failed());

    let data = format!("{}\nhit violet日", "x".repeat(MAX_BYTES - 12));
    fs::write(&file, data).unwrap();
    let mut worker = session.gate("grep", json!({"path":"text","pattern":"hit"}));
    worker.release().unwrap();
    let text = finish(&mut worker);
    assert_eq!(text, format!("{notice}\ntext:2:hit violet"));
    assert!(!worker.interrupted && !worker.failed());

    // The same bytes are ordinary data when read without a cap.
    fs::write(&file, &text).unwrap();
    let mut worker = session.gate("read", json!({"path":"text"}));
    worker.release().unwrap();
    assert_eq!(finish(&mut worker), text);
    let mut worker = session.gate("read", json!({"path":"text","limit":1}));
    worker.release().unwrap();
    assert!(finish(&mut worker).ends_with("[next offset: 2]"));
    let mut worker = session.gate("shell", json!({"command":"cat text; exit 7"}));
    worker.release().unwrap();
    assert_eq!(finish(&mut worker), format!("{text}\n[exit status: 7]"));
    assert!(worker.failed());
}

#[test]
fn empty_successes_explain_what_was_empty() {
    let session = Session::new();
    for (name, args, expected) in [
        ("shell", json!({"command":":"}), "(no output)"),
        ("find", json!({"pattern":"absent"}), "No matching paths."),
        ("grep", json!({"pattern":"absent"}), "No matching lines."),
        ("ls", json!({}), "Empty directory."),
        (
            "shell",
            json!({"command":"printf ' '"}),
            " \n[exit status: 0]",
        ),
    ] {
        let mut worker = session.gate(name, args);
        worker.release().unwrap();
        assert_eq!(finish(&mut worker), expected, "{name}");
        assert!(!worker.failed());
    }
}

#[test]
fn no_release_no_write_and_wrong_identity_cannot_stop() {
    let session = Session::new();
    let args = json!({"path":"a","content":"ok"});
    let mut worker = session.gate("write", args.clone());
    let pid = worker.pid();
    assert!(tree::stop(pid, worker.start + 1, &worker.nonce).is_err());
    assert!(tree::stop(pid, worker.start, "wrong").is_err());
    assert!(tree::inspect(pid, worker.start, &worker.nonce).unwrap());
    assert!(tree::survivors(pid, worker.start, &worker.nonce).is_err());
    worker.interrupt("Stopped").unwrap();
    assert!(!session.0.join("a").exists());
    let mut worker = session.gate("write", args);
    worker.release().unwrap();
    assert!(worker.release().is_err());
    assert_eq!(finish(&mut worker), "Wrote 2 bytes to a");
    assert_eq!(fs::read(session.0.join("a")).unwrap(), b"ok");
}

#[test]
fn torn_release_after_valid_json_cannot_publish() {
    use std::process::{Command, Stdio};
    let session = Session::new();
    let mut child = Command::new(env!("CARGO_BIN_EXE_psyche-worker"))
        .current_dir(&session.0)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"\0\0\0\x05write{\"path\":\"effect\",\"content\":\"oops\"}\n")
        .unwrap();
    assert!(!child.wait().unwrap().success());
    assert!(!session.0.join("effect").exists());
}

#[test]
fn oversized_arguments_are_refused_without_a_write() {
    let session = Session::new();
    let mut worker = session.gate(
        "write",
        json!({
            "path":"effect","content":"a".repeat(psys_tools::output::MAX_BYTES)
        }),
    );
    worker.release().unwrap();
    assert!(finish(&mut worker).contains("arguments exceed"));
    assert!(worker.failed());
    assert!(!session.0.join("effect").exists());
}

#[test]
fn reads_overlap_while_writes_are_serialized() {
    let session = Session::new();
    fs::write(session.0.join("file"), "before").unwrap();
    let lock = fs::File::open(&session.0).unwrap();
    lock.lock().unwrap();
    let mut write = session.gate("write", json!({"path":"file","content":"after"}));
    let mut read = session.gate("read", json!({"path":"file"}));
    let mut grep = session.gate("grep", json!({"pattern":"before"}));
    for worker in [&mut write, &mut read, &mut grep] {
        worker.release().unwrap();
    }
    assert_eq!(finish(&mut grep), "file:1:before");
    assert_eq!(finish(&mut read), "before");
    assert_eq!(write.poll().unwrap(), None);
    drop(lock);
    assert_eq!(finish(&mut write), "Wrote 5 bytes to file");
}

fn assert_reaped(pid: u32) {
    let end = Instant::now() + Duration::from_secs(1);
    loop {
        match tree::started(pid) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(e) if cfg!(target_os = "macos") && e.raw_os_error() == Some(libc::ESRCH) => return,
            Err(e) => panic!("cannot check PID {pid}: {e}"),
            Ok(_) => assert!(Instant::now() < end, "PID {pid} survived"),
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn interrupt_tree(detach: bool, stop: bool) {
    let session = Session::new();
    let prefix = if detach {
        r#"python3 -c 'import os, sys; os.setsid(); os.execv(sys.argv[1], sys.argv[1:])' "#
    } else {
        ""
    };
    let command = format!(
        r#"echo $$ > child
           {prefix}/bin/sh -c 'trap "" TERM; echo $$; echo $$ > grandchild; : > ready; exec sleep 20' &
           wait"#
    );
    let timeout = if stop { 30 } else { 1 };
    let mut worker = session.gate("shell", json!({"command":command,"timeout":timeout}));
    worker.release().unwrap();
    let end = Instant::now() + Duration::from_secs(5);
    while !session.0.join("ready").exists() {
        assert_eq!(worker.poll().unwrap(), None);
        assert!(Instant::now() < end, "grandchild never started");
    }
    let [child, grandchild] = ["child", "grandchild"].map(|file| {
        let text = fs::read_to_string(session.0.join(file)).unwrap();
        let pid = text.trim().parse::<u32>().unwrap();
        tree::started(pid).unwrap();
        pid
    });
    assert_ne!(child, grandchild);
    let (result, reason) = if stop {
        (
            worker.interrupt("Stopped by user").unwrap(),
            "Stopped by user",
        )
    } else {
        (finish(&mut worker), "Time limit exceeded")
    };
    assert!(
        result.contains(&format!("{reason}. Effects may be partial.")),
        "{result}"
    );
    assert_eq!(result.lines().next().unwrap(), grandchild.to_string());
    assert_reaped(child);
    assert_reaped(grandchild);
    assert!(!tree::inspect(worker.pid(), worker.start, &worker.nonce).unwrap());
}

#[test]
fn timeout_preserves_output_and_reaps_grandchild() {
    interrupt_tree(false, false);
}

#[test]
fn timeout_reaps_detached_grandchild() {
    interrupt_tree(true, false);
}

#[test]
fn stop_preserves_output_and_reaps_attached_and_detached_descendants() {
    interrupt_tree(false, true);
    interrupt_tree(true, true);
}

#[test]
fn a_flood_keeps_both_ends_and_lets_the_command_finish() {
    use psys_tools::output::MAX_BYTES;
    let flood = [
        // Short lines are cut between lines.
        (
            "yes 가나다라마바 | head -n 450000",
            450_000 * 19,
            "가나다라마바\n",
        ),
        // One long line is cut between characters.
        ("yes 가 | head -n 4000000 | tr -d '\\n'", 12_000_000, "가"),
    ];
    for access in [Access::Session, Access::Full] {
        for (command, size, unit) in flood {
            let session = Session::new();
            let command = format!("printf begin; {command}; echo DONE > marker; echo end");
            let mut worker = session.with(access, "shell", json!({"command": command}));
            worker.release().unwrap();
            let text = finish(&mut worker);
            assert!(!worker.interrupted && !worker.failed());
            assert_eq!(fs::read(session.0.join("marker")).unwrap(), b"DONE\n");
            let total = size + "beginend\n".len();
            let end = format!(
                "end\n\n[The command printed {total} bytes. Only the start and the end were kept.]\n[exit status: 0]"
            );
            assert!(text.starts_with(&format!("begin{unit}")) && text.ends_with(&end));
            let (start, rest) = text.split_once("\n[psyche: ").unwrap();
            let (left, rest) = rest
                .split_once(" bytes of output left out here]\n")
                .unwrap();
            let rest = &rest[..rest.len() - end.len() + "end\n".len()];
            assert_eq!(
                start.len() + left.parse::<usize>().unwrap() + rest.len(),
                total
            );
            assert!(start.len() + rest.len() > MAX_BYTES - 10_000);
            assert!(text.len() < MAX_BYTES + 200 && !text.contains('\u{fffd}'));
            assert!(rest.starts_with(unit), "{}", &rest[..30]);
        }
    }
}

#[test]
fn a_flood_without_end_stops_at_the_time_limit() {
    let session = Session::new();
    let mut worker = session.gate("shell", json!({"command":"yes", "timeout":1}));
    worker.release().unwrap();
    let text = finish(&mut worker);
    assert!(text.ends_with("y\n\nTime limit exceeded. Effects may be partial."));
    assert!(text.contains(" bytes of output left out here]\n"));
    assert!(!tree::inspect(worker.pid(), worker.start, &worker.nonce).unwrap());
}

#[test]
fn a_wait_for_the_folder_is_told_and_takes_no_time_from_the_command() {
    let session = Session::new();
    let folder = fs::File::open(&session.0).unwrap();
    folder.lock().unwrap();
    let calls = [
        (
            "shell",
            json!({"command":"sleep 0.5; echo ran", "timeout":1}),
        ),
        ("write", json!({"path":"a","content":"b"})),
    ];
    let mut workers = calls.map(|(tool, args)| session.gate(tool, args));
    for worker in &mut workers {
        worker.quiet_limit(Duration::from_millis(300));
        worker.release().unwrap();
    }
    let end = Instant::now() + Duration::from_millis(1500);
    while Instant::now() < end {
        for worker in &mut workers {
            assert_eq!(worker.poll().unwrap(), None);
        }
    }
    for worker in &workers {
        assert_eq!(worker.live.text(99), format!("{}\n", catalog::WAITING));
    }
    folder.unlock().unwrap();
    assert_eq!(finish(&mut workers[0]), "ran\n\n[exit status: 0]");
    assert_eq!(finish(&mut workers[1]), "Wrote 1 bytes to a");
}

#[test]
fn a_call_stopped_while_it_waits_for_the_folder_did_nothing() {
    let session = Session::new();
    let folder = fs::File::open(&session.0).unwrap();
    folder.lock().unwrap();
    let mut worker = session.gate("shell", json!({"command":"touch made"}));
    worker.release().unwrap();
    let end = Instant::now() + Duration::from_millis(500);
    while Instant::now() < end {
        assert_eq!(worker.poll().unwrap(), None);
    }
    worker.interrupt("Stopped by user").unwrap();
    folder.unlock().unwrap();
    assert!(!tree::inspect(worker.pid(), worker.start, &worker.nonce).unwrap());
    assert!(!session.0.join("made").exists());
}

#[test]
fn a_host_that_dies_frees_the_folder_while_its_command_goes_on() {
    const FOLDER: &str = "PSYCHE_TEST_DYING_HOST";
    if let Some(folder) = std::env::var_os(FOLDER) {
        // The host, in a process of its own. It ends without stopping anything.
        let session = Session(folder.into());
        let command = "touch ready; while [ ! -e finish ]; do sleep 0.02; done; touch effect";
        let mut worker = session.gate("shell", json!({"command":command}));
        worker.release().unwrap();
        while !session.0.join("ready").exists() {
            assert_eq!(worker.poll().unwrap(), None);
        }
        std::process::exit(0);
    }
    let session = Session::new();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "a_host_that_dies_frees_the_folder_while_its_command_goes_on",
        ])
        .env(FOLDER, &session.0)
        .status()
        .unwrap();
    assert!(status.success() && session.0.join("ready").exists());
    let end = Instant::now() + Duration::from_secs(5);
    let folder = fs::File::open(&session.0).unwrap();
    while folder.try_lock().is_err() {
        assert!(Instant::now() < end, "the folder stays locked");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!session.0.join("effect").exists());
    fs::write(session.0.join("finish"), "").unwrap();
    while !session.0.join("effect").exists() {
        assert!(Instant::now() < end, "the command ended with its host");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn longer_deadline_allows_command_to_finish() {
    let session = Session::new();
    let mut worker = session.gate(
        "shell",
        json!({"command":"sleep 2 && printf done","timeout":121}),
    );
    worker.release().unwrap();
    assert_eq!(finish(&mut worker), "done\n[exit status: 0]");
    assert!(!worker.failed());
}

#[test]
fn human_stop_and_cut_preserve_output() {
    for reason in ["Stopped by user", "Cut"] {
        let session = Session::new();
        let mut worker = session.gate(
            "shell",
            json!({
                "command":"printf early; printf diagnostic >&2; printf ok > ready; sleep 20; printf late > effect"
            }),
        );
        worker.release().unwrap();
        let end = Instant::now() + Duration::from_secs(5);
        while !session.0.join("ready").exists() {
            assert_eq!(worker.poll().unwrap(), None);
            assert!(Instant::now() < end);
        }
        let text = worker.interrupt(reason).unwrap();
        assert!(text.starts_with("earlydiagnostic"), "{text}");
        assert!(text.ends_with(&format!("{reason}. Effects may be partial.")));
        assert!(!tree::inspect(worker.pid(), worker.start, &worker.nonce).unwrap());
        assert!(!session.0.join("effect").try_exists().unwrap());
    }
}

#[test]
fn default_shell_inherits_environment_without_host_credentials() {
    const CHILD: &str = "PSYCHE_TEST_SHELL_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "default_shell_inherits_environment_without_host_credentials",
            ])
            .env(CHILD, "1")
            .env("WORKER_TEST_VALUE", "synthetic value")
            .env("ICARUS_API_KEY", "synthetic-key")
            .env("ICARUS_BASE_URL", "https://example.invalid")
            .env("PSYCHE_SEAT_POSTGRES", "synthetic-seat-marker")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let session = Session::new();
    let command = r#"env /bin/sh -c '
        test "$WORKER_TEST_VALUE" = "synthetic value" &&
        test -z "${ICARUS_API_KEY+x}" &&
        test -z "${ICARUS_BASE_URL+x}" &&
        test -z "${PSYCHE_SEAT_POSTGRES+x}" &&
        printf clean'"#;
    let mut worker = session.gate("shell", json!({"command":command}));
    worker.release().unwrap();
    assert_eq!(finish(&mut worker), "clean\n[exit status: 0]");
    assert!(!worker.failed());
}

#[test]
fn default_shell_runs_available_development_tools() {
    let session = Session::new();
    for tool in ["git", "cargo", "python3", "node", "make"] {
        let available = std::process::Command::new(tool)
            .current_dir(&session.0)
            .arg("--version")
            .output()
            .is_ok_and(|output| output.status.success());
        if available {
            let command = format!("{tool} --version >/dev/null 2>&1 && printf ok");
            let mut worker = session.gate("shell", json!({"command":command}));
            worker.release().unwrap();
            assert_eq!(finish(&mut worker), "ok\n[exit status: 0]", "{tool}");
            assert!(!worker.failed());
        }
    }
}

#[test]
fn foreground_exit_ends_background_server_and_preserves_status() {
    for status in [0, 7] {
        let session = Session::new();
        let command = format!("sleep 30 & echo $! > server; printf done; exit {status}");
        let mut worker = session.gate("shell", json!({"command":command}));
        let start = Instant::now();
        worker.release().unwrap();
        let text = finish(&mut worker);
        assert!(start.elapsed() < Duration::from_secs(5));
        assert!(text.starts_with("done"), "{text}");
        assert!(text.contains(&format!("[exit status: {status}]")), "{text}");
        assert!(text.contains("Background processes ended."), "{text}");
        assert_eq!(worker.failed(), status != 0);
        let pid = fs::read_to_string(session.0.join("server")).unwrap();
        assert_reaped(pid.trim().parse().unwrap());
    }
}

#[test]
fn explicit_confinement_restricts_writes_or_refuses_to_launch() {
    let session = Session::new();
    let root = session.0.join("root");
    fs::create_dir(&root).unwrap();
    let args = json!({"command":"printf ok > inside && printf bad > ../outside"});
    let mut worker = gated(
        Path::new(env!("CARGO_BIN_EXE_psyche-worker")),
        &root,
        "shell",
        &args.to_string(),
        Access::Confined,
        &[],
        &Kept::default(),
    )
    .unwrap();
    worker.release().unwrap();
    let text = finish(&mut worker);
    assert!(worker.failed(), "{text}");
    assert!(!session.0.join("outside").try_exists().unwrap());
    #[cfg(all(
        target_os = "linux",
        target_arch = "x86_64",
        target_pointer_width = "64"
    ))]
    // SAFETY: this ABI version query reads no user memory.
    let supported = unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            std::ptr::null::<u8>(),
            0,
            1,
        ) >= 6
    };
    #[cfg(not(all(
        target_os = "linux",
        target_arch = "x86_64",
        target_pointer_width = "64"
    )))]
    let supported = cfg!(target_os = "macos");
    if supported {
        assert_eq!(fs::read(root.join("inside")).unwrap(), b"ok");
        assert!(text.contains("[exit status:"), "{text}");
    } else {
        assert!(
            text.starts_with("Tool refused: shell confinement"),
            "{text}"
        );
        assert!(!root.join("inside").try_exists().unwrap());
    }
}

#[cfg(target_os = "macos")]
#[test]
fn confined_shell_and_children_stay_in_the_session() {
    let session = Session::new();
    let root = session
        .0
        .join("a session with \"quotes\" (and parentheses)");
    fs::create_dir(&root).unwrap();
    fs::write(session.0.join("outside"), "private").unwrap();
    std::os::unix::fs::symlink("../outside", root.join("link")).unwrap();
    let command = "printf ok > inside && cat inside | cat > copy && \
                   /bin/sh -c 'cat copy && ! cat ../outside && ! cat link' && \
                   ! (printf bad > link) && ! ls .. && ! /usr/bin/curl --version && \
                   ! (kill -0 $PPID) && printf done || exit 1; \
                   sleep 30 & echo $! > server";
    let mut worker = gated(
        Path::new(env!("CARGO_BIN_EXE_psyche-worker")),
        &root,
        "shell",
        &json!({"command": command}).to_string(),
        Access::Confined,
        &[],
        &Kept::default(),
    )
    .unwrap();
    worker.release().unwrap();
    let text = finish(&mut worker);
    assert!(!worker.failed(), "{text}");
    assert!(text.contains("done"), "{text}");
    assert!(text.contains("Background processes ended."), "{text}");
    let pid = fs::read_to_string(root.join("server")).unwrap();
    assert_reaped(pid.trim().parse().unwrap());
    assert_eq!(fs::read(root.join("copy")).unwrap(), b"ok");
    assert_eq!(fs::read(session.0.join("outside")).unwrap(), b"private");
}

#[test]
fn failure_is_independent_of_output_text() {
    let session = Session::new();
    for (name, args, prefix) in [
        ("edit", json!({}), "Tool refused: invalid edit arguments"),
        (
            "read",
            json!({"path":"missing.txt"}),
            "Tool refused: missing.txt",
        ),
    ] {
        let mut worker = session.gate(name, args);
        worker.release().unwrap();
        let text = finish(&mut worker);
        assert!(text.starts_with(prefix), "{text}");
        assert!(worker.failed());
    }
    for status in [0, 9] {
        let command = format!("printf 'Tool refused: example'; exit {status}");
        let mut worker = session.gate("shell", json!({"command":command}));
        worker.release().unwrap();
        assert_eq!(
            finish(&mut worker),
            format!("Tool refused: example\n[exit status: {status}]")
        );
        assert_eq!(worker.failed(), status != 0);
    }
}

#[test]
fn stable_script_with_errors_and_a_disjoint_edit() {
    let session = Session::new();
    for (name, args, expected) in [
        (
            "write",
            json!({"path":"a/b","content":"one two"}),
            "Wrote 7 bytes to a/b",
        ),
        (
            "edit",
            json!({"path":"a/b","edits":[{"oldText":"one","newText":"two"},{"oldText":"two","newText":"one"}]}),
            "Applied 2 edits to a/b",
        ),
        ("find", json!({"pattern":"b"}), "a/b"),
        ("ls", json!({}), "a/"),
        ("grep", json!({"pattern":"two"}), "a/b:1:two one"),
        ("read", json!({"path":"a/b"}), "two one"),
        ("unavailable", json!({}), "Tool refused: not available now"),
        (
            "write",
            json!({"path":"../x","content":"bad"}),
            "Tool refused: ../x: parent traversal is forbidden",
        ),
        ("read", json!({"path":"a/b"}), "two one"),
    ] {
        let mut worker = session.gate(name, args);
        worker.release().unwrap();
        assert_eq!(finish(&mut worker), expected);
    }
}

#[test]
fn catalog_survives_restart_and_unavailable_calls() {
    use psys_tools::catalog::catalog;
    const CHILD: &str = "PSYCHE_TEST_CATALOG_CHILD";
    if std::env::var_os(CHILD).is_some() {
        let session = Session::new();
        let mut worker = session.gate("unavailable", json!({}));
        worker.release().unwrap();
        assert_eq!(finish(&mut worker), "Tool refused: not available now");
        let mut previous: serde_json::Value =
            serde_json::from_slice(&fs::read("opening.json").unwrap()).unwrap();
        // A tools-only build reads JSON objects in key order. Other hosts
        // can enable insertion order through an unrelated dependency.
        previous.sort_all_objects();
        let reopened = serde_json::to_vec(&catalog()).unwrap();
        assert_eq!(reopened, serde_json::to_vec(&previous).unwrap());
        assert_eq!(reopened, fs::read("opening.json").unwrap());
        return;
    }
    let session = Session::new();
    fs::write(
        session.0.join("opening.json"),
        serde_json::to_vec(&catalog()).unwrap(),
    )
    .unwrap();
    let result = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "catalog_survives_restart_and_unavailable_calls"])
        .current_dir(&session.0)
        .env(CHILD, "1")
        .status()
        .unwrap();
    assert!(result.success());
}

#[test]
fn catalog_edit_preserves_unmatched_text() {
    let session = Session::new();
    fs::write(session.0.join("plan.txt"), "red fox").unwrap();
    let mut worker = session.gate(
        "edit",
        json!({
            "path":"plan.txt","edits":[{"oldText":"red","newText":"blue"}]
        }),
    );
    worker.release().unwrap();
    assert_eq!(finish(&mut worker), "Applied 1 edits to plan.txt");
    assert_eq!(fs::read(session.0.join("plan.txt")).unwrap(), b"blue fox");
}

#[test]
fn an_incompatible_worker_never_gets_the_request() {
    use std::os::unix::fs::PermissionsExt;
    let version = env!("CARGO_PKG_VERSION");
    let build = psys_tools::catalog::BUILD;
    assert!(build.len() == 16 && build.bytes().all(|b| b.is_ascii_hexdigit()));
    let own = format!("psyche-worker/3 {version} {build}");
    assert_eq!(catalog::WORKER_HELLO, format!("{own}\n").as_bytes());
    for (greeting, old) in [
        ("psyche-worker/1 0.0.0".to_owned(), true),
        // Programs of the same version, from before a build had a name and after.
        (format!("psyche-worker/2 {version}"), true),
        (format!("psyche-worker/3 {version}"), true),
        (own.replace(build, "0000000000000000"), true),
        ("hello".to_owned(), false),
    ] {
        let session = Session::new();
        let path = session.0.join("old-worker");
        let worker = format!("#!/bin/sh\nprintf '{greeting}\\n' >&2\ncat > received\n");
        fs::write(&path, worker).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        let result = gated(
            &path,
            &session.0,
            "shell",
            r#"{"command":"echo work"}"#,
            Access::Session,
            &[],
            &Kept::default(),
        );
        let error = result.err().expect("launched an incompatible worker");
        let error = error.to_string();
        assert_eq!(error.contains("from another build"), old, "{error}");
        assert!(error.contains("Install both") && error.contains(build));
        let received = fs::read(session.0.join("received")).unwrap_or_default();
        assert!(received.is_empty(), "{greeting}");
    }
}

fn run(session: &Session, access: Access, name: &str, args: serde_json::Value) -> (String, bool) {
    let mut worker = session.with(access, name, args);
    worker.release().unwrap();
    let text = finish(&mut worker);
    (text, worker.failed())
}

#[test]
fn full_access_runs_ordinary_programs_and_changes_modes() {
    let session = Session::new();
    // Confinement denies each of these. The script must never be skipped.
    let command = "printf '#!/bin/sh\\necho ran\\n' > tool.sh && chmod +x tool.sh && ./tool.sh && \
                   python3 -c 'print(6*7)' && git init -q . && git status --short && \
                   openssl version && [ -r /etc/passwd ] && head -c 1 /etc/passwd >/dev/null";
    let (text, failed) = run(&session, Access::Full, "shell", json!({"command": command}));
    assert!(!failed, "{text}");
    assert!(text.contains("ran\n42\n"), "{text}");
    if catalog::full_shell().ends_with("bash") {
        let bash = json!({"command": "a=(one two); [[ ${a[1]} == two ]]"});
        assert!(!run(&session, Access::Full, "shell", bash).1);
    }
    let (text, failed) = run(
        &session,
        Access::Full,
        "shell",
        json!({"command": "./missing-program"}),
    );
    assert!(failed, "{text}");
}

#[test]
fn a_pipeline_reports_the_failure_its_last_stage_would_hide() {
    if !catalog::full_shell().ends_with("bash") {
        return;
    }
    let session = Session::new();
    for access in [Access::Session, Access::Full] {
        let shell = |command: &str| run(&session, access, "shell", json!({"command": command}));
        let (text, failed) = shell("(echo one; exit 101) 2>&1 | tail -n 5");
        assert!(failed, "{text}");
        assert_eq!(
            text,
            "one\n\n[pipeline exit statuses: 101 0]\n[exit status: 101]"
        );
        // Readers that stop early, empty searches and handled failures.
        for command in [
            "yes | head -n 5",
            "echo a | grep b | wc -l",
            "false | cat || true",
        ] {
            let (text, failed) = shell(command);
            assert!(!failed && !text.contains("pipeline"), "{command}: {text}");
        }
    }
}

#[test]
fn output_about_a_denied_permission_does_not_fail_a_command_that_exits_zero() {
    let session = Session::new();
    let command = "echo 'open: Permission denied'; echo 'kill: Operation not permitted'";
    for access in [Access::Session, Access::Full, Access::Confined] {
        // The confined shell needs native x86-64 on Linux.
        if access == Access::Confined && !cfg!(any(target_os = "macos", target_arch = "x86_64")) {
            continue;
        }
        let (text, failed) = run(&session, access, "shell", json!({"command": command}));
        assert!(!failed, "{access:?}: {text}");
        assert!(text.contains("open: Permission denied\n"), "{text}");
        let failing = json!({"command": format!("{command}; exit 1")});
        assert!(run(&session, access, "shell", failing).1);
    }
}

#[test]
fn full_access_connects_to_a_socket() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let command =
        format!("python3 -c 'import socket; socket.create_connection((\"127.0.0.1\", {port}), 5)'");
    let session = Session::new();
    let (text, failed) = run(&session, Access::Full, "shell", json!({"command": command}));
    assert!(!failed, "{text}");
}

#[test]
fn stopping_a_full_access_shell_leaves_no_process() {
    let session = Session::new();
    let command = "sleep 60 & echo $! > child; (sleep 60 & echo $! > nested; wait) & \
                   while [ ! -s nested ]; do sleep 0.01; done; touch ready; wait";
    let mut worker = session.with(Access::Full, "shell", json!({"command": command}));
    worker.release().unwrap();
    let until = Instant::now() + Duration::from_secs(10);
    while !session.0.join("ready").exists() {
        assert!(Instant::now() < until);
        assert!(worker.poll().unwrap().is_none());
    }
    worker.interrupt("Stopped").unwrap();
    for name in ["child", "nested"] {
        let pid = fs::read_to_string(session.0.join(name)).unwrap();
        assert_reaped(pid.trim().parse().unwrap());
    }
}

#[test]
fn full_access_timeout_ends_the_tree() {
    let session = Session::new();
    let args = json!({"command": "sleep 60 & echo $! > child; wait", "timeout": 1});
    let start = Instant::now();
    let mut worker = session.with(Access::Full, "shell", args);
    worker.release().unwrap();
    finish(&mut worker);
    assert!(worker.interrupted && start.elapsed() < Duration::from_secs(10));
    let pid = fs::read_to_string(session.0.join("child")).unwrap();
    assert_reaped(pid.trim().parse().unwrap());
}

#[test]
fn absolute_paths_stay_inside_unless_access_is_full() {
    let session = Session::new();
    let root = session.0.canonicalize().unwrap();
    let work = Session(root.join("work"));
    fs::create_dir(&work.0).unwrap();
    let inside = work.0.join("src/new.txt");
    let outside = root.join("outside.txt");
    fs::write(&outside, "secret").unwrap();
    std::os::unix::fs::symlink(&outside, work.0.join("link")).unwrap();
    for access in [Access::Confined, Access::Session, Access::Full] {
        let call = |name, args| run(&work, access, name, args);
        let (text, failed) = call("write", json!({"path": inside, "content": "one\ntwo\n"}));
        assert!(!failed, "{text}");
        let edits = json!([{"oldText": "two", "newText": "three"}]);
        assert!(!call("edit", json!({"path": inside, "edits": edits})).1);
        assert_eq!(call("read", json!({"path": inside})).0, "one\nthree\n");
        assert!(call("ls", json!({"path": work.0})).0.contains("src/"));
        assert!(
            call("grep", json!({"path": work.0, "pattern": "^thr"}))
                .0
                .ends_with("new.txt:2:three")
        );
        let full = access == Access::Full;
        for path in [json!(outside), json!("../outside.txt"), json!("link")] {
            let (text, failed) = call("read", json!({"path": path}));
            assert_eq!(failed, !full, "{path} {text}");
            assert_eq!(text.contains("secret"), full);
        }
        let sibling = format!("{}-other/file", work.0.display());
        if !full {
            assert!(
                call("read", json!({"path": sibling}))
                    .0
                    .contains("outside the session")
            );
            assert!(call("write", json!({"path": outside, "content": "x"})).1);
            assert!(call("ls", json!({"path": "/"})).1);
        }
    }
    assert_eq!(fs::read_to_string(&outside).unwrap(), "secret");
    // Writing through a link changes its target and keeps the link.
    let (text, failed) = run(
        &work,
        Access::Full,
        "write",
        json!({"path": "link", "content": "new"}),
    );
    assert!(!failed, "{text}");
    assert_eq!(fs::read_to_string(&outside).unwrap(), "new");
    assert!(work.0.join("link").is_symlink());
    let (text, _) = run(
        &work,
        Access::Full,
        "find",
        json!({"path": root, "pattern": "outside"}),
    );
    assert_eq!(text, outside.to_str().unwrap());
    let (text, failed) = run(&work, Access::Full, "ls", json!({"path": "/"}));
    assert!(!failed && text.contains("usr/"), "{text}");
    drop(work);
}

#[test]
fn new_files_follow_the_umask_and_replacements_keep_their_mode() {
    use std::os::unix::fs::PermissionsExt;
    let session = Session::new();
    let mode = |name: &str| {
        fs::metadata(session.0.join(name))
            .unwrap()
            .permissions()
            .mode()
            & 0o777
    };
    fs::write(session.0.join("plain"), "").unwrap();
    fs::create_dir(session.0.join("dir")).unwrap();
    for access in [Access::Confined, Access::Full] {
        let path = format!("new-{access:?}/file");
        let args = json!({"path": path, "content": "x"});
        assert!(!run(&session, access, "write", args.clone()).1);
        assert_eq!(mode(&path), mode("plain"));
        assert_eq!(mode(path.split('/').next().unwrap()), mode("dir"));
        for bits in [0o755, 0o600] {
            let file = session.0.join(&path);
            fs::set_permissions(file, fs::Permissions::from_mode(bits)).unwrap();
            assert!(!run(&session, access, "write", args.clone()).1);
            assert_eq!(mode(&path), bits);
        }
    }
}

#[test]
fn a_failed_match_names_the_edit_and_the_closest_line() {
    let session = Session::new();
    fs::write(
        session.0.join("f.rs"),
        "fn main() {\n    let total = 1;\n    print(total);\n}\nfn main() {\n}\n",
    )
    .unwrap();
    let edit = |old: &str| {
        let edits = json!([
            {"oldText": "print(total)", "newText": "show(total)"},
            {"oldText": old, "newText": "x"}
        ]);
        let (text, failed) = run(
            &session,
            Access::Session,
            "edit",
            json!({"path": "f.rs", "edits": edits}),
        );
        assert!(failed);
        text
    };
    let text = edit("fn main() {\n    let total = 2;");
    assert!(text.contains("edits[1].oldText: no match"), "{text}");
    assert!(
        text.contains("line 2:") && text.contains("\n2:     let total = 1;"),
        "{text}"
    );
    assert!(edit("  let total = 1;\n  print(total);").contains("Only whitespace differs"));
    assert!(edit("qqqqqqqqqqqq").contains("No similar text"));
    let text = edit("fn main() {");
    assert!(
        text.contains("edits[1].oldText: match is not unique"),
        "{text}"
    );
    assert!(text.contains("lines 1 and 5"), "{text}");
}

/// Ends one detached process, even when an assertion fails first.
struct Daemon(u32);

impl Daemon {
    fn alive(&self) -> bool {
        // SAFETY: signal zero only queries this test's own process.
        unsafe { libc::kill(self.0 as i32, 0) == 0 }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        // SAFETY: the process belongs to this test and was last seen alive.
        unsafe { libc::kill(self.0 as i32, libc::SIGKILL) };
    }
}

#[test]
fn a_detached_server_outlives_only_a_full_access_command_that_finishes() {
    let session = Session::new();
    let server = "import os, sys, time\nif sys.argv[1] == 'session': os.setsid()\nopen('pid', 'w').write(str(os.getpid()))\ntime.sleep(60)\n";
    fs::write(session.0.join("server.py"), server).unwrap();
    let ready = "while [ ! -s pid ]; do sleep 0.01; done; echo started";
    // The second kind keeps the command's own output pipe open.
    let starts = [
        "nohup python3 server.py stay > log 2>&1 &",
        "python3 server.py session &",
    ];
    let pid = || {
        let text = fs::read_to_string(session.0.join("pid")).unwrap();
        fs::remove_file(session.0.join("pid")).unwrap();
        text.parse::<u32>().unwrap()
    };
    for start in starts {
        let args = json!({"command": format!("sleep 60 & echo $! > job; {start} {ready}")});
        let begun = Instant::now();
        let (text, failed) = run(&session, Access::Full, "shell", args.clone());
        let daemon = Daemon(pid());
        assert!(!failed && text.starts_with("started\n"), "{text}");
        assert!(text.contains("Detached processes keep running."), "{text}");
        assert!(begun.elapsed() < Duration::from_secs(8));
        assert!(daemon.alive(), "{start}");
        // An ordinary job still ends with its command.
        let job = fs::read_to_string(session.0.join("job")).unwrap();
        assert_reaped(job.trim().parse().unwrap());
        // A later call neither waits for the server nor ends it.
        let (text, failed) = run(
            &session,
            Access::Full,
            "shell",
            json!({"command": "echo ok"}),
        );
        assert!(!failed && text.starts_with("ok"), "{text}");
        assert!(daemon.alive(), "{start}");
        let id = daemon.0;
        drop(daemon);
        assert_reaped(id);

        // Any other mode ends the same server with the command.
        let (text, _) = run(&session, Access::Session, "shell", args);
        assert!(text.contains("Background processes ended."), "{text}");
        assert_reaped(pid());

        // So does a time limit, even with full access.
        let args = json!({"command": format!("{start} {ready}; sleep 60"), "timeout": 2});
        let mut worker = session.with(Access::Full, "shell", args);
        worker.release().unwrap();
        finish(&mut worker);
        assert!(worker.interrupted);
        assert_reaped(pid());
    }
}

#[test]
fn a_job_that_detaches_after_its_shell_exits_is_kept() {
    let session = Session::new();
    let script = "import os, time; open('pid', 'w').write(str(os.getpid())); time.sleep(0.1); os.setsid(); time.sleep(60)";
    let command = format!("python3 -c \"{script}\" > /dev/null 2>&1 &");
    let (text, failed) = run(&session, Access::Full, "shell", json!({"command": command}));
    assert!(
        !failed && text.contains("Detached processes keep running."),
        "{text}"
    );
    let pid = fs::read_to_string(session.0.join("pid")).unwrap();
    assert!(Daemon(pid.parse().unwrap()).alive());
}

#[test]
fn a_write_through_a_linked_folder_reaches_the_file_its_link_names() {
    use std::os::unix::fs::symlink;
    let session = Session::new();
    let root = &session.0;
    fs::create_dir_all(root.join("real/deep")).unwrap();
    symlink("real/deep", root.join("folder")).unwrap();
    // From real/deep this names real/target, not the target beside `folder`.
    symlink("../target", root.join("real/deep/link")).unwrap();
    fs::write(root.join("target"), "untouched").unwrap();
    fs::write(root.join("real/target"), "old").unwrap();
    let args = json!({"path": "folder/link", "content": "new"});
    let (text, failed) = run(&session, Access::Full, "write", args);
    assert!(!failed, "{text}");
    assert_eq!(
        fs::read_to_string(root.join("target")).unwrap(),
        "untouched"
    );
    assert_eq!(fs::read_to_string(root.join("real/target")).unwrap(), "new");
    assert!(root.join("real/deep/link").is_symlink());
}

#[test]
fn a_full_access_result_keeps_everything_written_before_the_exit() {
    let session = Session::new();
    // The detached process still holds the pipe, so there is no end of file.
    let command = "python3 -c 'import os, time; os.setsid(); open(\"pid\", \"w\").write(str(os.getpid())); time.sleep(60)' & \
                   while [ ! -s pid ]; do sleep 0.01; done; head -c 60000 /dev/zero | tr '\\0' z; printf end";
    let mut worker = session.with(Access::Full, "shell", json!({"command": command}));
    worker.release().unwrap();
    let until = Instant::now() + Duration::from_secs(10);
    while worker.child.try_wait().unwrap().is_none() {
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(5));
    }
    let text = finish(&mut worker);
    let pid = fs::read_to_string(session.0.join("pid")).unwrap();
    let daemon = Daemon(pid.parse().unwrap());
    assert!(daemon.alive() && !worker.failed());
    assert_eq!(text.matches('z').count(), 60_000);
    assert!(text.contains("zend\n[exit status: 0]"));
}

/// A search service on this computer. It answers one request with `body` and
/// returns that request.
fn service(body: &'static str) -> (String, std::thread::JoinHandle<String>) {
    use std::io::Read;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "http://{}/search?key=host-key",
        listener.local_addr().unwrap()
    );
    let served = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            let mut byte = [0];
            stream.read_exact(&mut byte).unwrap();
            request.push(byte[0]);
        }
        let head = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
            body.len()
        );
        stream.write_all((head + body).as_bytes()).unwrap();
        String::from_utf8(request).unwrap()
    });
    (url, served)
}

fn look_up(session: &Session, name: &str, args: serde_json::Value, search: &str) -> (String, bool) {
    look_up_with(session, name, args, &[(SEARCH_URL, search)])
}

fn look_up_with(
    session: &Session,
    name: &str,
    args: serde_json::Value,
    search: &[(&str, &str)],
) -> (String, bool) {
    let mut worker = gated(
        Path::new(env!("CARGO_BIN_EXE_psyche-worker")),
        &session.0,
        name,
        &args.to_string(),
        Access::Confined,
        search,
        &Kept::default(),
    )
    .unwrap();
    worker.release().unwrap();
    let text = finish(&mut worker);
    (text, worker.failed())
}

#[test]
fn a_search_reads_the_hosts_own_service() {
    let session = Session::new();
    let (url, served) = service(
        r#"{"results":[{"title":"ureq","url":"https://docs.rs/ureq","content":"HTTP\nclient"},{"title":"no address"}]}"#,
    );
    let (text, failed) = look_up(
        &session,
        "web_search",
        json!({"query":"rust http & tls"}),
        &url,
    );
    assert!(!failed);
    assert_eq!(text, "1. ureq\nhttps://docs.rs/ureq\nHTTP client\n\n");
    let request = served.join().unwrap();
    assert!(
        request.starts_with("GET /search?key=host-key&q=rust%20http%20%26%20tls&format=json "),
        "{request}"
    );
    assert!(!request.to_ascii_lowercase().contains("cookie"));

    // A reply that is not a result list is a failure, not an empty list.
    let (url, served) = service(r#"{"error":"quota"}"#);
    let (text, failed) = look_up(&session, "web_search", json!({"query":"rust"}), &url);
    served.join().unwrap();
    assert!(failed && text.contains("unknown reply"), "{text}");
    // Only a lookup learns the address, which can hold a key.
    let (text, _) = look_up(&session, "shell", json!({"command":"env"}), &url);
    assert!(!text.contains("host-key"), "{text}");
}

#[test]
fn a_lookup_reads_a_local_server_and_fails_clearly_without_one() {
    let session = Session::new();
    let (url, served) = service(r#"{"status":"up"}"#);
    let (text, failed) = look_up(&session, "web_fetch", json!({"url": url}), "");
    assert!(!failed && text.contains(r#"{"status":"up"}"#), "{text}");
    served.join().unwrap();

    // The server is gone now.
    let (text, failed) = look_up(&session, "web_fetch", json!({"url": url}), "");
    assert!(failed && text.contains("cannot be reached"), "{text}");
    let (text, failed) = look_up(&session, "web_search", json!({"query":"rust"}), &url);
    assert!(failed, "{text}");
    assert!(text.contains("cannot be reached") && text.contains("continue without the web"));
    assert!(!text.contains("host-key"));
}

#[test]
fn only_a_search_gets_the_key_of_stencil_and_no_result_repeats_it() {
    let session = Session::new();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1/search", listener.local_addr().unwrap());
    let cloud = [
        (stencil::URL, url.as_str()),
        (stencil::KEY, "pass-1234"),
        (excerpt::LONG, "1"),
    ];
    let served = std::thread::spawn(move || {
        use std::io::Read;
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"}") {
            let mut byte = [0];
            stream.read_exact(&mut byte).unwrap();
            request.push(byte[0]);
        }
        let body = r#"{"results":[{"url":"https://a.example/","title":"A","excerpts":["b"]}]}"#;
        let head = format!("HTTP/1.1 200 OK\r\ncontent-length: {}\r\n\r\n", body.len());
        stream.write_all((head + body).as_bytes()).unwrap();
        String::from_utf8(request).unwrap()
    });
    let query = json!({"query":"rust"});
    let (text, failed) = look_up_with(&session, "web_search", query, &cloud);
    assert_eq!(
        (text.as_str(), failed),
        ("1. A\nhttps://a.example/\nb\n\n", false)
    );
    assert!(served.join().unwrap().contains("Bearer pass-1234"));

    let shell = json!({"command":"env"});
    let (text, _) = look_up_with(&session, "shell", shell, &cloud);
    assert!(
        !text.contains("pass-1234") && !text.contains("STENCIL_"),
        "{text}"
    );
    // A page's server never gets the key, because its worker has none.
    #[cfg(target_os = "linux")]
    for (name, args, given) in [
        ("web_fetch", json!({"url":"https://127.0.0.1/"}), false),
        ("read", json!({"path":"a"}), false),
        ("web_search", json!({"query":"rust"}), true),
    ] {
        let mut worker = gated(
            Path::new(env!("CARGO_BIN_EXE_psyche-worker")),
            &session.0,
            name,
            &args.to_string(),
            Access::Full,
            &cloud,
            &Kept::default(),
        )
        .unwrap();
        let known = fs::read(format!("/proc/{}/environ", worker.pid())).unwrap();
        let known = String::from_utf8_lossy(&known).into_owned();
        worker.interrupt("done").unwrap();
        assert_eq!(known.contains("pass-1234"), given, "{name}");
        assert_eq!(known.contains("STENCIL_"), given, "{name}");
        assert!(known.contains(excerpt::LONG), "{name}");
    }
}

#[test]
fn a_read_returns_a_picture_whole_and_never_as_text() {
    let session = Session::new();
    // Longer than any text, so that only a file can arrive whole.
    let mut picture = b"\x89PNG\r\n\x1a\n\0".to_vec();
    picture.resize(psys_tools::output::MAX_BYTES + 5000, 0xff);
    fs::write(session.0.join("rose.png"), &picture).unwrap();
    let mut worker = session.gate("read", json!({"path":"rose.png"}));
    worker.release().unwrap();
    assert_eq!(finish(&mut worker), "");
    assert!(worker.take_file().is_some_and(|bytes| bytes == picture));

    // A stop in the middle leaves no part of it behind.
    let mut worker = session.gate("read", json!({"path":"rose.png"}));
    worker.release().unwrap();
    while worker.live.text(8).is_empty() {
        assert!(worker.poll().unwrap().is_none());
    }
    worker.interrupt("Stopped").unwrap();
    assert_eq!(worker.partial(), "");
    assert!(worker.take_file().is_none());

    // The same rules hold for the path, and a name alone makes no picture.
    for path in ["/etc/hostname.png", "../rose.png", "missing.png"] {
        assert!(run(&session, Access::Session, "read", json!({"path":path})).1);
    }
    fs::write(session.0.join("pointer.png"), "version 1\n").unwrap();
    let (text, failed) = run(
        &session,
        Access::Session,
        "read",
        json!({"path":"pointer.png"}),
    );
    assert_eq!((&*text, failed), ("version 1\n", false));
}

#[test]
fn a_read_goes_further_only_for_a_scorer_and_a_stated_subject() {
    let session = Session::new();
    let text: String = (1..=5000).map(|n| format!("line {n}\n")).collect();
    fs::write(session.0.join("log"), &text).unwrap();
    let read = |args, long: bool| {
        let setting = [(excerpt::LONG, "1")];
        let (text, failed) = look_up_with(&session, "read", args, &setting[..usize::from(long)]);
        assert!(!failed, "{text}");
        text
    };
    let usual = read(json!({"path":"log"}), false);
    assert!(usual.ends_with("line 2000\n[next offset: 2001]"));
    let about = json!({"path":"log","about":"line 4000"});
    // Without a scorer, or without a subject, no byte differs.
    assert_eq!(read(about.clone(), false), usual);
    assert_eq!(read(json!({"path":"log"}), true), usual);
    assert_eq!(read(json!({"path":"log","about":" "}), true), usual);
    assert_eq!(read(about, true), text);
}

#[test]
fn a_find_about_something_lists_files_by_their_words_and_shows_openings_only_to_a_scorer() {
    let session = Session::new();
    let write = |path: &str, text: &str| {
        let path = session.0.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    };
    write(
        "src/net.rs",
        "// Copyright someone\n//! Tries uploads again.\n",
    );
    write("src/upload.rs", "//! Keeps the secret-word.\n");
    write("src/door.rs", "fn open() {}\n");
    write(".hidden/upload.txt", "upload");
    write("target/upload.txt", "upload");
    let find = |args: serde_json::Value, long: bool| {
        let setting = [(excerpt::LONG, "1")];
        let (text, failed) = look_up_with(&session, "find", args, &setting[..usize::from(long)]);
        assert!(!failed, "{text}");
        text
    };
    let about = json!({"about":"the upload of files"});
    let paths = find(about.clone(), false);
    let place = |text: &str, path: &str| text.find(path).unwrap_or_else(|| panic!("{text}"));
    assert!(place(&paths, "src/upload.rs") < place(&paths, "src/net.rs"));
    assert!(place(&paths, "src/net.rs") < place(&paths, "src/door.rs"));
    assert!(
        !paths.contains("upload.txt") && !paths.contains("secret-word"),
        "{paths}"
    );
    let long = find(about, true);
    assert!(
        long.contains("src/upload.rs\tKeeps the secret-word."),
        "{long}"
    );
    assert!(
        long.contains("src/net.rs\t! Tries") || long.contains("src/net.rs\tTries"),
        "{long}"
    );

    // A name narrows it, and without a description nothing is read.
    let both = find(json!({"pattern":"net","about":"upload"}), true);
    assert!(
        both.contains("src/net.rs") && !both.contains("upload.rs"),
        "{both}"
    );
    let name = json!({"pattern":"upload"});
    let usual = find(name.clone(), false);
    assert_eq!(find(name, true), usual);
    assert!(
        !usual.contains("secret-word") && !usual.starts_with('['),
        "{usual}"
    );
}

/// Run a shell command that may be silent for at most this long.
fn quiet(session: &Session, command: &str, limit: u64) -> (String, bool) {
    let mut worker = session.gate("shell", json!({"command": command, "timeout": 4}));
    worker.quiet_limit(Duration::from_millis(limit));
    worker.release().unwrap();
    finish(&mut worker);
    (worker.partial(), worker.interrupted)
}

#[cfg(target_os = "linux")]
#[test]
fn a_command_without_any_sign_of_life_ends_with_a_reason() {
    let session = Session::new();
    // Only the reader itself could write to this pipe.
    let command = "echo begin; python3 -c 'import os; r, w = os.pipe(); os.read(r, 1)'";
    let (text, cut) = quiet(&session, command, 400);
    assert!(cut, "{text}");
    assert!(
        text.contains("command produced no output for 0 s and may be waiting for input"),
        "{text}"
    );
    assert!(text.ends_with("begin\n"), "{text}");
}

#[test]
fn quiet_work_is_not_a_stuck_command() {
    let commands = [
        // Another build tells through a named pipe that it is ready.
        "cat ready",
        "python3 -c 'import os, signal\nsignal.signal(signal.SIGALRM, lambda *_: exit(print(\"end\")))\nr, w = os.pipe(); signal.setitimer(signal.ITIMER_REAL, 1.5); os.read(r, 1)'",
        "sleep 1.5; echo end",
        "python3 -c 'import time; time.sleep(1.5)'; echo end",
        "python3 -c 'import threading, time\nt = threading.Thread(target=time.sleep, args=(1.5,)); t.start(); t.join()'; echo end",
        "python3 -c 'import threading; threading.Event().wait(1.5)'; echo end",
        // Following a file until another program writes to it.
        "tail -n0 -f log | head -n1",
        // A busy compiler prints nothing.
        "python3 -c 'import time\nend = time.time() + 1.5\nwhile time.time() < end: pass'; echo end",
        // Another program holds the lock for now.
        "python3 -c 'import fcntl\nfcntl.flock(open(\"held\"), fcntl.LOCK_EX)'; echo end",
        // A slow server answers in the end.
        "python3 -c 'import socket, threading, time\na, b = socket.socketpair()\nthreading.Timer(1.5, lambda: a.send(b\"x\")).start()\nb.recv(1)'; echo end",
    ];
    std::thread::scope(|scope| {
        for command in commands {
            scope.spawn(move || quiet_work(command));
        }
    });
}

/// Run it while the rest of the world moves on after a second and a half.
fn quiet_work(command: &str) {
    let session = Session::new();
    let place = |name: &str| session.0.join(name);
    fs::write(place("held"), "").unwrap();
    fs::write(place("log"), "").unwrap();
    let made = std::process::Command::new("mkfifo")
        .arg(place("ready"))
        .status();
    assert!(made.unwrap().success());
    let held = fs::File::open(place("held")).unwrap();
    held.lock().unwrap();
    let options = |write: &mut fs::OpenOptions, name| write.open(place(name)).unwrap();
    // Opened for both, the pipe never waits for its reader.
    let mut ready = options(fs::File::options().read(true).write(true), "ready");
    let mut log = options(fs::File::options().append(true), "log");
    std::thread::scope(|scope| {
        scope.spawn(move || {
            std::thread::sleep(Duration::from_millis(1500));
            held.unlock().unwrap();
            writeln!(ready, "end").unwrap();
            // A follower only notices that nobody reads it when it writes again.
            // This also keeps the pipe until its reader has had the line.
            for _ in 0..10 {
                writeln!(log, "end").unwrap();
                std::thread::sleep(Duration::from_millis(100));
            }
        });
        let (text, cut) = quiet(&session, command, 400);
        assert!(!cut && text == "end\n", "{command}: {text}");
    });
}

#[test]
fn background_output_keeps_its_end_and_leaves_the_folder_free() {
    let session = Session::new();
    // More than a foreground call may print.
    let flood = "head -c 20000000 /dev/zero | tr '\\0' x; echo; echo end; cat gate";
    let _ = std::process::Command::new("mkfifo")
        .arg(session.0.join("gate"))
        .status()
        .unwrap();
    let mut worker = session.gate("shell", json!({"command": flood, "background": true}));
    worker.release().unwrap();
    let until = Instant::now() + Duration::from_secs(20);
    while !worker.live.text(8).ends_with("\nend\n") {
        assert!(worker.poll().unwrap().is_none());
        assert!(Instant::now() < until);
    }
    assert!(worker.live.total() > 20_000_000);
    // Another call can change files meanwhile.
    let mut write = session.gate("write", json!({"path":"a","content":"b"}));
    write.release().unwrap();
    finish(&mut write);
    fs::write(session.0.join("gate"), "").unwrap();
    let text = finish(&mut worker);
    assert!(text.ends_with("x\nend\n\n[exit status: 0]"));
    assert!(text.len() < 70_000 && !worker.interrupted);
}
