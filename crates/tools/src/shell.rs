// SPDX-License-Identifier: AGPL-3.0-only
//! Minimal shell command splitter shared by pipeline status checks and output
//! spotlighting. It reads ordinary quoting, escaping, redirections, comments
//! and list separators without executing anything.

/// Split a shell command into pipelines (`Vec<Vec<String>>` stages each) and
/// report whether the final pipeline belongs to an `||` list.
///
/// Returns `None` on unclosed quotes, heredocs, trailing escapes, or (when
/// `substitutions` is `false`) command/process substitutions. When
/// `substitutions` is `true`, parentheses are tracked inside words and
/// unbalanced ones return `None`.
pub fn split(command: &str, substitutions: bool) -> Option<(Vec<Vec<Vec<String>>>, bool)> {
    let mut all = vec![vec![vec![]]];
    let (mut word, mut open, mut depth, mut either, mut ended) =
        (String::new(), false, 0_usize, false, false);
    let mut chars = command.chars().peekable();
    let flush = |all: &mut [Vec<Vec<String>>], word: &mut String, open: &mut bool| {
        if (std::mem::take(open) || !word.is_empty())
            && let Some(stage) = all.last_mut().and_then(|p| p.last_mut())
        {
            stage.push(std::mem::take(word));
        }
    };
    while let Some(c) = chars.next() {
        let space = c.is_whitespace();
        if ended && !space && c != '#' {
            all.push(vec![vec![]]);
            (either, ended) = (false, false);
        }
        match c {
            '\\' => word.extend(Some(chars.next()?).filter(|&n| n != '\n')),
            '\'' | '`' if c == '\'' || substitutions => {
                open = true;
                while let Some(n) = Some(chars.next()?).filter(|&n| n != c) {
                    word.push(n);
                }
            }
            '"' => {
                open = true;
                loop {
                    match chars.next()? {
                        '"' => break,
                        '\\' => match chars.next()? {
                            '\n' => {}
                            n @ ('$' | '`' | '"' | '\\') => word.push(n),
                            n => word.extend(['\\', n]),
                        },
                        '`' if !substitutions => return None,
                        '$' if !substitutions && chars.peek() == Some(&'(') => return None,
                        n => word.push(n),
                    }
                }
            }
            '`' => return None,
            '$' | '<' | '>' if !substitutions && chars.peek() == Some(&'(') => return None,
            '<' if chars.peek() == Some(&'<') => return None,
            '#' if word.is_empty() && !open && depth == 0 => {
                while chars.next_if(|&n| n != '\n').is_some() {}
            }
            '(' if substitutions => {
                depth += 1;
                word.push(c);
            }
            ')' if substitutions => {
                depth = depth.checked_sub(1)?;
                word.push(c);
            }
            _ if depth > 0 => word.push(c),
            '&' if word.ends_with(['>', '<']) || chars.peek() == Some(&'>') => word.push(c),
            '|' if word.ends_with('>') => word.push(c),
            '|' | '&' | ';' | '\n' => {
                flush(&mut all, &mut word, &mut open);
                match (c, chars.peek()) {
                    ('|', Some('|')) | ('&', Some('&')) => {
                        chars.next();
                        all.push(vec![vec![]]);
                        either |= c == '|';
                    }
                    ('|', _) => {
                        chars.next_if_eq(&'&');
                        all.last_mut()?.push(vec![]);
                    }
                    ('&', _) => {
                        all.push(vec![vec![]]);
                        either = false;
                    }
                    ('\n', _) if all.last().and_then(|p| p.last()).is_none_or(Vec::is_empty) => {}
                    _ => ended = true,
                }
            }
            _ if space => flush(&mut all, &mut word, &mut open),
            _ => word.push(c),
        }
    }
    flush(&mut all, &mut word, &mut open);
    (depth == 0).then_some((all, either))
}

/// The command basename and arguments of a stage after skipping assignments,
/// redirections, wrapper programs (`env`, `sudo`, `timeout`, `xargs`, ...) and
/// optional caller-supplied prefix keywords or flags.
pub fn program<'a>(
    mut rest: &'a [String],
    extra: &[&str],
    skip_flags: bool,
) -> Option<(&'a str, &'a [String])> {
    while let Some((word, args)) = rest.split_first() {
        let name = word.rsplit('/').next().unwrap_or(word);
        if word.split_once('=').is_some_and(|(v, _)| {
            !v.is_empty() && v.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        }) {
            rest = args;
            continue;
        }
        let redir = word.trim_start_matches(|c: char| c.is_ascii_digit() || c == '&');
        if redir.starts_with(['<', '>']) {
            let skip = usize::from(redir.trim_start_matches(['<', '>', '|', '&']).is_empty());
            rest = args.get(skip..).unwrap_or_default();
            continue;
        }
        if name == "command"
            && args
                .first()
                .is_some_and(|a| a.starts_with("-v") || a.starts_with("-V"))
        {
            return Some(("which", args));
        }
        let valued: &[&str] = match name {
            "command" | "nohup" => &[],
            "env" => &["-u", "--unset", "-C", "--chdir"],
            "time" => &["-f", "--format", "-o", "--output"],
            "nice" => &["-n", "--adjustment"],
            "sudo" => &["-u", "--user", "-g", "--group", "-D", "--chdir"],
            "timeout" => &["-k", "--kill-after", "-s", "--signal"],
            "stdbuf" => &["-i", "-o", "-e", "--input", "--output", "--error"],
            "xargs" => &["-I", "-n", "-P", "-L", "-d", "-s", "-a", "-E"],
            _ if extra.contains(&name) || (skip_flags && word.starts_with('-')) => {
                rest = args;
                continue;
            }
            _ => return Some((name, args)),
        };
        rest = args;
        while let Some((opt, tail)) = rest.split_first().filter(|(o, _)| o.starts_with('-')) {
            if opt == "--" {
                rest = tail;
                break;
            }
            rest = tail
                .get(usize::from(valued.contains(&opt.as_str()))..)
                .unwrap_or_default();
        }
        if name == "timeout" {
            rest = rest.get(1..).unwrap_or_default();
        }
    }
    None
}

/// The `git` subcommand and its remaining arguments after global options such as `-C folder`.
pub fn git_verb(mut args: &[String]) -> Option<(&str, &[String])> {
    while let Some((arg, rest)) = args.split_first() {
        args = match arg.as_str() {
            "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace" | "--config-env"
            | "--super-prefix" | "--attr-source" => rest.get(1..).unwrap_or_default(),
            _ if arg.starts_with('-') => rest,
            verb => return Some((verb, rest)),
        };
    }
    None
}
