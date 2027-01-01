// SPDX-License-Identifier: AGPL-3.0-only
//! What the output of a shell command is. This reads how commands are usually
//! written and guards nothing. A form it does not know counts as other output,
//! and one that may show a file or a change stays whole.
use super::Source;
use crate::output::Kind;

const LOG: Source = Source::Known(Kind::Log);
const DIFF: Source = Source::Known(Kind::Diff);
const TALK: Source = Source::Known(Kind::PullRequest);

pub(super) fn source(command: &str) -> Source {
    let Some(pipelines) = split(command) else {
        // A script inside the command can do anything, also print a file.
        return Source::File;
    };
    let mut found = pipelines.iter().filter_map(|stages| pipeline(stages));
    let Some(first) = found.next() else {
        return Source::Other;
    };
    found.fold(first, |all, next| match (all, next) {
        (Source::File, _) | (_, Source::File) => Source::File,
        (TALK, _) | (_, TALK) => TALK,
        (DIFF, _) | (_, DIFF) => DIFF,
        (LOG, LOG) => LOG,
        _ => Source::Other,
    })
}

/// `None` if it prints nothing worth a name.
fn pipeline(stages: &[Vec<String>]) -> Option<Source> {
    let (first, rest) = stages.split_first()?;
    let mut named = program(first);
    for stage in rest {
        let name = stage.first().map(String::as_str);
        let Some(found) = named else {
            // `printf` only hands over words, as in `printf '%s' file | xargs cat`.
            named = program(stage).filter(|_| name != Some("tee"));
            continue;
        };
        named = Some(match (found, name) {
            // The same text or one end of it.
            (_, Some("head" | "tail" | "tee" | "cat")) => found,
            (Source::File | DIFF | TALK, _) => return Some(found),
            (_, Some("xargs")) => program(stage).unwrap_or(Source::Other),
            // Somebody asked for these very lines.
            _ => Source::Other,
        });
    }
    named
}

fn program(words: &[String]) -> Option<Source> {
    let mut words: Vec<&str> = words.iter().map(String::as_str).collect();
    loop {
        let first = *words.first()?;
        let name = first.rsplit('/').next().unwrap_or(first);
        let skip = match name {
            "do" | "then" | "else" | "if" | "while" | "until" | "!" | "{" | "(" | "time"
            | "nohup" | "command" | "exec" | "env" | "sudo" | "nice" | "stdbuf" | "npx"
            | "bunx" | "uvx" => 1,
            "timeout" => {
                let mut at = 1;
                while let Some(option) = words.get(at).filter(|word| word.starts_with('-')) {
                    // These two take a value of their own.
                    at += 1 + usize::from(matches!(*option, "-k" | "-s"));
                }
                at + 1
            }
            "xargs" => {
                let mut at = 1;
                while let Some(option) = words.get(at).filter(|word| word.starts_with('-')) {
                    let valued = ["-n", "-I", "-P", "-L", "-d", "-s", "-a", "-E"];
                    at += 1 + usize::from(valued.contains(option));
                }
                at
            }
            _ if first.starts_with('-') || assigns(first) => 1,
            _ => break,
        };
        words.drain(..skip.min(words.len()));
    }
    let name = words[0].rsplit('/').next().unwrap_or(words[0]);
    let args = &words[1..];
    let verb = args
        .iter()
        .find(|arg| !arg.starts_with(['-', '+']))
        .copied()
        .unwrap_or_default();
    let has = |any: &[&str]| args.iter().any(|arg| any.contains(arg));
    // Numbers or a list that somebody wants to read.
    let table = || {
        args.iter().any(|arg| {
            [
                "cov",
                "bench",
                "nocapture",
                "list",
                "help",
                "durations",
                "json",
            ]
            .iter()
            .any(|part| arg.contains(part))
        }) || args.iter().any(|arg| {
            let asks = [
                "collect", "fixtures", "markers", "explain", "print", "show", "version", "trace",
                "query",
            ];
            arg.starts_with('-') && asks.iter().any(|part| arg.contains(part))
        }) || has(&["-h", "-s", "-n", "-N", "--co", "--dry-run", "tree"])
    };
    let log = |known: bool| {
        Some(if known && !table() {
            LOG
        } else {
            Source::Other
        })
    };
    let task = |name: &str| {
        [
            "test",
            "build",
            "lint",
            "check",
            "typecheck",
            "compile",
            "ci",
        ]
        .iter()
        .any(|start| name.starts_with(start))
    };
    match name {
        "cd" | "echo" | "printf" | "export" | "set" | "unset" | "mkdir" | "rm" | "cp" | "mv"
        | "touch" | "true" | ":" | "sleep" | "source" | "." | "for" | "done" | "fi" | "}" | ")"
        | "pwd" | "date" | "test" | "[" | "[[" | "exit" | "wait" | "kill" => None,
        "cat" | "bat" | "head" | "tail" | "sed" | "awk" | "gawk" | "perl" | "less" | "more"
        | "nl" | "tac" | "cut" | "jq" | "yq" | "strings" | "xxd" | "od" | "hexdump" | "base64"
        | "eval" | "ssh" => Some(Source::File),
        "bash" | "sh" | "zsh" => {
            let inline = |arg: &&str| arg.starts_with('-') && arg.contains('c');
            Some(match args.iter().position(inline) {
                Some(at) => source(args.get(at + 1).copied().unwrap_or_default()),
                None => Source::Other,
            })
        }
        // What it runs on each match says more than the list does.
        "find" => Some(
            args.iter()
                .enumerate()
                .filter(|(_, arg)| matches!(**arg, "-exec" | "-execdir" | "-ok" | "-okdir"))
                .filter_map(|(at, _)| {
                    let run: Vec<String> =
                        args[at + 1..].iter().map(|arg| arg.to_string()).collect();
                    program(&run)
                })
                .find(|ran| matches!(ran, Source::File | Source::Known(Kind::Diff)))
                .unwrap_or(Source::Other),
        ),
        "diff" | "colordiff" | "delta" | "patch" | "interdiff" => Some(DIFF),
        "git" => Some(git(args)),
        "gh" => Some(match (verb, args.get(1)) {
            ("pr", Some(&"diff")) => DIFF,
            ("run" | "workflow", _) => Source::Other,
            _ => TALK,
        }),
        "cargo" => match verb {
            "build" | "b" | "check" | "c" | "clippy" | "test" | "t" | "nextest" | "doc"
            | "fetch" | "install" | "update" => log(true),
            _ => Some(Source::Other),
        },
        "go" => log(match verb {
            "mod" => has(&["tidy", "download", "vendor"]),
            _ => matches!(verb, "build" | "test" | "vet" | "install" | "get"),
        }),
        "npm" | "pnpm" | "yarn" | "bun" => {
            let mut plain = args.iter().filter(|arg| !arg.starts_with('-'));
            match (plain.next(), plain.next()) {
                (Some(&("install" | "i" | "add" | "ci" | "t")), _) | (None, _) => log(true),
                (Some(&("run" | "exec" | "x")), Some(script)) => {
                    log(task(script) || matches!(*script, "tsc" | "eslint" | "jest" | "vitest"))
                }
                (Some(script), _) => log(task(script)),
            }
        }
        "make" | "gmake" | "ninja" | "just" => {
            let goal = |arg: &&&str| !arg.starts_with('-') && !arg.contains('=');
            let known = |arg: &&str| task(arg) || matches!(*arg, "all" | "install" | "clean");
            log(args.iter().filter(goal).all(known))
        }
        "bazel" | "meson" => log(matches!(
            verb,
            "build" | "test" | "compile" | "setup" | "install"
        )),
        // These also print reports and run programs, so every goal has to be known.
        "gradle" | "gradlew" | "mvn" | "mvnw" => {
            let known = |goal: &&str| {
                let goal = goal.rsplit(':').next().unwrap_or(goal);
                let starts = ["assemble", "bundle", "install", "clean", "publish"];
                task(goal)
                    || starts.iter().any(|start| goal.starts_with(start))
                    || matches!(goal, "validate" | "package" | "verify" | "deploy")
            };
            let mut goals = args.iter().filter(|arg| !arg.starts_with('-'));
            log(!verb.is_empty() && goals.all(known))
        }
        "cmake" => log(!has(&["-L", "-LA", "-LH", "-LAH", "-E"])),
        "gcc" | "g++" | "clang" | "clang++" => log(!has(&["-E", "-M", "-MM", "-dM", "-S"])),
        "tox" | "nox" => log(!has(&["-l"])),
        "ctest" | "pytest" | "py.test" | "jest" | "vitest" | "mocha" | "tsc" | "eslint"
        | "webpack" | "rustc" => log(true),
        "pip" | "pip3" | "uv" | "poetry" | "apt" | "apt-get" | "brew" => log(matches!(
            verb,
            "install" | "sync" | "update" | "upgrade" | "add"
        )),
        "docker" | "podman" => log(verb == "build"),
        "python" | "python3" if args.first() == Some(&"-m") => log(matches!(
            args.get(1),
            Some(&("pytest" | "unittest" | "pip"))
        )),
        _ => Some(Source::Other),
    }
}

fn git(args: &[&str]) -> Source {
    let mut words = args.iter();
    let verb = loop {
        match words.next() {
            Some(
                &("-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace" | "--config-env"
                | "--super-prefix" | "--attr-source"),
            ) => drop(words.next()),
            Some(flag) if flag.starts_with('-') => {}
            verb => break verb.copied().unwrap_or_default(),
        }
    };
    let patch = || {
        words
            .clone()
            .any(|arg| matches!(*arg, "-p" | "-u" | "--patch"))
    };
    match verb {
        // `git show HEAD:file` prints a file.
        "show" if words.clone().any(|arg| arg.contains(':')) => Source::File,
        "blame" | "cat-file" | "config" => Source::File,
        "diff" | "show" | "format-patch" | "diff-tree" | "range-diff" => DIFF,
        "log" | "stash" | "reflog" if patch() => DIFF,
        _ => Source::Other,
    }
}

fn assigns(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

/// The pipelines of a command, each with its stages. `None` for a document, a
/// substitution or an open quote.
fn split(command: &str) -> Option<Vec<Vec<Vec<String>>>> {
    let mut all = vec![vec![vec![]]];
    let mut word = String::new();
    let mut open = false;
    let mut chars = command.chars().peekable();
    // An end of a word, a stage or a pipeline.
    let end = |all: &mut Vec<Vec<Vec<String>>>, word: &mut String, open: &mut bool| {
        if std::mem::take(open) || !word.is_empty() {
            let stage = all.last_mut().and_then(|p| p.last_mut()).expect("a stage");
            stage.push(std::mem::take(word));
        }
    };
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                open = true;
                loop {
                    match chars.next()? {
                        '\'' => break,
                        c => word.push(c),
                    }
                }
            }
            '"' => {
                open = true;
                loop {
                    match chars.next()? {
                        '"' => break,
                        '\\' => word.push(chars.next()?),
                        '`' => return None,
                        '$' if chars.peek() == Some(&'(') => return None,
                        c => word.push(c),
                    }
                }
            }
            '\\' => match chars.next()? {
                '\n' => {}
                c => word.push(c),
            },
            '`' => return None,
            '$' | '<' | '>' if chars.peek() == Some(&'(') => return None,
            '<' if chars.peek() == Some(&'<') => return None,
            '#' if word.is_empty() && !open => while chars.next_if(|c| *c != '\n').is_some() {},
            // `2>&1` and `&>file` are redirections.
            '&' if word.ends_with(['>', '<']) || chars.peek() == Some(&'>') => word.push(c),
            '|' if word.ends_with('>') => word.push(c),
            '|' if chars.peek() != Some(&'|') => {
                chars.next_if_eq(&'&');
                end(&mut all, &mut word, &mut open);
                all.last_mut()?.push(vec![]);
            }
            '&' | '|' | ';' | '\n' => {
                chars.next_if_eq(&c);
                end(&mut all, &mut word, &mut open);
                all.push(vec![vec![]]);
            }
            c if c.is_whitespace() => end(&mut all, &mut word, &mut open),
            c => word.push(c),
        }
    }
    end(&mut all, &mut word, &mut open);
    Some(all)
}

#[cfg(test)]
#[test]
fn a_command_tells_what_it_prints() {
    for (kind, commands) in [
        (
            LOG,
            &[
                "cargo test",
                "cd app && RUST_LOG=info cargo +nightly nextest run -p x 2>&1 | tail -50",
                "timeout -k 5 60 cargo build --release",
                "npm ci && npm run build",
                "yarn test; echo done",
                "echo y | npm install",
                "echo start | tee log; cargo test",
                "python3 -m pytest -q",
                "./gradlew assemble",
                "make -j8 test CC=clang",
                "go test ./...",
                "go mod tidy",
                "./gradlew clean :app:assembleDebug",
                "mvn -q clean test-compile package",
                "bazel test //...",
                "cmake --build out --config Release",
                "gcc -c main.c",
            ][..],
        ),
        (
            Source::File,
            &[
                "cat src/main.rs",
                "cargo test && cat out.txt",
                "sed -n 1,200p file | head -50",
                "git show HEAD:src/lib.rs",
                "find . -name '*.rs' | xargs cat",
                "find . -name '*.rs' | xargs -n 1 cat",
                "git ls-files | xargs -I {} head -50 {}",
                "printf '%s\\n' src/main.rs | xargs cat",
                "cd app && echo a.rs b.rs | tee list | xargs -n 1 cat | head -500",
                "find src -name '*.rs' -exec cat {} +",
                "find src -type f -exec sh -c 'cat \"$1\"' _ {} \\;",
                "python3 - <<'E'\nprint(open('x').read())\nE",
                "echo \"$(cat file)\"",
                "bash -lc 'cat x'",
                "ssh host cat x",
                "echo 'open",
            ],
        ),
        (
            DIFF,
            &[
                "git diff",
                "git -C app log -p -3",
                "git --git-dir app/.git --work-tree app diff",
                "git --git-dir=app/.git diff",
                "diff -u a b",
                "gh pr diff 12",
                "cargo build && git diff | cat",
                "echo HEAD~1 | xargs git diff",
                "git diff | grep '^+'",
            ],
        ),
        (TALK, &["gh pr view 12 --comments", "gh issue view 3"]),
        (
            Source::Other,
            &[
                "cargo run",
                "cargo test -- --nocapture",
                "cargo test 2>&1 | grep thing",
                "pytest --cov=app",
                "make help",
                "pytest --collect-only -q",
                "pytest --fixtures",
                "ctest -N",
                "bazel query //...",
                "bazel run //app",
                "mvn dependency:tree",
                "gradle dependencies",
                "./gradlew tasks",
                "gradle run",
                "go mod graph",
                "go mod why x",
                "rustc --explain E0382",
                "rustc --print cfg",
                "gcc -E main.c",
                "tsc --showConfig",
                "eslint --print-config a.js",
                "cmake -LAH",
                "npm run start",
                "rg pattern src",
                "find . -name '*.rs'",
                "find . -name '*.rs' -exec grep -n pattern {} +",
                "git log --oneline",
                "ls -R",
                "journalctl -u x",
                "sh report.sh",
                "",
            ],
        ),
    ] {
        for command in commands {
            assert_eq!(source(command), kind, "{command}");
        }
    }
}
