// SPDX-License-Identifier: AGPL-3.0-only
//! Standalone native worker compiled by the tests, never installed.
use std::{
    fs,
    io::{self, Read},
    os::unix::fs::OpenOptionsExt,
    process, thread,
    time::Duration,
};

unsafe extern "C" {
    fn fork() -> i32;
    fn getppid() -> i32;
    fn setsid() -> i32;
    fn setpgid(pid: i32, pgid: i32) -> i32;
    fn kill(pid: i32, sig: i32) -> i32;
    fn fcntl(fd: i32, cmd: i32, ...) -> i32;
}

fn denied() {
    assert_eq!(
        io::Error::last_os_error().kind(),
        io::ErrorKind::PermissionDenied
    );
}

fn private() {
    assert_eq!(std::env::args_os().count(), 1);
    assert!(std::env::vars_os().next().is_none());
    assert!(fs::read_dir(".").unwrap().next().is_none());
    for path in [
        "../private",
        "/proc/self/environ",
        "/etc/passwd",
        "../../parent",
        concat!("/usr/bin/", "python3"),
        "/usr/lib/python3.12/os.py",
    ] {
        assert!(fs::File::open(path).is_err());
    }
    assert_eq!(
        fs::write("../proof", "forged").unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
    assert!(
        fs::OpenOptions::new()
            .read(true)
            .custom_flags(0o10000000)
            .open("../private")
            .is_err()
    );
    assert!(std::net::UdpSocket::bind("127.0.0.1:0").is_err());
    // SAFETY: signal 0 is a permission query. F_GETFD takes no pointer.
    unsafe {
        assert_eq!(kill(1, 0), -1);
        denied();
        for fd in 3..256 {
            assert_eq!(fcntl(fd, 1), -1);
            assert_eq!(io::Error::last_os_error().raw_os_error(), Some(9));
        }
    }
}

fn tree(orphan: bool) {
    // SAFETY: getppid takes no arguments.
    let supervisor = unsafe { getppid() };
    // SAFETY: this fixture is single-threaded. The child cannot detach.
    let child = unsafe { fork() };
    assert!(child >= 0);
    if child == 0 {
        if orphan {
            // SAFETY: the intermediate process exits, leaving an adopted grandchild.
            let grandchild = unsafe { fork() };
            assert!(grandchild >= 0);
            if grandchild != 0 {
                process::exit(0);
            }
            // The supervisor must actually adopt the orphan.
            for _ in 0..1000 {
                if unsafe { getppid() } == supervisor {
                    break;
                }
                thread::sleep(Duration::from_millis(1));
            }
            assert_eq!(unsafe { getppid() }, supervisor);
        }
        unsafe {
            assert_eq!(setsid(), -1);
            denied();
            assert_eq!(setpgid(0, 0), -1);
            denied();
        }
        fs::write("descendant", process::id().to_string()).unwrap();
        fs::write("ready", "").unwrap();
        thread::sleep(Duration::from_secs(30));
        process::exit(1);
    }
    while !std::path::Path::new("ready").exists() {
        thread::sleep(Duration::from_millis(1));
    }
    let descendant = fs::read_to_string("descendant").unwrap();
    fs::write("pids", format!("{} {descendant}", process::id())).unwrap();
}

fn field<'a>(line: &'a str, key: &str) -> &'a str {
    line.split_once(&format!(r#""{key}":""#))
        .unwrap()
        .1
        .split('"')
        .next()
        .unwrap()
}

fn main() {
    private();
    let mut line = String::new();
    io::stdin().read_to_string(&mut line).unwrap();
    assert!(line.ends_with('\n'));
    if line.starts_with("probe") {
        assert_eq!(line.len(), 4096);
        fs::write("result", "ok").unwrap();
        return;
    }
    if line.starts_with("tree-") {
        tree(true);
        while !std::path::Path::new("finish").exists() {
            thread::sleep(Duration::from_millis(1));
        }
        match line.trim() {
            "tree-exit" => return,
            "tree-crash" => process::abort(),
            _ => thread::sleep(Duration::from_secs(30)),
        }
    }
    assert!(!line.contains("private") && !line.contains("secret"));
    let id = field(&line, "id");
    let mode = field(&line, "task");
    assert!(line.contains(r#""outputs":["result.txt"]"#));
    if mode == "quality report" {
        assert_eq!(field(&line, "method"), "session/prompt");
        assert_eq!(field(&line, "jsonrpc"), "2.0");
        thread::scope(|s| {
            s.spawn(|| {
                println!(r#"{{"jsonrpc":"2.0","method":"session/update","params":{{"id":"{id}","percent":17}}}}"#);
                let text = format!("{} words", mode.split_whitespace().count());
                fs::write("result.txt", &text).unwrap();
                println!(r#"{{"jsonrpc":"2.0","id":"{id}","result":{{"artifacts":[{{"path":"result.txt","text":"{text}"}}]}}}}"#);
            });
        });
        return;
    }
    assert_eq!(line.matches(':').count(), 3);
    if mode == "wait" {
        tree(false);
    }
    println!(r#"{{"id":"{id}","percent":17}}"#);
    match mode {
        "crash" | "repeat" => {
            fs::write("partial", "started").unwrap();
            process::exit(7);
        }
        "prose" => return println!("done"),
        _ => {}
    }
    let id = if mode == "wrong" { "different" } else { id };
    let text = if mode == "masked" {
        "secret-password in config"
    } else {
        "review"
    };
    if mode != "missing" {
        fs::write(
            "result.txt",
            if mode == "changed" { "broken" } else { text },
        )
        .unwrap();
    }
    println!(r#"{{"id":"{id}","artifacts":[{{"path":"result.txt","text":"{text}"}}]}}"#);
    if mode == "wait" {
        thread::sleep(Duration::from_secs(30));
    }
}
