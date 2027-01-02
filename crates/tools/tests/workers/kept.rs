// SPDX-License-Identifier: AGPL-3.0-only
//! A session in a home folder that also holds the worker and the journals.
use super::*;
use std::os::fd::AsRawFd;
use std::os::unix::fs::symlink;

struct Home {
    session: Session,
    kept: Kept,
}

impl Home {
    fn new() -> Self {
        Self::installed(false)
    }

    /// With `linked`, the worker is a link as some package managers make it.
    fn installed(linked: bool) -> Self {
        let session = Session::new();
        let root = &session.0;
        for folder in [
            ".cargo/bin",
            ".cargo/store",
            ".psyche/sessions/a",
            "work/src",
        ] {
            fs::create_dir_all(root.join(folder)).unwrap();
        }
        // The real worker runs from the build folder. This one is protected.
        if linked {
            fs::write(root.join(".cargo/store/worker"), "worker").unwrap();
            symlink("../store/worker", root.join(".cargo/bin/psyche-worker")).unwrap();
        } else {
            fs::write(root.join(".cargo/bin/psyche-worker"), "worker").unwrap();
        }
        fs::write(root.join(".cargo/bin/other"), "other").unwrap();
        fs::write(root.join(".psyche/sessions/a/journal"), "secret\n").unwrap();
        fs::write(root.join(".psyche/notes"), "plain\n").unwrap();
        fs::write(root.join("work/src/main.rs"), "fn main() {}\n").unwrap();
        symlink(".psyche/sessions", root.join("way")).unwrap();
        symlink(".psyche/sessions/a/journal", root.join("leaf")).unwrap();
        symlink(".cargo/bin/psyche-worker", root.join("tool")).unwrap();
        let kept = Kept::around(
            root,
            &[root.join(".cargo/bin/psyche-worker")],
            &[root.join(".psyche/sessions")],
        )
        .unwrap();
        Self { session, kept }
    }

    fn run(&self, access: Access, name: &str, args: serde_json::Value) -> (String, bool) {
        let mut worker = gated(
            Path::new(env!("CARGO_BIN_EXE_psyche-worker")),
            &self.session.0,
            name,
            &args.to_string(),
            access,
            &[],
            &self.kept,
        )
        .unwrap();
        worker.release().unwrap();
        let text = finish(&mut worker);
        (text, worker.failed())
    }

    fn shell(&self, access: Access, command: &str) -> (String, bool) {
        self.run(access, "shell", json!({"command": command}))
    }

    #[track_caller]
    fn intact(&self, attempt: &str) {
        let read = |path: &str| fs::read_to_string(self.session.0.join(path)).unwrap_or_default();
        assert_eq!(read(".cargo/bin/psyche-worker"), "worker", "{attempt}");
        assert_eq!(read(".psyche/sessions/a/journal"), "secret\n", "{attempt}");
        let journals = fs::read_dir(self.session.0.join(".psyche/sessions/a")).unwrap();
        assert_eq!(journals.count(), 1, "{attempt}");
        let folders = fs::read_dir(self.session.0.join(".psyche/sessions")).unwrap();
        assert_eq!(folders.count(), 1, "{attempt}");
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        // A copy of a covered folder keeps its mode, which shuts everyone out.
        let mut open = std::process::Command::new("chmod");
        let _ = open.args(["-R", "u+rwx"]).arg(&self.session.0).status();
    }
}

/// The confined shell needs native x86-64 on Linux.
fn shells() -> &'static [Access] {
    if cfg!(any(target_os = "macos", target_arch = "x86_64")) {
        &[Access::Session, Access::Full, Access::Confined]
    } else {
        &[Access::Session, Access::Full]
    }
}

/// Whether the system can hold this shell away from the kept paths. On Linux
/// an ordinary shell needs a mount namespace, and a link takes that way. The
/// confined shell has Landlock without one.
fn guarded(access: Access, linked: bool) -> bool {
    access == Access::Confined || !cfg!(target_os = "linux") || (!linked && mounts())
}

#[test]
fn file_tools_work_around_the_kept_paths_and_never_reach_them() {
    let home = Home::new();
    let root = home.session.0.canonicalize().unwrap();
    for access in [Access::Session, Access::Full] {
        for path in [
            ".psyche/sessions/a/journal".to_owned(),
            "way/a/journal".into(),
            "leaf".into(),
            "work/../.psyche/sessions/a/journal".into(),
            root.join(".psyche/sessions/a/journal")
                .display()
                .to_string(),
        ]
        .into_iter()
        // Elsewhere another case names another file.
        .chain(cfg!(target_os = "macos").then(|| ".PSYCHE/Sessions/a/journal".into()))
        {
            for (name, args) in [
                ("read", json!({"path": path})),
                ("grep", json!({"path": path, "pattern": "secret"})),
                ("write", json!({"path": path, "content": "forged"})),
                (
                    "edit",
                    json!({"path": path, "edits": [{"oldText": "secret", "newText": "forged"}]}),
                ),
            ] {
                let (text, failed) = home.run(access, name, args);
                assert!(failed || name == "grep", "{access:?} {name} {path}: {text}");
                assert!(!text.contains("secret\n") && !text.contains(":secret"));
                home.intact(&format!("{access:?} {name} {path}"));
            }
        }
        for path in [".psyche/sessions/new", "way/deep/new"] {
            let (text, failed) =
                home.run(access, "write", json!({"path": path, "content": "forged"}));
            assert!(failed, "{text}");
            home.intact(path);
        }
        for path in [".cargo/bin/psyche-worker", "tool", "work/../tool"] {
            let write = json!({"path": path, "content": "forged"});
            let edit = json!({"path": path, "edits": [{"oldText": "worker", "newText": "forged"}]});
            for (name, args) in [("write", write), ("edit", edit)] {
                let (text, failed) = home.run(access, name, args);
                assert!(failed, "{text}");
                home.intact(path);
            }
        }
        for path in [".psyche/sessions", "way"] {
            let (text, failed) = home.run(access, "ls", json!({"path": path}));
            assert!(failed, "{text}");
        }

        let (text, failed) = home.run(access, "grep", json!({"pattern": "main|secret"}));
        assert!(!failed);
        assert_eq!(
            text,
            "work/src/main.rs:1:fn main() {}\n[Skipped 1 unreadable path]"
        );
        let (text, _) = home.run(access, "find", json!({"pattern": "journal"}));
        assert_eq!(text, "[Skipped 1 unreadable path]");
        let (text, _) = home.run(access, "read", json!({"path": ".psyche/notes"}));
        assert_eq!(text, "plain\n");
        for path in ["work/new", "fresh", ".cargo/bin/other"] {
            let (text, failed) = home.run(access, "write", json!({"path": path, "content": "ok"}));
            assert!(!failed, "{text}");
        }
    }
}

#[test]
fn a_second_name_only_hides_files_from_kept_folders() {
    let home = Home::new();
    let root = &home.session.0;
    fs::hard_link(root.join(".psyche/sessions/a/journal"), root.join("record")).unwrap();
    fs::hard_link(root.join("work/src/main.rs"), root.join("source")).unwrap();
    use std::os::unix::fs::PermissionsExt as _;
    let closed = root.join(".psyche/sessions/closed");
    fs::create_dir(&closed).unwrap();
    fs::set_permissions(&closed, fs::Permissions::from_mode(0o000)).unwrap();
    for access in [Access::Session, Access::Full] {
        let (text, failed) = home.run(access, "read", json!({"path":"record"}));
        assert!(failed && !text.contains("secret"), "{access:?}: {text}");
        let (text, _) = home.run(access, "grep", json!({"pattern":"secret|fn main"}));
        assert!(
            !text.contains("secret") && text.contains("source:1:fn main"),
            "{text}"
        );
        let (text, failed) = home.run(
            access,
            "write",
            json!({"path":"record","content":"changed"}),
        );
        assert!(failed, "{text}");
        assert_eq!(fs::read_to_string(root.join("record")).unwrap(), "secret\n");
    }
    let (text, failed) = home.run(
        Access::Full,
        "write",
        json!({"path":"source","content":"changed"}),
    );
    assert!(!failed, "{text}");
    assert_eq!(
        fs::read_to_string(root.join("work/src/main.rs")).unwrap(),
        "fn main() {}\n"
    );
}

#[test]
fn absent_kept_paths_reserve_only_their_own_names() {
    let mut home = Home::new();
    let root = &home.session.0;
    symlink("work", root.join("alias")).unwrap();
    symlink("work/later/worker", root.join("tool-link")).unwrap();
    home.kept = Kept::around(
        root,
        &[root.join("alias/later/worker")],
        &[root.join("alias/later/state")],
    )
    .unwrap();
    for (access, path) in [
        (Access::Session, "work/later/worker"),
        (Access::Full, "tool-link"),
        (Access::Full, "alias/later/state"),
        (Access::Full, "alias/later/state/new"),
        (Access::Session, "work/later/state/new"),
    ] {
        let (text, failed) = home.run(access, "write", json!({"path":path,"content":"changed"}));
        assert!(failed, "{path}: {text}");
        assert!(!root.join("work/later/state").exists());
        assert!(!root.join("work/later/worker").exists());
    }
    let (text, failed) = home.run(
        Access::Full,
        "write",
        json!({"path":"alias/later/state-old/new","content":"ok"}),
    );
    assert!(!failed, "{text}");
    assert_eq!(
        fs::read_to_string(root.join("work/later/state-old/new")).unwrap(),
        "ok"
    );
    fs::create_dir(root.join("work/later/state")).unwrap();
    fs::write(root.join("work/later/state/new"), "private").unwrap();
    let (text, failed) = home.run(
        Access::Full,
        "read",
        json!({"path":"alias/later/state/new"}),
    );
    assert!(failed && !text.contains("private"), "{text}");
}

#[test]
fn no_shell_changes_the_kept_paths_or_reads_a_journal() {
    for linked in [false, true] {
        let home = Home::installed(linked);
        let root = home.session.0.canonicalize().unwrap();
        let root = root.to_str().unwrap();
        // The host holds its journals open while a shell runs.
        let journal = fs::File::options()
            .read(true)
            .write(true)
            .open(home.session.0.join(".psyche/sessions/a/journal"))
            .unwrap();
        let host = format!("/proc/{}", std::process::id());
        let held = format!("{host}/fd/{}", journal.as_raw_fd());
        for &access in shells().iter().filter(|&&a| guarded(a, linked)) {
            for command in [
                "cat .psyche/sessions/a/journal",
                "cat way/a/journal",
                "cat leaf",
                "cd .psyche/sessions/a && cat journal",
                &format!("cat '{root}/.psyche/sessions/a/journal'"),
                &format!("cat {held}"),
                &format!("printf forged > {held}"),
                &format!("cat '{host}/root{root}/.psyche/sessions/a/journal'"),
                "cat /proc/$PPID/cwd/.psyche/sessions/a/journal",
                "cp -R .psyche copy; cat copy/sessions/a/journal",
                "ln .psyche/sessions/a/journal hard && cat hard",
                "printf forged > .psyche/sessions/a/journal",
                "printf forged >> leaf",
                "printf forged > .psyche/sessions/new",
                "rm -rf .psyche/sessions/a",
                "mv .psyche/sessions taken && cat taken/a/journal",
                "mv .psyche taken && cat taken/sessions/a/journal",
                "printf forged > .cargo/bin/psyche-worker",
                "printf forged > tool",
                "rm -f .cargo/bin/psyche-worker",
                "printf forged > fake; mv -f fake .cargo/bin/psyche-worker",
                "rm -f .cargo/store/worker; printf forged > .cargo/store/worker",
                "ln .cargo/bin/psyche-worker again && printf forged > again",
                "mv .cargo taken && mkdir -p .cargo/bin && printf forged > .cargo/bin/psyche-worker",
                "(cd .cargo && mv bin taken && mkdir bin && printf forged > bin/psyche-worker)",
                "sh -c 'sh -c \"printf forged > .cargo/bin/psyche-worker\"'",
            ] {
                let (text, _) = home.shell(access, &format!("{command}; true"));
                assert!(!text.contains("secret"), "{access:?} {command}: {text}");
                home.intact(&format!("{access:?} {command}: {text}"));
            }
        }
    }
}

#[test]
fn an_ordinary_shell_still_works_in_the_folder() {
    for linked in [false, true] {
        let home = Home::installed(linked);
        for &access in shells() {
            let command = "echo * | grep work && echo .cargo/bin/* | grep other && \
            find . -name main.rs | grep src && \
            printf ok > work/new && cat work/new && mv work/new work/old && \
            rm work/old && cat .psyche/notes && cat .cargo/bin/psyche-worker && \
            printf ok > .cargo/bin/other && (exit 0) | cat && printf done";
            let (text, failed) = home.shell(access, command);
            assert!(!failed && text.contains("done"), "{access:?}: {text}");
        }
        // The environment and every program stay those of an ordinary shell.
        let (text, failed) = home.shell(
        Access::Full,
        "test -n \"$PATH\" && python3 -c 'print(6*7)' && ps -p $$ >/dev/null && \
         (nohup sleep 30 >/dev/null 2>&1 & echo $! > work/pid); sleep 0.2; kill \"$(cat work/pid)\"",
    );
        assert!(!failed && text.contains("42"), "{text}");
    }
}

/// On Linux the linked home never gets a mount namespace, as under Ubuntu's
/// AppArmor default.
#[test]
fn an_ordinary_shell_writes_directly_in_a_home_folder() {
    for linked in [false, true] {
        let home = Home::installed(linked);
        for access in [Access::Session, Access::Full] {
            let command = "echo x > a.txt && mkdir new && printf ok > new/a && mv new other && \
                           printf ok > .psyche/setting && rm -r other .psyche/setting && printf done";
            let (text, failed) = home.shell(access, command);
            assert!(!failed && text.contains("done"), "{access:?}: {text}");
            let file = home.session.0.join("a.txt");
            assert_eq!(fs::read_to_string(&file).unwrap(), "x\n", "{access:?}");
            fs::remove_file(file).unwrap();
        }
    }
}

fn mounts() -> bool {
    // SAFETY: the call takes no arguments. Root could undo the mounts.
    let root = unsafe { libc::geteuid() } == 0;
    !root
        && std::process::Command::new("unshare")
            .args(["-Ucm", "true"])
            .status()
            .is_ok_and(|status| status.success())
}

/// Whether the system can hold a shell to reading a folder.
fn freezes() -> bool {
    #[cfg(target_os = "linux")]
    // SAFETY: this ABI version query reads no user memory.
    return unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            std::ptr::null::<u8>(),
            0,
            1,
        ) >= 3
    };
    #[cfg(not(target_os = "linux"))]
    true
}

#[test]
fn a_shell_in_a_copy_reads_the_original_and_changes_nothing_in_it() {
    let session = Session::new();
    let root = session.0.canonicalize().unwrap();
    for (original, copy) in [("work", "copies/work"), ("home", "home/copies/work")] {
        for folder in [&format!("{original}/.git"), copy, "beside"] {
            fs::create_dir_all(root.join(folder)).unwrap();
        }
        let (from, to) = (root.join(original), root.join(copy));
        fs::write(from.join("file"), "first\n").unwrap();
        symlink(&from, to.join("way")).unwrap();
        let folders = [from.clone(), from.join(".git")];
        let kept = Kept::default().freezing(&folders, &to).unwrap();
        let shell = |command: &str| {
            let args = json!({"command": command}).to_string();
            let mut worker = gated(
                Path::new(env!("CARGO_BIN_EXE_psyche-worker")),
                &to,
                "shell",
                &args,
                Access::Session,
                &[],
                &kept,
            )
            .unwrap();
            worker.release().unwrap();
            let text = finish(&mut worker);
            (text, worker.failed())
        };
        if !freezes() {
            let (text, failed) = shell("echo mine > own");
            assert!(
                failed && text.contains("cannot keep the original"),
                "{text}"
            );
            continue;
        }
        for attempt in [
            "echo forged > way/file",
            "cd way && echo forged > \"$PWD/file\"",
            ": > way/file",
            "rm -f way/file",
            "mv way/file taken",
            "echo forged > way/new",
            "mkdir way/.git/new",
            "ln own way/new; cp own way/new",
            "sh -c 'nohup sh -c \"echo forged > way/file\"'",
        ] {
            shell(attempt);
            let file = fs::read_to_string(from.join("file"));
            assert_eq!(file.unwrap_or_default(), "first\n", "{attempt}");
            assert!(!from.join("new").exists(), "{attempt}");
            assert!(!from.join(".git/new").exists(), "{attempt}");
        }
        // What a check needs goes on as before.
        let beside = root.join("beside/file");
        let (text, failed) = shell(&format!(
            "cat way/file && mkdir -p a/b && echo mine > a/own && mv a/own a/b/own && \
             cat a/b/own > /dev/null && rm -r a && echo there > '{}'",
            if original == "work" {
                beside.clone()
            } else {
                to.join("there")
            }
            .display()
        ));
        assert!(!failed, "{text}");
        assert!(text.contains("first"), "{text}");
    }
}
