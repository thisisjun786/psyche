// SPDX-License-Identifier: AGPL-3.0-only
//! Guess what a shell command did to unchecked work. This only decides
//! whether a reminder is due. It is no sandbox and grants nothing.
//!
//! A table of well-known inspection and file commands covers how commands are
//! usually written. Everything else counts as running the work, because a
//! needless reminder costs a turn. A misread form costs or saves one reminder.

use std::collections::HashMap;

#[cfg(test)]
mod tests;

/// In a pipeline the greatest effect wins. In a sequence the last one does.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Effect {
    /// Neither changed the work nor ran it.
    #[default]
    Look,
    /// Changed files that nothing has run since.
    Change,
    /// Ran something that can show whether the work holds.
    Run,
}
use Effect::{Change, Look, Run};

impl Effect {
    fn then(self, next: Self) -> Self {
        if next == Look { self } else { next }
    }
}

/// One simple command.
#[derive(Default)]
struct Part {
    words: Vec<String>,
    /// Redirects its output to a file worth keeping.
    writes: bool,
    /// Reads the output of the part before it.
    piped: bool,
}

pub(super) fn effect(command: &str) -> Effect {
    let Some(parts) = split(&without_documents(command)) else {
        return Run;
    };
    let (mut total, mut pipeline) = (Look, Look);
    for part in parts {
        let mut effect = program(&part.words, command);
        // `cargo test > log` captures evidence. `echo x > file` edits.
        if part.writes {
            effect = effect.max(Change);
        }
        // A redirect after `done` captures the whole block.
        let first = part.words.first().map(String::as_str);
        if part.piped || matches!(first, Some("done" | "fi" | "esac" | "}")) {
            pipeline = pipeline.max(effect);
        } else {
            total = total.then(pipeline);
            pipeline = effect;
        }
    }
    total.then(pipeline)
}

fn program(words: &[String], command: &str) -> Effect {
    let start = words.iter().position(|word| !leads(word));
    let Some((name, args)) = words[start.unwrap_or(words.len())..].split_first() else {
        return Look;
    };
    let has = |flags: &[&str]| args.iter().any(|arg| flags.contains(&arg.as_str()));
    // As in `-i`, `-Ei.bak`, `-pi` and `--in-place`.
    let in_place = || {
        args.iter().any(|a| {
            a.starts_with('-')
                && a.trim_start_matches(|c| "-nrEsuzpw0".contains(c))
                    .starts_with('i')
        })
    };
    if matches!(args, [only] if only == "--version") || words[0] == "command" && words[1] == "-v" {
        return Look;
    }
    // `./test` is the work itself. `/bin/test` is not.
    let name = name.strip_prefix("/usr").unwrap_or(name);
    match name.strip_prefix("/bin/").unwrap_or(name) {
        "for" | "case" | "select" | "done" | "fi" | "esac" | "}" | "ls" | "pwd" | "cat"
        | "head" | "tail" | "wc" | "stat" | "echo" | "printf" | "grep" | "egrep" | "fgrep"
        | "rg" | "sort" | "uniq" | "cut" | "tr" | "nl" | "less" | "more" | "file" | "du" | "df"
        | "tree" | "which" | "type" | "whoami" | "id" | "uname" | "hostname" | "date"
        | "printenv" | "basename" | "dirname" | "realpath" | "readlink" | "ps" | "test" | "["
        | "[[" | "true" | ":" | "cd" | "pushd" | "popd" | "export" | "set" | "unset" | "sleep"
        | "exit" | "awk" | "gawk" => Look,
        "tee" | "mv" | "cp" | "rm" | "rmdir" | "mkdir" | "touch" | "chmod" | "chown" | "ln"
        | "patch" | "install" | "truncate" => {
            let mut paths = args.iter().filter(|arg| !arg.starts_with('-'));
            // `patch` reads its file names from its input.
            let kept = name == "patch" || paths.any(|path| !scratch(path));
            if kept { Change } else { Look }
        }
        "sed" | "perl" | "ruby" if in_place() => Change,
        "sed" => Look,
        "find" if has(&["-delete"]) => Change,
        "find" => args
            .iter()
            .rposition(|arg| arg == "-exec" || arg == "-execdir")
            .map_or(Look, |at| program(&args[at + 1..], command)),
        "git" => git(args),
        "bash" | "sh" | "zsh" => args
            .iter()
            .position(|arg| arg.starts_with('-') && !arg.starts_with("--") && arg.contains('c'))
            .and_then(|at| args.get(at + 1))
            .map_or(Run, |script| effect(script)),
        "python" | "python3" | "node" if has(&["-", "-c", "-e"]) && saves(command) => Change,
        _ => Run,
    }
}

/// Whether inline Python or JavaScript plainly saves a file.
fn saves(command: &str) -> bool {
    let has = |any: &[&str]| any.iter().any(|text| command.contains(text));
    has(&["write_text(", "write_bytes(", "writeFile"])
        || command.contains("open(") && has(&["'w'", "\"w\"", "'a'", "\"a\""])
}

/// Git never runs the work. It only changes files by moving between versions.
fn git(args: &[String]) -> Effect {
    let mut words = args.iter().map(String::as_str);
    let mut verb = words.next();
    while let Some(flag) = verb.filter(|word| word.starts_with('-')) {
        // The other global options take their value after an equals sign.
        if matches!(flag, "-C" | "-c") {
            words.next();
        }
        verb = words.next();
    }
    let rest: Vec<_> = words.collect();
    let has = |flags: &[&str]| rest.iter().any(|arg| flags.contains(arg));
    let changes = match verb.unwrap_or_default() {
        "am" | "cherry-pick" | "clone" | "merge" | "mv" | "pull" | "rebase" | "revert" => true,
        "apply" => !has(&["--check", "--stat"]),
        "clean" => !has(&["-n", "--dry-run"]),
        "checkout" | "switch" => !has(&["-b", "-B", "-c", "-C", "--create"]),
        "reset" => has(&["--hard", "--merge", "--keep"]),
        "restore" => !has(&["--staged", "-S"]),
        "rm" => !has(&["--cached"]),
        "stash" => !has(&["list", "show", "drop"]),
        _ => false,
    };
    if changes { Change } else { Look }
}

/// Words that a command can follow, including options of `sudo` and others.
fn leads(word: &str) -> bool {
    matches!(
        word,
        "then"
            | "do"
            | "else"
            | "if"
            | "elif"
            | "while"
            | "until"
            | "!"
            | "{"
            | "env"
            | "sudo"
            | "nohup"
            | "nice"
            | "time"
            | "timeout"
            | "stdbuf"
            | "command"
            | "exec"
            | "xargs"
            | "/usr/bin/env"
    ) || word.starts_with(|c: char| c == '-' || c.is_ascii_digit())
        || word.split_once('=').is_some_and(|(name, _)| {
            !name.is_empty() && name.chars().all(|c| c == '_' || c.is_ascii_alphanumeric())
        })
}

/// Not part of the work.
fn scratch(path: &str) -> bool {
    (path.starts_with("/dev/") || path.starts_with("/tmp/")) && !path.contains("..")
}

/// Leave out the body of each here-document, which is data and not commands.
fn without_documents(text: &str) -> String {
    let lines: Vec<&str> = text.split('\n').collect();
    let bare = |at: usize| lines[at].trim_start_matches('\t');
    let last: HashMap<_, _> = (0..lines.len()).map(|at| (bare(at), at)).collect();
    let mut out = String::new();
    let mut at = 0;
    while let Some(line) = lines.get(at) {
        out.push_str(line);
        out.push('\n');
        at += 1;
        let Some((_, end)) = line
            .split_once("<<")
            .filter(|(_, end)| !end.starts_with('<'))
        else {
            continue;
        };
        let end = end.trim_start_matches(['-', ' ', '\'', '"', '\\']);
        let end = end.split(|c: char| !c.is_alphanumeric() && c != '_').next();
        // Without its end this was a shift or a quoted `<<`.
        if let Some(end) = end.filter(|end| last.get(end).is_some_and(|last| *last >= at)) {
            while bare(at) != end {
                at += 1;
            }
            at += 1;
        }
    }
    out
}

/// Find each command and its words. `None` when a quotation never ends.
fn split(text: &str) -> Option<Vec<Part>> {
    let mut parts = Vec::new();
    let mut part = Part::default();
    let mut word: Option<String> = None;
    // Whether the next word names a file to write or one to ignore.
    let mut target: Option<bool> = None;
    let mut open = 0_usize;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next()? {
                '\n' => continue,
                c => word.get_or_insert_default().push(c),
            },
            '\'' | '"' => {
                let word = word.get_or_insert_default();
                loop {
                    match chars.next()? {
                        end if end == c => break,
                        '\\' if c == '"' => word.push(chars.next()?),
                        other => word.push(other),
                    }
                }
            }
            '#' if word.is_none() => while chars.next_if(|c| *c != '\n').is_some() {},
            // Read a group like the commands in it.
            ' ' | '\t' | '\r' | '(' | ')' | '\n' | ';' | '|' | '&' | '<' | '>' => {
                // The number in `2>` is a descriptor.
                word.take_if(|w| c == '>' && w.bytes().all(|b| b.is_ascii_digit()));
                if let Some(word) = word.take() {
                    match target.take() {
                        // `>&2` joins two streams, but `>&file` writes a file.
                        Some(writes) => {
                            let stream = word.bytes().all(|b| b == b'-' || b.is_ascii_digit());
                            part.writes |= writes && !stream && !scratch(&word);
                        }
                        None => part.words.push(word),
                    }
                }
                match c {
                    '(' => open += 1,
                    // The pattern of a `case` branch, not a command.
                    ')' if open == 0 => part.words.clear(),
                    ')' => open -= 1,
                    '<' => target = Some(false),
                    '>' => {
                        chars.next_if(|c| matches!(c, '>' | '|'));
                        chars.next_if_eq(&'&');
                        target = Some(true);
                    }
                    '&' if chars.peek() == Some(&'>') => {}
                    '\n' | ';' | '|' | '&' => {
                        let piped = c == '|' && chars.next_if_eq(&'|').is_none();
                        // A pipeline may continue on the next line.
                        if !part.words.is_empty() || part.writes {
                            parts.push(std::mem::take(&mut part));
                            part.piped = piped;
                        }
                    }
                    _ => {}
                }
            }
            c => word.get_or_insert_default().push(c),
        }
    }
    Some(parts)
}
