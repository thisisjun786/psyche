// SPDX-License-Identifier: AGPL-3.0-only
//! Which files a call of an agent writes into. It reads ordinary commands and is no guard: one
//! that it cannot read counts as writing into every file it names if it redirects anything.
use psys_tools::shell::{git_verb, program, split};
use std::path::{Component, Path, PathBuf};

/// Programs that run a script they are given in the command.
const SCRIPTS: [&str; 6] = ["python", "node", "ruby", "perl", "deno", "bun"];

/// Where the words of a call went.
#[derive(Debug, Default)]
pub(super) struct Into {
    files: Vec<String>,
    /// What only names its files somewhere in it, such as a script.
    text: String,
}

/// A path without the steps that change nothing.
fn steps(path: &str) -> PathBuf {
    let steps = Path::new(path).components();
    steps.filter(|one| *one != Component::CurDir).collect()
}

/// Whether both can be the same file. A path may begin in any folder above it.
fn same(written: &str, address: &str) -> bool {
    let (one, other) = (steps(written), steps(address));
    // Where these lead is not known here.
    let open = written.contains(['$', '~']) || one.components().any(|s| s == Component::ParentDir);
    match open {
        true => one.file_name() == other.file_name(),
        false => one.ends_with(&other) || other.ends_with(&one),
    }
}

/// Whether the name stands in the text as a whole, and not as a part of another name.
fn names(text: &str, name: &str) -> bool {
    let part = |c: char| c.is_alphanumeric() || "_-~".contains(c);
    !name.is_empty()
        && text.match_indices(name).any(|(at, _)| {
            let (before, after) = (&text[..at], &text[at + name.len()..]);
            let mut next = after.chars();
            let longer = match next.next() {
                Some('.') => next.next().is_some_and(part),
                Some(c) => part(c),
                None => false,
            };
            !longer && !before.ends_with(|c| part(c) || c == '.')
        })
}

impl Into {
    pub fn text(text: String) -> Self {
        let files = vec![];
        Self { files, text }
    }

    pub fn holds(&self, address: &str) -> bool {
        let name = steps(address);
        let name = name.file_name().unwrap_or_default().to_string_lossy();
        self.files.iter().any(|file| same(file, address)) || names(&self.text, &name)
    }
}

pub(super) fn file(path: &str) -> Into {
    Into {
        files: vec![path.into()],
        text: String::new(),
    }
}

/// The command without the texts that stand below it, and those texts.
fn below(command: &str) -> (String, String) {
    let (mut kept, mut texts) = (String::new(), String::new());
    let mut lines = command.lines();
    while let Some(line) = lines.next() {
        let (mut rest, mut ends) = (line, vec![]);
        while let Some((before, after)) = rest.split_once("<<") {
            kept.push_str(before);
            if let Some(after) = after.strip_prefix('<') {
                kept.push(' ');
                rest = after;
                continue;
            }
            let word = after.trim_start_matches('-').trim_start();
            let plain = word.trim_start_matches(['\'', '"', '\\']);
            let stop = |c: char| c.is_whitespace() || "'\";|&<>()".contains(c);
            let (end, left) = plain.split_at(plain.find(stop).unwrap_or(plain.len()));
            if !end.is_empty() && lines.clone().any(|line| line.trim() == end) {
                ends.push(end);
                rest = left.trim_start_matches(['\'', '"']);
            } else {
                kept.push_str("<<");
                rest = after;
            }
        }
        kept.push_str(rest);
        kept.push('\n');
        for end in ends {
            for line in lines.by_ref().take_while(|line| line.trim() != end) {
                texts.push_str(line);
                texts.push('\n');
            }
        }
    }
    (kept, texts)
}

/// The files that the output of a stage goes into.
fn redirected(stage: &[String]) -> Vec<String> {
    let mut files = vec![];
    for (n, word) in stage.iter().enumerate() {
        // A word with a space in it was quoted, and holds no sign.
        let sign = word.split_once('>').filter(|(before, _)| {
            !word.contains(char::is_whitespace) && !before.ends_with(['-', '=', '<'])
        });
        let Some((_, after)) = sign else {
            continue;
        };
        let after = after.trim_start_matches(['>', '|']);
        let file = match after {
            "" => stage.get(n + 1).map_or("", String::as_str),
            "&" => continue,
            _ => after.trim_start_matches('&'),
        };
        let number = file.chars().all(|c| c.is_ascii_digit() || c == '-');
        if !number && !file.starts_with("/dev/") {
            files.push(file.to_owned());
        }
    }
    files
}

/// `-i`, `-i.old` and `-pi`, but no other option with that letter in its value.
fn in_place(arg: &str) -> bool {
    let short = arg.strip_prefix('-').unwrap_or_default();
    arg.starts_with("--in-place")
        || short
            .chars()
            .take_while(char::is_ascii_lowercase)
            .any(|c| c == 'i')
}

/// Where a command puts its own words. `None` if it only reads or runs something.
pub(super) fn shell(command: &str) -> Option<Into> {
    let (kept, below) = below(command);
    let Some((pipelines, _)) = split(&kept, true) else {
        return kept.contains('>').then(|| Into::text(command.into()));
    };
    let (mut into, mut sent) = (Into::default(), false);
    for stage in pipelines.iter().flatten() {
        into.files.extend(redirected(stage));
        let Some((name, args)) = program(stage, &[], false) else {
            continue;
        };
        let plain = args.iter().filter(|arg| !arg.starts_with('-')).cloned();
        match name {
            "tee" => into.files.extend(plain),
            "sed" | "perl" | "ruby" if args.iter().any(|arg| in_place(arg)) => {
                into.files.extend(plain)
            }
            // Words of its own, though they stand in no file.
            "git" => sent |= git_verb(args).is_some_and(|(verb, _)| verb == "commit"),
            "sh" | "bash" | "zsh" | "dash" => {
                let script = |arg: &String| {
                    arg.starts_with('-') && !arg.starts_with("--") && arg.ends_with('c')
                };
                let at = args.iter().position(script);
                if let Some(inner) = at.and_then(|at| shell(args.get(at + 1)?)) {
                    into.files.extend(inner.files);
                    into.text.push_str(&inner.text);
                    sent = true;
                }
            }
            _ if SCRIPTS.iter().any(|one| name.starts_with(one)) => {
                let script = format!("{}\n{below}", args.join("\n"));
                if script.contains("write") {
                    into.text.push_str(&script);
                }
            }
            _ => {}
        }
    }
    (sent || !into.files.is_empty() || !into.text.is_empty()).then_some(into)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_writes_only_into_the_files_it_puts_something_in() {
        for (command, writes) in [
            ("echo x >> notes/plan.md", true),
            ("echo x>plan.md", true),
            ("cd notes && echo x | tee -a plan.md", true),
            ("sed -i 's/a/b/' ./notes/plan.md", true),
            ("perl -pi -e 's/a/b/' plan.md", true),
            ("echo x > \"$HOME/notes/plan.md\"", true),
            ("bash -lc 'echo x > /home/a/notes/plan.md'", true),
            ("cat <<EOF > plan.md\nx\nEOF", true),
            ("tee plan.md <<< x", true),
            (
                "python3 - <<'EOF'\nopen('notes/plan.md','w').write('x')\nEOF",
                true,
            ),
            ("grep -i x notes/plan.md", false),
            ("grep -rin write notes/plan.md", false),
            ("grep x plan.md > found.txt", false),
            ("grep x plan.md 2>/dev/null", false),
            ("grep x plan.md 2>&1 | head", false),
            ("grep 'a -> b' plan.md", false),
            ("sed -n 's/a/b/p' plan.md", false),
            ("perl -Mstrict -ne 'print' plan.md", false),
            (
                "python3 - <<'EOF'\nprint(open('plan.md').read())\nEOF",
                false,
            ),
            ("echo x > old/plan.md", false),
            ("echo x > myplan.md; echo x > plan.md.bak", false),
            ("git commit -m 'plan.md says x'", false),
        ] {
            let into = shell(command);
            let holds = into.is_some_and(|into| into.holds("notes/plan.md"));
            assert_eq!(holds, writes, "{command}");
        }
        // What it says in a commit is still its own.
        assert!(shell("git -C a commit -m x").is_some());
        assert!(shell("git log --grep x").is_none());
    }

    #[test]
    fn a_name_in_a_text_is_not_a_part_of_another() {
        for (text, found) in [
            ("*** Update File: notes/plan.md", true),
            ("see plan.md.", true),
            ("myplan.md", false),
            (".plan.md", false),
            ("plan.md.bak", false),
            ("plan.md~", false),
        ] {
            assert_eq!(Into::text(text.into()).holds("plan.md"), found, "{text}");
        }
    }
}
