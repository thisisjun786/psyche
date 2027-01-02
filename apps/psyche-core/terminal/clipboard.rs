// SPDX-License-Identifier: AGPL-3.0-only
//! Put text on the clipboard of the person. A program of this computer says whether
//! it worked. A terminal that is only asked never does, so that is not called copied.
use base64::{Engine as _, prelude::BASE64_STANDARD};
use std::{
    ffi::OsString,
    io::{self, Write},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

/// Longer than any clipboard needs, and short enough to be told about it.
const PATIENCE: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Program {
    name: OsString,
    args: &'static [&'static str],
}

impl Program {
    fn new(name: &str, args: &'static [&'static str]) -> Self {
        Self {
            name: name.into(),
            args,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Copied {
    /// The program took all of it.
    Done {
        characters: usize,
    },
    /// No program here can. The terminal has to be asked.
    Ask(String),
    Failed(String),
}

/// The programs that reach the screen of the person, the best one first. Over SSH
/// every one of them would fill the clipboard of the wrong computer.
pub fn programs(set: impl Fn(&str) -> bool) -> Vec<Program> {
    if ["SSH_CONNECTION", "SSH_CLIENT", "SSH_TTY"]
        .into_iter()
        .any(&set)
    {
        return vec![];
    }
    if cfg!(target_os = "macos") {
        return vec![Program::new("pbcopy", &[])];
    }
    let mut found = vec![];
    if set("WAYLAND_DISPLAY") {
        found.push(Program::new("wl-copy", &[]));
    }
    if set("DISPLAY") {
        found.push(Program::new("xclip", &["-selection", "clipboard"]));
    }
    found
}

/// The programs for the environment this one runs in.
pub fn here() -> Vec<Program> {
    programs(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()))
}

/// This can wait for a program, so never call it from the screen's own thread.
pub fn copy(text: String, programs: &[Program]) -> Copied {
    let mut failure = None;
    for program in programs {
        match run(program, &text) {
            Ok(()) => {
                return Copied::Done {
                    characters: text.chars().count(),
                };
            }
            // One that is not installed says nothing. Another way may work.
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Err(error) => {
                let name = program.name.to_string_lossy();
                failure = Some(format!("{name}: {error}"));
            }
        }
    }
    match failure {
        Some(cause) => Copied::Failed(cause),
        None => Copied::Ask(text),
    }
}

fn run(program: &Program, text: &str) -> io::Result<()> {
    // `xclip` and `wl-copy` leave a process behind that serves the text. It would
    // keep a pipe open, so none is read.
    let mut child = Command::new(&program.name)
        .args(program.args)
        // Without a UTF-8 locale `pbcopy` garbles everything but ASCII.
        .env("LC_ALL", "en_US.UTF-8")
        .env("LANG", "en_US.UTF-8")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let mut input = child.stdin.take().expect("a piped stdin");
    let text = text.to_owned();
    // A program that never reads must not hold this up either.
    let writer = thread::spawn(move || input.write_all(text.as_bytes()));
    let deadline = Instant::now() + PATIENCE;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::other("did not finish"));
        }
        thread::sleep(Duration::from_millis(5));
    };
    if !status.success() {
        return Err(io::Error::other(status.to_string()));
    }
    writer
        .join()
        .unwrap_or_else(|_| Err(io::Error::other("did not take the text")))
}

/// Ask the terminal with OSC 52. It gives no answer, and may ignore this.
pub fn ask(text: &str, out: &mut impl Write) -> io::Result<()> {
    write!(out, "\x1b]52;c;{}\x1b\\", BASE64_STANDARD.encode(text))?;
    out.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_remote_shell_never_fills_the_clipboard_of_its_own_computer() {
        for name in ["SSH_CONNECTION", "SSH_CLIENT", "SSH_TTY"] {
            assert!(programs(|set| set == name || set == "DISPLAY").is_empty());
        }
        let local = programs(|set| set == "DISPLAY" || set == "WAYLAND_DISPLAY");
        let names: Vec<_> = local.iter().map(|program| &program.name).collect();
        if cfg!(target_os = "macos") {
            assert_eq!(names, ["pbcopy"]);
        } else {
            assert_eq!(names, ["wl-copy", "xclip"]);
        }
    }

    #[test]
    fn the_terminal_is_asked_in_base64() {
        let mut out = Vec::new();
        ask("\u{d55c}a", &mut out).unwrap();
        assert_eq!(out, b"\x1b]52;c;7ZWcYQ==\x1b\\");
    }

    #[cfg(unix)]
    #[test]
    fn only_a_program_that_took_the_text_counts_as_copied() {
        let folder = tempfile::tempdir().unwrap();
        let program = |name: &str, script: &str| {
            use std::os::unix::fs::PermissionsExt;
            let path = folder.path().join(name);
            std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            Program {
                name: path.into(),
                args: &[],
            }
        };
        let good = program("good", "{ echo \"$LC_ALL\"; cat; } >\"$0.out\"");
        let bad = program("bad", "cat >/dev/null; exit 3");
        let absent = Program::new("psyche-no-such-clipboard", &[]);
        let text = "\u{d55c}\u{ae00}\nplum";
        let done = Copied::Done { characters: 7 };
        let all = [absent.clone(), bad.clone(), good];
        assert_eq!(copy(text.into(), &all), done);
        let kept = std::fs::read_to_string(folder.path().join("good.out")).unwrap();
        assert_eq!(kept, format!("en_US.UTF-8\n{text}"));
        let failed = copy(text.into(), &[absent.clone(), bad]);
        assert!(matches!(&failed, Copied::Failed(why) if why.contains("bad")));
        assert_eq!(copy(text.into(), &[absent]), Copied::Ask(text.into()));
    }
}
