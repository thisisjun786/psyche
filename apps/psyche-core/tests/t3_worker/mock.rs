// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Single-turn native test worker. Only the fixture's simple strings are accepted.
use std::{
    fs,
    io::{self, Read},
    process, thread,
    time::Duration,
};

unsafe extern "C" {
    fn fork() -> i32;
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
    let path = if task == "patch" {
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
                | "masked"
                | "patch"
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
    let text = match task {
        "masked" => "hidden-credential",
        "patch" => "--- a/file\n+++ b/file\n@@ -1 +1 @@\n-before\n+after\n",
        _ => "Check the empty branch.",
    };
    if task != "missing" {
        fs::write(path, if task == "changed" { "different" } else { text }).unwrap();
    }
    if task == "no-receipt" {
        return;
    }
    let path = if task == "wrong-path" {
        "change.diff"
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
