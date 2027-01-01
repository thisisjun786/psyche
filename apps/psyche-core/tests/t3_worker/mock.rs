// SPDX-License-Identifier: AGPL-3.0-only
//! Single-turn native test worker. Only the fixture's simple strings are accepted.
use std::{
    fs,
    io::{self, Read},
    process, thread,
    time::Duration,
};

unsafe extern "C" {
    fn fork() -> i32;
    fn setsid() -> i32;
    fn signal(signal: i32, handler: usize) -> usize;
}

/// A helper that outlives its parent, leaves its session and ignores a polite
/// request to end, as a build server of a coding agent does.
fn detach() {
    // SAFETY: single-threaded fixture with no other live runtime.
    let child = unsafe { fork() };
    assert!(child >= 0);
    if child > 0 {
        while !fs::read("detached").is_ok_and(|pid| !pid.is_empty()) {
            thread::sleep(Duration::from_millis(5));
        }
        return;
    }
    // SAFETY: as above. 15 is SIGTERM and 1 is SIG_IGN.
    let helper = unsafe {
        setsid();
        signal(15, 1);
        fork()
    };
    if helper == 0 {
        fs::write("detached", process::id().to_string()).unwrap();
        thread::sleep(Duration::from_secs(60));
    }
    process::exit(0);
}

fn field<'a>(frame: &'a str, key: &str) -> &'a str {
    frame
        .split_once(&format!(r#""{key}":""#))
        .unwrap()
        .1
        .split('"')
        .next()
        .unwrap()
}

fn main() {
    let mut frame = String::new();
    io::stdin().read_to_string(&mut frame).unwrap();
    let id = field(&frame, "id");
    let task = field(&frame, "task");
    let path = if task.starts_with("patch") {
        "change.diff"
    } else {
        "review.md"
    };
    assert_eq!(field(&frame, "jsonrpc"), "2.0");
    assert_eq!(field(&frame, "method"), "session/prompt");
    assert!(frame.contains(&format!(r#""outputs":["{path}"]"#)));
    assert!(frame.ends_with('\n'));
    assert_eq!(frame.matches(':').count(), 6 + task.matches(':').count());
    if task.starts_with("boundary:") {
        assert_eq!(frame.len(), 4096);
    } else {
        assert!(matches!(
            task,
            "review"
                | "missing"
                | "wrong"
                | "changed"
                | "extra"
                | "wait"
                | "patch"
                | "patch-wrong"
                | "patch-changed"
                | "patch-missing"
                | "patch-report"
                | "patch-wait"
                | "no-receipt"
                | "duplicate"
                | "wrong-path"
        ));
    }
    assert!(std::env::vars_os().next().is_none());
    assert!(fs::read_dir(".").unwrap().next().is_none());
    for path in ["../../../project/private", "/proc/self/environ"] {
        assert_eq!(
            fs::File::open(path).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
    }
    if task == "patch-wait" {
        detach();
    }
    let (patch, task) = match task.strip_prefix("patch-") {
        Some(rest) => (true, rest),
        None => (task == "patch", task),
    };
    if task == "wait" {
        // SAFETY: single-threaded fixture with no other live runtime.
        let child = unsafe { fork() };
        assert!(child >= 0);
        if child == 0 {
            thread::sleep(Duration::from_secs(60));
            process::exit(1);
        }
        fs::write("pids", format!("{} {child}", process::id())).unwrap();
    }
    for percent in 1..=100 {
        println!(
            r#"{{"jsonrpc":"2.0","method":"session/update","params":{{"id":"{id}","percent":{percent}}}}}"#
        );
    }
    let text = if patch {
        "--- a/file\n+++ b/file\n@@ -1 +1 @@\n-before\n+after\n"
    } else {
        "Check the empty branch."
    };
    if task != "missing" {
        fs::write(path, if task == "changed" { "different" } else { text }).unwrap();
    }
    if task == "no-receipt" {
        return;
    }
    let path = if task == "wrong-path" {
        "change.diff"
    } else if task == "report" {
        "review.md"
    } else {
        path
    };
    let mut files = format!(r#"{{"path":"{path}","text":{text:?}}}"#);
    if task == "extra" {
        files.push_str(r#",{"path":"patch.diff","text":"out of scope"}"#);
    }
    let id = if task == "wrong" { "another" } else { id };
    let receipt = format!(r#"{{"jsonrpc":"2.0","id":"{id}","result":{{"artifacts":[{files}]}}}}"#);
    println!("{receipt}");
    if task == "duplicate" {
        println!("{receipt}");
    }
    if task == "wait" {
        fs::File::create_new("sent").unwrap();
        thread::sleep(Duration::from_secs(60));
    }
}
