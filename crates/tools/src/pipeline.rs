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
    /// 1 is an ordinary answer, as from `grep` or `diff`.
    Answers,
    /// It only looks something up. Show the status without failing the command.
    Looks,
    /// Several commands, whose 1 may be an answer.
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
        let kind = kind(stage);
        let at = index + 1;
        let fail = if cut || kind == Stage::Looks {
            String::new()
        } else {
            format!("; psyche_f=${{psyche_s[{at}]}}")
        };
        let one = match kind {
            Stage::Answers => "1) ;; ",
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
    let leads = |word: &String| {
        matches!(word.as_str(), "env" | "command" | "time" | "nice" | "sudo")
            || word.split_once('=').is_some_and(|(name, _)| {
                !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            })
    };
    let start = stage.iter().position(|word| !leads(word));
    match stage[start.unwrap_or(stage.len())..].split_first() {
        Some((name, args)) => (name.rsplit('/').next().unwrap_or(name), args),
        None => ("", &[]),
    }
}

fn kind(stage: &[String]) -> Stage {
    let (name, args) = program(stage);
    match name {
        "grep" | "egrep" | "fgrep" | "zgrep" | "rg" | "ag" | "ack" | "diff" | "cmp" | "comm"
        | "test" | "[" | "[[" | "expr" | "pgrep" | "which" | "type" => Stage::Answers,
        "git" => match args.iter().find(|arg| !arg.starts_with('-')) {
            Some(verb) if verb == "grep" || verb == "diff" => Stage::Answers,
            _ => Stage::Work,
        },
        "cat" | "ls" | "find" | "fd" | "du" | "df" | "ps" | "stat" | "file" | "head" | "tail"
        | "tree" | "wc" | "lsof" | "readlink" | "realpath" => Stage::Looks,
        "done" | "fi" | "esac" | "}" | "{" | "for" | "while" | "until" | "if" | "case" => {
            Stage::Group
        }
        _ if name.starts_with('(') => Stage::Group,
        _ => Stage::Work,
    }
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
        "sed" => args.iter().any(|a| !a.starts_with('-') && a.contains('q')),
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

    #[test]
    fn a_failure_before_the_last_stage_is_the_result() {
        for (command, code) in [
            ("false | cat", 1),
            ("sh -c 'exit 101' 2>&1 | tail -5", 101),
            ("cd / && sh -c 'exit 7' |& tail -n 3 # the end", 7),
            ("sh -c 'exit 3' | cat | cat;\n", 3),
            ("true || echo no; sh -c 'exit 4' |\n  sort", 4),
            ("set -eu; IFS=x; sh -c 'exit 5' | cat", 5),
            ("(exit 6) | cat", 6),
            ("false | grep -c x || false; (exit 9) | cat", 9),
        ] {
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
            ("echo a | env LC_ALL=C /bin/grep b | cat", 0),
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
    fn a_doubtful_status_is_shown_without_failing_the_command() {
        for command in [
            // The writer may only have lost its reader.
            "sh -c 'exit 101' | head -5",
            "ls /absent 2>/dev/null | cat",
            "for f in a; do echo a | grep b; done | cat",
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
