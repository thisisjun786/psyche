// SPDX-License-Identifier: AGPL-3.0-only
//! Report a failure that the last pipeline of a command would hide, as in
//! `cargo test | tail`. The shell itself runs unchanged: `pipefail` would also
//! break ordinary lines such as `git log | grep -q fix && echo found`, where a
//! reader that stops early ends the writer with SIGPIPE.
//!
//! Bash keeps the status of every stage. A line added after the command reads
//! them. The text is only read to tell a failure from an answer, such as `grep`
//! finding nothing. An unusual form is left alone and keeps its own status.

/// What a status other than 0 or SIGPIPE says about one stage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    /// Any of them is a failure.
    Work,
    /// It looks something up as well, and 1 is an ordinary answer, as from
    /// `grep` or `diff`. An unreadable folder on the way gives 2.
    Answers,
    /// It only looks something up. Show the status without failing the command.
    Looks,
    /// Several commands or an unknown one, whose 1 may be an answer.
    Group,
}

/// Whether `program` keeps the status of every stage.
pub(crate) fn supported(program: &str) -> bool {
    // On macOS this program starts the shell that the link names.
    #[cfg(target_os = "macos")]
    if program == "/bin/sh" {
        return std::fs::read_link("/private/var/select/sh")
            .is_ok_and(|shell| shell.ends_with("bash"));
    }
    std::fs::canonicalize(program).is_ok_and(|path| path.ends_with("bash"))
}

/// The command with its check, or `None` if it does not end in a pipeline.
pub(crate) fn checked(command: &str) -> Option<String> {
    let stages = last_pipeline(command)?;
    let (_, writers) = stages.split_last()?;
    if writers.is_empty() {
        return None;
    }
    // Keep the status of the last stage unless it is 0. A different number of
    // stages means that the text was misread or the pipeline never ran.
    let mut check = format!(
        "{command}\n{{ psyche_s=($? \"${{PIPESTATUS[@]}}\"); [ \"$psyche_s ${{#psyche_s[@]}}\" = '0 {}' ] || exit $psyche_s; psyche_n= psyche_f=0; ",
        stages.len() + 1
    );
    for (index, stage) in writers.iter().enumerate() {
        // A reader that stops early can make a writer fail in its own way.
        let cut = stages[index + 1..].iter().any(|later| stops_early(later));
        let kind = match kind(stage) {
            Stage::Work if defines(command, program(stage).0) => Stage::Group,
            kind => kind,
        };
        let at = index + 1;
        let fail = if cut || matches!(kind, Stage::Looks | Stage::Answers) {
            String::new()
        } else {
            format!("; psyche_f=${{psyche_s[{at}]}}")
        };
        let one = match kind {
            // `xargs` turns the 1 of its program into 123.
            Stage::Answers => "1|123) ;; ",
            Stage::Group => "1) psyche_n=1;; ",
            Stage::Work | Stage::Looks => "",
        };
        check.push_str(&format!(
            "case ${{psyche_s[{at}]}} in 0|141) ;; {one}*) psyche_n=1{fail};; esac; "
        ));
    }
    check.push_str(
        "IFS=' '; [ -z \"$psyche_n\" ] || printf '\\n[pipeline exit statuses: %s]' \"${psyche_s[*]:1}\"; exit $psyche_f; } 2>/dev/null",
    );
    Some(check)
}

/// Whether the command defines a function of this name before it runs one.
fn defines(command: &str, name: &str) -> bool {
    command.match_indices(name).any(|(at, _)| {
        let (before, after) = (command[..at].trim_end(), &command[at + name.len()..]);
        let after = after.trim_start();
        let starts = before.is_empty()
            || before.ends_with([';', '&', '|', '{', '('])
            || command[..at].trim_end_matches([' ', '\t']).ends_with('\n');
        let body = after.strip_prefix('(').map(str::trim_start);
        let body = body
            .and_then(|rest| rest.strip_prefix(')'))
            .map(str::trim_start);
        let opens = |text: &str| text.starts_with(['{', '(']);
        !name.is_empty()
            && (starts && body.is_some_and(opens)
                || before.ends_with("function") && opens(body.unwrap_or(after)))
    })
}

/// The stages of the pipeline that ends the command, each as its words.
fn last_pipeline(command: &str) -> Option<Vec<Vec<String>>> {
    // A document holds text of another language, and a last backslash would
    // take in the added line.
    if command.contains("<<") || command.trim_end().ends_with('\\') {
        return None;
    }
    let mut stages: Vec<Vec<String>> = vec![vec![]];
    let mut word = String::new();
    // Whether the list before this pipeline contains `||`.
    let (mut depth, mut either, mut ended) = (0_usize, false, false);
    let mut chars = command.chars().peekable();
    while let Some(c) = chars.next() {
        let space = c.is_whitespace();
        // `a;` and a trailing line break end the same pipeline.
        if ended && !space && c != '#' {
            (stages, either, ended) = (vec![vec![]], false, false);
        }
        match c {
            '\\' => word.extend(chars.next().filter(|next| *next != '\n')),
            '\'' => loop {
                match chars.next()? {
                    '\'' => break,
                    c => word.push(c),
                }
            },
            '"' => loop {
                match chars.next()? {
                    '"' => break,
                    '\\' => word.push(chars.next()?),
                    c => word.push(c),
                }
            },
            '`' => loop {
                match chars.next()? {
                    '`' => break,
                    c => word.push(c),
                }
            },
            '#' if word.is_empty() && depth == 0 => {
                while chars.next_if(|c| *c != '\n').is_some() {}
            }
            '(' => {
                depth += 1;
                word.push(c);
            }
            ')' => {
                depth = depth.checked_sub(1)?;
                word.push(c);
            }
            _ if depth > 0 => word.push(c),
            // `2>&1`, `&>file` and `>|file` belong to a word.
            '&' if word.ends_with(['>', '<']) || chars.peek() == Some(&'>') => word.push(c),
            '|' if word.ends_with('>') => word.push(c),
            '|' | '&' | ';' | '\n' => {
                push(&mut stages, &mut word);
                match (c, chars.peek()) {
                    ('|', Some('|')) => {
                        chars.next();
                        (stages, either) = (vec![vec![]], true);
                    }
                    ('&', Some('&')) => {
                        chars.next();
                        stages = vec![vec![]];
                    }
                    ('|', next) => {
                        if next == Some(&'&') {
                            chars.next();
                        }
                        stages.push(vec![]);
                    }
                    // A job in the background has no status yet.
                    ('&', _) => (stages, either) = (vec![vec![]], false),
                    // A line can end after `|`, `&&` or nothing at all.
                    ('\n', _) if stages.last().is_none_or(Vec::is_empty) => {}
                    _ => ended = true,
                }
            }
            _ if space => push(&mut stages, &mut word),
            _ => word.push(c),
        }
    }
    push(&mut stages, &mut word);
    // Whoever wrote `|| true` has already dealt with the failure.
    let whole = depth == 0 && !either && stages.iter().all(|stage| !stage.is_empty());
    let first = stages[0].first().map(String::as_str);
    (whole && first != Some("!")).then_some(stages)
}

fn push(stages: &mut [Vec<String>], word: &mut String) {
    if !word.is_empty()
        && let Some(stage) = stages.last_mut()
    {
        stage.push(std::mem::take(word));
    }
}

/// The program of a stage without assignments and wrappers, and its arguments.
fn program(stage: &[String]) -> (&str, &[String]) {
    let assigns = |word: &str| {
        word.split_once('=').is_some_and(|(name, _)| {
            !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        })
    };
    let mut rest = stage;
    while let Some((word, args)) = rest.split_first() {
        let name = word.rsplit('/').next().unwrap_or(word);
        rest = args;
        if assigns(word) {
            continue;
        }
        // `2>/dev/null grep x` may also name the file as a word of its own.
        let redirect = word.trim_start_matches(|c: char| c.is_ascii_digit() || c == '&');
        if redirect.starts_with(['<', '>']) {
            if redirect.trim_start_matches(['<', '>', '|', '&']).is_empty() {
                rest = args.get(1..).unwrap_or_default();
            }
            continue;
        }
        // `command -v x` looks a program up instead of running it.
        let looks = |arg: &String| arg.starts_with("-v") || arg.starts_with("-V");
        if name == "command" && args.first().is_some_and(looks) {
            return ("which", args);
        }
        // The options that take the next word as their value.
        let valued: &[&str] = match name {
            "command" | "nohup" => &[],
            "env" => &["-u", "--unset", "-C", "--chdir"],
            "time" => &["-f", "--format", "-o", "--output"],
            "nice" => &["-n", "--adjustment"],
            "sudo" => &["-u", "--user", "-g", "--group", "-D", "--chdir"],
            "timeout" => &["-k", "--kill-after", "-s", "--signal"],
            "stdbuf" => &["-i", "-o", "-e", "--input", "--output", "--error"],
            "xargs" => &["-I", "-n", "-P", "-L", "-d", "-s", "-a", "-E"],
            _ => return (name, args),
        };
        while let Some((option, args)) = rest.split_first().filter(|(o, _)| o.starts_with('-')) {
            let value = usize::from(valued.contains(&option.as_str()));
            rest = args.get(value..).unwrap_or_default();
        }
        if name == "timeout" {
            rest = rest.get(1..).unwrap_or_default();
        }
    }
    ("", &[])
}

fn kind(stage: &[String]) -> Stage {
    let (name, args) = program(stage);
    let has = |any: &[&str]| args.iter().any(|arg| any.contains(&arg.as_str()));
    match name {
        "grep" | "egrep" | "fgrep" | "zgrep" | "rg" | "ag" | "ack" | "diff" | "cmp" | "comm"
        | "test" | "[" | "[[" | "expr" | "pgrep" | "pidof" | "which" | "type" | "hash" => {
            Stage::Answers
        }
        // Asking for a setting, a service or a package that is not there.
        "getent" | "whereis" | "locate" | "dpkg-query" => Stage::Looks,
        "systemctl" if has(&["status", "is-active", "is-enabled", "is-failed"]) => Stage::Looks,
        "dpkg" if has(&["-s", "-l", "-L", "-S"]) => Stage::Looks,
        "rpm" if args.first().is_some_and(|arg| arg.starts_with("-q")) => Stage::Looks,
        "git" => match git_verb(args) {
            Some("grep" | "diff" | "diff-index" | "diff-files" | "diff-tree") => Stage::Answers,
            Some(
                "config" | "show-ref" | "check-ignore" | "merge-base" | "ls-files" | "ls-remote"
                | "ls-tree" | "rev-parse" | "rev-list" | "cat-file" | "log" | "show" | "status"
                | "blame" | "describe",
            ) => Stage::Looks,
            _ => Stage::Work,
        },
        "cat" | "ls" | "find" | "fd" | "du" | "df" | "ps" | "stat" | "file" | "head" | "tail"
        | "tree" | "wc" | "lsof" | "readlink" | "realpath" => Stage::Looks,
        "done" | "fi" | "esac" | "}" | "{" | "for" | "while" | "until" | "if" | "case" => {
            Stage::Group
        }
        // A name that only the shell knows, as in `$GREP x`.
        _ if name.starts_with('(') || name.contains(['$', ' ']) => Stage::Group,
        _ => Stage::Work,
    }
}

/// The subcommand after options such as `-C folder`.
fn git_verb(args: &[String]) -> Option<&str> {
    let mut args = args.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        match arg {
            "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace" => drop(args.next()),
            _ if arg.starts_with('-') => {}
            verb => return Some(verb),
        }
    }
    None
}

/// The scripts of `sed`, without its options and file names.
fn sed_scripts(args: &[String]) -> impl Iterator<Item = &str> {
    // `-e` and `-ne` name a script. Without one it is the first plain argument.
    let named = |arg: &String| arg.starts_with('-') && !arg.starts_with("--") && arg.ends_with('e');
    let first = (!args.iter().any(named))
        .then(|| args.iter().find(|arg| !arg.starts_with('-')))
        .flatten();
    args.windows(2)
        .filter(move |pair| named(&pair[0]))
        .map(|pair| &pair[1])
        .chain(first)
        .map(String::as_str)
}

/// Whether a `sed` script has the command `q`, as in `5q`, `$q` or `/end/q`.
fn quits(script: &str) -> bool {
    script.split([';', '{', '}', '\n']).any(|command| {
        let command = command
            .trim()
            .trim_end_matches(|c: char| c.is_ascii_digit());
        command.strip_suffix(['q', 'Q']).is_some_and(|address| {
            let address = address.trim_end();
            address
                .chars()
                .all(|c| c.is_ascii_digit() || "$,~+! ".contains(c))
                || address.starts_with('/') && address.trim_end_matches(['I', '!']).ends_with('/')
        })
    })
}

/// Whether this reader may stop before the end of its input.
fn stops_early(stage: &[String]) -> bool {
    let (name, args) = program(stage);
    let short = |flags: &[char]| {
        args.iter()
            .any(|a| a.starts_with('-') && !a.starts_with("--") && a.contains(flags))
    };
    match name {
        "head" | "less" | "more" | "true" | ":" => true,
        "grep" | "egrep" | "fgrep" | "rg" => {
            short(&['q', 'm', 'l'])
                || args.iter().any(|a| {
                    ["--quiet", "--silent", "--max-count", "--files-with"]
                        .iter()
                        .any(|flag| a.starts_with(flag))
                })
        }
        "sed" => sed_scripts(args).any(quits),
        "awk" | "gawk" => args.iter().any(|a| a.contains("exit")),
        // Unknown scripts may return or break before the end.
        "while" | "{" | "read" => true,
        _ => name.starts_with('('),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    /// The exit status and output under Bash, by either of its names.
    fn run(command: &str) -> Option<(i32, String)> {
        let bash = psys_tools::catalog::full_shell();
        if !supported(bash) {
            return None;
        }
        let command = checked(command).unwrap_or_else(|| command.into());
        let output = Command::new(bash).args(["-c", &command]).output().unwrap();
        assert!(output.stderr.is_empty(), "{command}: {output:?}");
        let text = String::from_utf8(output.stdout).unwrap();
        Some((output.status.code().unwrap(), text))
    }

    /// Bash 3.2 and the BSD tools of macOS refuse some forms that Linux takes.
    fn runs_here(command: &str) -> bool {
        cfg!(target_os = "linux") || !(command.contains("|&") || command.contains("/dev/null -e"))
    }

    #[test]
    fn a_failure_before_the_last_stage_is_the_result() {
        for (command, code) in [
            ("false | cat", 1),
            ("sh -c 'exit 101' 2>&1 | tail -5", 101),
            ("cd / && sh -c 'exit 7' |& tail -n 3 # the end", 7),
            ("cd / && sh -c 'exit 7' 2>&1 | tail -n 3 # the end", 7),
            ("sh -c 'exit 3' | cat | cat;\n", 3),
            ("2>/dev/null sh -c 'exit 3' | cat", 3),
            // These parentheses define no function of the shell.
            ("sh -c 'main() { exit 1; }; main' | cat", 1),
            ("ok() { true; }; ok; false 'ok()' | cat", 1),
            ("S=sh; $S -c 'exit 101' | cat", 101),
            ("true || echo no; sh -c 'exit 4' |\n  sort", 4),
            ("set -eu; IFS=x; sh -c 'exit 5' | cat", 5),
            ("(exit 6) | cat", 6),
            // This `q` is text, not the command that ends `sed`.
            ("sh -c 'exit 8' | sed 's/quiet/q/'", 8),
            ("sh -c 'exit 8' | sed -n -e p /dev/null -e 's/a/b/'", 8),
            ("sh -c 'exit 8' | sed -n -e p -e 's/a/b/' /dev/null", 8),
            ("git -C / -c a.b=log no-such-verb 2>/dev/null | cat", 1),
            ("false | grep -c x || false; (exit 9) | cat", 9),
        ] {
            if !runs_here(command) {
                continue;
            }
            let Some((status, text)) = run(command) else {
                return;
            };
            assert_eq!(status, code, "{command}: {text}");
            assert!(text.contains("[pipeline exit statuses: "), "{command}");
        }
    }

    #[test]
    fn ordinary_pipelines_keep_their_result_and_output() {
        for (command, code) in [
            ("yes | head -n 2 > /dev/null", 0),
            ("yes 2>&1 | grep -q y", 0),
            ("yes | sed 2q > /dev/null", 0),
            ("false || true", 0),
            ("false | cat || true", 0),
            ("true || false | cat", 0),
            ("echo a | grep b | wc -l > /dev/null", 0),
            ("echo a | env LC_ALL=C /usr/bin/grep b | cat", 0),
            ("echo a | env -u LC_ALL grep b | cat", 0),
            ("echo /dev/null | xargs -n 1 grep b | cat", 0),
            ("echo a | 2>/dev/null grep b | cat", 0),
            ("command -v no-such-program | cat", 0),
            ("type no-such-program 2>/dev/null | cat", 0),
            ("echo a | 2> /dev/null LC_ALL=C grep b | cat", 0),
            ("false | cat; true", 0),
            ("false | cat & wait", 0),
            ("if false | cat; then true; fi", 0),
            ("true | false", 1),
            ("! true | false", 0),
            ("exit 0; false | cat", 0),
            ("echo 'a | b' > /dev/null", 0),
            ("cat <<'E' | cat > /dev/null\nfalse | x\nE", 0),
        ] {
            let Some((status, text)) = run(command) else {
                return;
            };
            assert_eq!((status, text.as_str()), (code, ""), "{command}");
        }
    }

    #[test]
    fn options_and_file_names_are_not_commands() {
        let words = |text: &str| text.split(' ').map(String::from).collect::<Vec<_>>();
        for text in [
            "git diff",
            "git -C sub diff",
            "git -c a.b=c --no-pager grep x",
            "env -u LC_ALL -i A=b grep x",
            "command -v cargo",
            "sudo command -V cargo",
            "sudo -u me nice -n 5 /bin/grep x",
            "timeout -k 5 30 git diff",
            "xargs -0 -I {} grep x {}",
        ] {
            assert_eq!(kind(&words(text)), Stage::Answers, "{text}");
        }
        for text in [
            "git push",
            "systemctl restart x",
            "dpkg -i x.deb",
            "command cargo test",
            "command cargo test",
            "timeout 30 cargo test",
            "xargs -n1 cargo test",
            "env",
            "git -C diff push",
            "git -C sub commit",
        ] {
            assert_eq!(kind(&words(text)), Stage::Work, "{text}");
        }
        for text in [
            "sed 5q",
            "sed -n p;5q",
            "sed -n -e p -e $q",
            "sed /end/q",
            "sed /x/{p;q}",
        ] {
            assert!(stops_early(&words(text)), "{text}");
        }
        for text in [
            "sed s/a/q/",
            "sed s/quiet/x/",
            "sed -n p query",
            "sed -e p q",
        ] {
            assert!(!stops_early(&words(text)), "{text}");
        }
    }

    #[test]
    fn a_doubtful_status_is_shown_without_failing_the_command() {
        for command in [
            // The writer may only have lost its reader.
            "sh -c 'exit 101' | head -5",
            "ls /absent 2>/dev/null | cat",
            "grep x /absent 2>/dev/null | cat",
            "git ls-remote --exit-code /absent 2>/dev/null | cat",
            "for f in a; do echo a | grep b; done | cat",
            "G=grep; echo a | $G b | cat",
            "echo a | \"${G:-grep}\" b | cat",
            "echo a | `echo grep` b | cat",
            "find_b() { grep b; }; echo a | find_b | cat",
            "true\nfunction find_b { grep b; }\necho a | find_b | cat",
        ] {
            let Some((status, text)) = run(command) else {
                return;
            };
            assert_eq!(status, 0, "{command}");
            assert!(
                text.starts_with("\n[pipeline exit statuses: "),
                "{command}: {text}"
            );
        }
    }
}
