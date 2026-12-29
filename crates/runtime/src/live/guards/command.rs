// SPDX-License-Identifier: AGPL-3.0-only
//! Guess what a shell command did to unchecked work. This only decides
//! whether a reminder is due. It is no sandbox and grants nothing.
//!
//! Only well-known inspection and file commands are recognised. Everything
//! else counts as running the work, because a needless reminder costs a turn
//! and there are far too many build and test tools to list. It covers how
//! commands are usually written, not the whole shell language. A rare form
//! that it misreads costs or saves one reminder and nothing else.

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

/// Commands nested more deeply than this are not worth reading.
const DEPTH: usize = 8;

pub(super) fn effect(command: &str) -> Effect {
    read(command, 0)
}

fn read(text: &str, depth: usize) -> Effect {
    if depth > DEPTH {
        return Run;
    }
    let Some(parts) = Lexer::new(text, depth).split() else {
        return Run;
    };
    let (mut total, mut pipeline) = (Look, Look);
    for part in parts {
        let mut effect = program(&part.words, part.input.as_deref(), depth);
        // `cargo test > log` captures evidence. `echo x > file` edits.
        if part.writes {
            effect = effect.max(Change);
        }
        effect = effect.max(part.nested);
        // A redirect after `done` captures the whole block.
        let closes = matches!(
            part.words.first().map(String::as_str),
            Some("done" | "fi" | "esac" | "}")
        );
        if part.joined || closes {
            pipeline = pipeline.max(effect);
        } else {
            total = total.then(pipeline);
            pipeline = effect;
        }
    }
    total.then(pipeline)
}

/// One simple command.
#[derive(Default)]
struct Part {
    words: Vec<String>,
    /// Redirects its output to a file worth keeping.
    writes: bool,
    /// The effect of any command substitution.
    nested: Effect,
    /// The text of a here-document or here-string.
    input: Option<String>,
    /// Belongs to the same pipeline or block as the part before it.
    joined: bool,
}

fn program(words: &[String], input: Option<&str>, depth: usize) -> Effect {
    if depth > DEPTH {
        return Run;
    }
    let mut words = words;
    let (name, args) = loop {
        let Some((first, rest)) = words.split_first() else {
            return Look;
        };
        // `./test` is the work itself. `/bin/test` is not.
        let name = ["/usr/bin/", "/bin/"]
            .iter()
            .find_map(|dir| first.strip_prefix(dir))
            .unwrap_or(first);
        words = match name {
            word if leads(word) => rest,
            word if assigns(word) => rest,
            "for" | "case" | "select" | "done" | "fi" | "esac" | "}" => return Look,
            "command" if rest.first().is_some_and(|w| w == "-v" || w == "-V") => return Look,
            "env" | "sudo" | "nohup" | "nice" | "time" | "timeout" | "stdbuf" | "command"
            | "exec" | "xargs" => wrapped(name, rest),
            word => break (word, rest),
        };
    };
    let has = |flag: &str| args.iter().any(|arg| arg == flag);
    if let [only] = args
        && !name.contains('/')
        && matches!(only.as_str(), "--version" | "-V")
    {
        return Look;
    }
    match name {
        "sort" if has_flag(args, "bcCdfghiMmnRrsuVz", 'o') || long(args, "--output") => Change,
        "uniq" if operands(args, &["-f", "-s", "-w"]) > 1 => Change,
        "tree" | "less" if has("-o") || has("-O") => Change,
        "ls" | "pwd" | "cat" | "head" | "tail" | "wc" | "stat" | "echo" | "printf" | "grep"
        | "egrep" | "fgrep" | "rg" | "sort" | "uniq" | "cut" | "tr" | "nl" | "less" | "more"
        | "file" | "du" | "df" | "tree" | "which" | "type" | "whoami" | "id" | "uname"
        | "hostname" | "date" | "printenv" | "basename" | "dirname" | "realpath" | "readlink"
        | "ps" | "test" | "[" | "[[" | "true" | ":" | "cd" | "pushd" | "popd" | "export"
        | "set" | "unset" | "sleep" | "exit" => Look,
        "tee" | "mv" | "cp" | "rm" | "rmdir" | "mkdir" | "touch" | "chmod" | "chown" | "ln"
        | "patch" | "install" | "truncate" => {
            let mut paths = args.iter().filter(|arg| !arg.starts_with('-')).peekable();
            // `tee` alone only copies its input to its output.
            let kept = if paths.peek().is_none() {
                name != "tee"
            } else {
                paths.any(|path| !scratch(path))
            };
            if kept { Change } else { Look }
        }
        "sed" if has_flag(args, "nrEsuz", 'i') || long(args, "--in-place") => Change,
        "sed" if args.iter().any(|arg| sed_writes(arg)) => Change,
        "awk" | "gawk" if has("inplace") || args.iter().any(|arg| prints_to_file(arg)) => Change,
        "sed" | "awk" | "gawk" => Look,
        "find" => find(args, depth),
        "git" => git(args),
        "bash" | "sh" | "zsh" | "dash" => {
            let script =
                |arg: &String| arg.starts_with('-') && !arg.starts_with("--") && arg.contains('c');
            match args.iter().position(script) {
                Some(at) => args.get(at + 1).map(String::as_str),
                None => input.filter(|_| args.iter().all(|arg| arg.starts_with('-'))),
            }
            .map_or(Run, |script| read(script, depth + 1))
        }
        _ => match name.trim_end_matches(|c: char| c == '.' || c.is_ascii_digit()) {
            "perl" | "ruby" if has_flag(args, "pnlaw0", 'i') => Change,
            "python" | "node" | "perl" | "ruby" => {
                // Python takes code after `-c`, also as in `-Bc`. The others
                // take it after `-e`, also as in `-ne`.
                let (before, flag) = if name.starts_with("python") {
                    ("bBdEiIOqsSuvx", "c")
                } else {
                    ("pnlaw0", "e")
                };
                let inline = |arg: &String| {
                    arg == "--eval"
                        || arg
                            .strip_prefix('-')
                            .is_some_and(|f| f.trim_start_matches(|c| before.contains(c)) == flag)
                };
                let code = match args.iter().position(inline) {
                    Some(at) => args.get(at + 1).map(String::as_str),
                    None => input.filter(|_| args.iter().all(|arg| arg.starts_with('-'))),
                };
                if code.is_some_and(saves) { Change } else { Run }
            }
            _ => Run,
        },
    }
}

/// Takes the actions of `find` in order. Each may start a command of its own.
fn find(args: &[String], depth: usize) -> Effect {
    let mut total = Look;
    let mut args = args;
    while let Some((action, rest)) = args.split_first() {
        args = rest;
        match action.as_str() {
            "-delete" | "-fprint" | "-fprint0" | "-fprintf" | "-fls" => total = Change,
            "-exec" | "-execdir" | "-ok" | "-okdir" => {
                let end = rest.iter().position(|word| word == ";" || word == "+");
                let (command, after) = rest.split_at(end.unwrap_or(rest.len()));
                total = total.then(program(command, None, depth + 1));
                args = after;
            }
            _ => {}
        }
    }
    total
}

/// The command that a wrapper such as `sudo` or `xargs` starts.
fn wrapped<'a>(wrapper: &str, mut words: &'a [String]) -> &'a [String] {
    // These options take the next word as their value.
    let valued: &[&str] = match wrapper {
        "env" => &["-u", "--unset", "-C", "--chdir"],
        "sudo" => &[
            "-u", "--user", "-g", "--group", "-h", "-p", "-D", "-C", "-T",
        ],
        "nice" => &["-n", "--adjustment"],
        "time" => &["-f", "--format", "-o", "--output"],
        "timeout" => &["-s", "--signal", "-k", "--kill-after"],
        "stdbuf" => &["-i", "-o", "-e"],
        "exec" => &["-a"],
        "xargs" => &["-I", "-n", "-P", "-L", "-s", "-d", "-a", "-E"],
        _ => &[],
    };
    while let Some((word, rest)) = words.split_first() {
        words = if valued.contains(&word.as_str()) {
            rest.get(1..).unwrap_or_default()
        } else if word.starts_with(|c: char| c == '-' || c.is_ascii_digit()) || assigns(word) {
            rest
        } else {
            break;
        };
    }
    words
}

/// Git never runs the work. It only changes files by moving between versions.
fn git(args: &[String]) -> Effect {
    let mut args = args;
    let (verb, args) = loop {
        match args {
            [flag, _, rest @ ..]
                if matches!(
                    flag.as_str(),
                    "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace" | "--config-env"
                ) =>
            {
                args = rest;
            }
            [flag, rest @ ..] if flag.starts_with('-') => args = rest,
            [verb, rest @ ..] => break (verb.as_str(), rest),
            [] => return Look,
        }
    };
    let has = |flags: &[&str]| args.iter().any(|arg| flags.contains(&arg.as_str()));
    let changes = match verb {
        "diff" | "log" | "show" => long(args, "--output"),
        "am" | "checkout-index" | "cherry-pick" | "clone" | "merge" | "mv" | "pull" | "rebase"
        | "revert" => true,
        "archive" => has(&["-o"]) || long(args, "--output"),
        "format-patch" => !has(&["--stdout"]),
        "read-tree" => has(&["-u"]),
        "submodule" => has(&["add", "update"]),
        "clean" => !has(&["-n", "--dry-run"]),
        "rm" => !has(&["--cached", "-n", "--dry-run"]),
        "apply" => !has(&["--check", "--cached", "--stat", "--numstat", "--summary"]),
        // A new branch keeps the files unless it starts at another revision.
        "checkout" | "switch" if has(&["-b", "-B", "-c", "-C", "--create", "--force-create"]) => {
            let mut names = args.iter().filter(|arg| !arg.starts_with('-'));
            names
                .nth(1)
                .is_some_and(|start| start != "HEAD" && start != "@")
        }
        "checkout" | "switch" => true,
        "restore" => !has(&["--staged", "-S"]) || has(&["--worktree", "-W"]),
        "reset" => has(&["--hard", "--merge", "--keep"]),
        // Saving a stash takes the changes out of the files.
        "stash" => !has(&["list", "show", "drop", "clear", "create", "store"]),
        // It runs the command that follows on each revision.
        "bisect" if has(&["run"]) => return Run,
        "bisect" => has(&["start", "good", "bad", "old", "new", "skip", "reset"]),
        _ => false,
    };
    if changes { Change } else { Look }
}

/// Whether a short flag is set, alone, with a value as in `-i.bak` or in a
/// cluster such as `-pi`. `before` lists flags without a value of their own.
fn has_flag(args: &[String], before: &str, flag: char) -> bool {
    args.iter().any(|arg| {
        arg.strip_prefix('-').is_some_and(|flags| {
            flags
                .trim_start_matches(|c| before.contains(c))
                .starts_with(flag)
        })
    })
}

/// Whether a long option is set, with or without `=value`.
fn long(args: &[String], option: &str) -> bool {
    args.iter().any(|arg| {
        arg.strip_prefix(option)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('='))
    })
}

/// How many arguments are neither options nor the values of `valued` ones.
fn operands(args: &[String], valued: &[&str]) -> usize {
    let mut count = 0;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if valued.contains(&arg.as_str()) {
            args.next();
        } else if arg == "-" || !arg.starts_with('-') {
            count += 1;
        }
    }
    count
}

/// Whether a sed script is `w file`, after an optional address, or a
/// substitution that ends with it.
fn sed_writes(script: &str) -> bool {
    let command = script.trim_start_matches(|c: char| c.is_ascii_digit() || " ,$".contains(c));
    let flags = command.strip_prefix('s').and_then(|rest| {
        let mark = rest.chars().next().filter(char::is_ascii_punctuation)?;
        rest.splitn(4, mark).nth(3)
    });
    flags
        .map_or(command, |f| {
            f.trim_start_matches(|c: char| c.is_ascii_digit() || "gpiImMe".contains(c))
        })
        .strip_prefix('w')
        .is_some_and(|file| file.starts_with(' ') && !scratch(file.trim_start()))
}

/// Whether an awk program prints into a named file.
fn prints_to_file(program: &str) -> bool {
    program.split("print").skip(1).any(|rest| {
        let statement = rest.split([';', '}', '\n']).next().unwrap_or_default();
        statement.split_once('>').is_some_and(|(_, target)| {
            let target = target.trim_start_matches('>').trim_start();
            target.strip_prefix('"').is_some_and(|path| !scratch(path))
        })
    })
}

/// Whether inline Python, JavaScript, Perl or Ruby plainly saves a file.
fn saves(code: &str) -> bool {
    const CALLS: [&str; 7] = [
        "write_text(",
        "write_bytes(",
        "writeFile",
        "File.write(",
        "os.remove(",
        "os.rename(",
        "shutil.",
    ];
    const MODES: [&str; 6] = ["'w'", "\"w\"", "'a'", "\"a\"", "'wb'", "\"wb\""];
    CALLS.iter().any(|call| code.contains(call))
        || code.contains("open(") && MODES.iter().any(|mode| code.contains(mode))
}

/// Not part of the work.
fn scratch(path: &str) -> bool {
    (path.starts_with("/dev/") || path.starts_with("/tmp/")) && !path.contains("..")
}

/// Shell words that a command can follow.
fn leads(word: &str) -> bool {
    matches!(
        word,
        "then" | "do" | "else" | "if" | "elif" | "while" | "until" | "!" | "{"
    )
}

fn assigns(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty()
            && !name.starts_with(|c: char| c.is_ascii_digit())
            && name.chars().all(|c| c == '_' || c.is_ascii_alphanumeric())
    })
}

/// What the word after a redirect names.
enum Target {
    Write,
    /// `>&2` joins two streams, but `>&file` writes both to a file.
    Join,
    Read,
    Text,
    Document {
        tabs: bool,
    },
}

struct Document {
    part: usize,
    end: String,
    tabs: bool,
    /// The shell runs substitutions in it, unless its end word is quoted.
    expands: bool,
}

/// Splits enough of the shell's grammar to find each command and its words.
struct Lexer<'a> {
    rest: &'a str,
    depth: usize,
    parts: Vec<Part>,
    part: Part,
    word: Option<String>,
    /// Some of the word was quoted.
    quoted: bool,
    target: Option<Target>,
    documents: Vec<Document>,
}

impl<'a> Lexer<'a> {
    fn new(rest: &'a str, depth: usize) -> Self {
        Self {
            rest,
            depth,
            parts: vec![],
            part: Part::default(),
            word: None,
            quoted: false,
            target: None,
            documents: vec![],
        }
    }

    fn take(&mut self, prefix: &str) -> bool {
        let rest = self.rest.strip_prefix(prefix);
        self.rest = rest.unwrap_or(self.rest);
        rest.is_some()
    }

    fn next(&mut self) -> Option<char> {
        let mut chars = self.rest.chars();
        let next = chars.next();
        self.rest = chars.as_str();
        next
    }

    /// The text before `end`, which is consumed too.
    fn until(&mut self, end: char) -> Option<&'a str> {
        let (text, rest) = self.rest.split_once(end)?;
        self.rest = rest;
        Some(text)
    }

    fn push(&mut self, text: &str) {
        self.word.get_or_insert_default().push_str(text);
    }

    /// `None` when the text is not a complete command.
    fn split(mut self) -> Option<Vec<Part>> {
        let mut block = false;
        let mut open = 0_usize;
        while let Some(c) = self.next() {
            match c {
                '\\' if self.take("\n") => {}
                // `<` compares here, and `&&` joins two conditions.
                ';' | '&' | '|' | '<' | '>' | '(' | ')' | '\n' if self.compares() => {
                    self.end_word();
                }
                '(' if self.word.is_none() && self.take("(") => {
                    // Arithmetic, as in `((a > b))`.
                    self.rest = self.rest.split_once("))")?.1;
                }
                '\\' => {
                    self.quoted = true;
                    let next = self.next()?;
                    self.push(next.encode_utf8(&mut [0; 4]));
                }
                '\'' => {
                    self.quoted = true;
                    let text = self.until('\'')?;
                    self.push(text);
                }
                '"' => self.string()?,
                '$' if self.take("(") => self.substitution()?,
                '`' => self.backticks()?,
                '#' if self.word.is_none() => {
                    let end = self.rest.find('\n').unwrap_or(self.rest.len());
                    self.rest = &self.rest[end..];
                }
                '\n' => {
                    self.end_part();
                    // A pipeline may continue on the next line. A block does not.
                    self.part.joined &= !block;
                    block = false;
                    self.bodies();
                }
                c if c.is_whitespace() => self.end_word(),
                ';' | '(' => {
                    self.end_part();
                    self.part.joined &= c == '(';
                    open += usize::from(c == '(');
                }
                ')' if open == 0 => self.pattern(),
                ')' => {
                    open -= 1;
                    self.end_part();
                    self.part.joined = true;
                    block = true;
                }
                '|' => {
                    self.end_part();
                    self.part.joined = !self.take("|");
                    self.take("&");
                    block = false;
                }
                '&' if self.take(">") => self.write(),
                '&' => {
                    self.take("&");
                    self.end_part();
                    self.part.joined = false;
                }
                '>' => {
                    // The number in `2>` is a descriptor.
                    if let Some(word) = &self.word
                        && word.bytes().all(|b| b.is_ascii_digit())
                    {
                        self.word = None;
                    }
                    self.write();
                }
                '<' => {
                    self.end_word();
                    if self.take("(") {
                        self.substitution()?;
                    } else if self.take("<<") {
                        self.target = Some(Target::Text);
                    } else if self.take("<") {
                        let tabs = self.take("-");
                        self.target = Some(Target::Document { tabs });
                    } else {
                        self.take("&");
                        self.target = Some(Target::Read);
                    }
                }
                c => self.push(c.encode_utf8(&mut [0; 4])),
            }
        }
        self.end_word();
        if self.compares() {
            return None;
        }
        self.end_part();
        Some(self.parts)
    }

    fn write(&mut self) {
        self.end_word();
        // `>>` appends and `>|` overwrites.
        let _ = self.take(">") || self.take("|");
        self.target = Some(if self.take("&") {
            Target::Join
        } else {
            Target::Write
        });
    }

    /// Inside `[[ ]]`.
    fn compares(&self) -> bool {
        let first = self.part.words.iter().find(|word| !leads(word));
        first.is_some_and(|word| word == "[[")
            && self.part.words.last().is_none_or(|word| word != "]]")
            && self.word.as_deref() != Some("]]")
    }

    fn string(&mut self) -> Option<()> {
        self.quoted = true;
        self.push("");
        loop {
            match self.next()? {
                '"' => return Some(()),
                '\\' => match self.next()? {
                    '\n' => {}
                    c @ ('"' | '\\' | '$' | '`') => self.push(c.encode_utf8(&mut [0; 4])),
                    c => {
                        self.push("\\");
                        self.push(c.encode_utf8(&mut [0; 4]));
                    }
                },
                '$' if self.take("(") => self.substitution()?,
                '`' => self.backticks()?,
                c => self.push(c.encode_utf8(&mut [0; 4])),
            }
        }
    }

    fn substitution(&mut self) -> Option<()> {
        let mut open = 1;
        let end = self.rest.find(|c| {
            open += match c {
                '(' => 1,
                ')' => -1,
                _ => 0,
            };
            open == 0
        })?;
        let text = &self.rest[..end];
        self.rest = &self.rest[end + 1..];
        // `$((1 + 2))` runs nothing.
        if !(text.starts_with('(') && text.ends_with(')')) {
            self.nest(text);
        }
        self.push("$");
        Some(())
    }

    fn backticks(&mut self) -> Option<()> {
        let text = self.until('`')?;
        self.nest(text);
        self.push("$");
        Some(())
    }

    fn nest(&mut self, text: &str) {
        self.part.nested = self.part.nested.max(read(text, self.depth + 1));
    }

    /// The effect of the substitutions in a here-document.
    fn expansions(mut self) -> Effect {
        while let Some(c) = self.next() {
            let read = match c {
                '\\' => self.next().map(|_| ()),
                '$' if self.take("(") => self.substitution(),
                '`' => self.backticks(),
                _ => Some(()),
            };
            if read.is_none() {
                return Run;
            }
        }
        self.part.nested
    }

    fn end_word(&mut self) {
        let quoted = std::mem::take(&mut self.quoted);
        let Some(word) = self.word.take() else {
            return;
        };
        match self.target.take() {
            None => self.part.words.push(word),
            Some(Target::Read) => {}
            Some(Target::Join) if word.bytes().all(|b| b == b'-' || b.is_ascii_digit()) => {}
            Some(Target::Write | Target::Join) => self.part.writes |= !scratch(&word),
            Some(Target::Text) => self.part.input = Some(word),
            Some(Target::Document { tabs }) => {
                self.part.input = Some(String::new());
                self.documents.push(Document {
                    part: self.parts.len(),
                    end: word,
                    tabs,
                    expands: !quoted,
                });
            }
        }
    }

    fn end_part(&mut self) {
        self.end_word();
        self.target = None;
        let part = &self.part;
        if !part.words.is_empty() || part.writes || part.nested != Look || part.input.is_some() {
            self.parts.push(std::mem::take(&mut self.part));
        }
    }

    /// Drops the pattern of a `case` arm, as in `a | b) command`.
    fn pattern(&mut self) {
        self.end_word();
        while self.part.joined {
            self.part = self.parts.pop().unwrap_or_default();
        }
        // The header can still run something, as in `case $(command) in a)`.
        self.part.words.clear();
        self.end_part();
        self.part.joined = false;
    }

    /// Reads the here-documents announced on the line that just ended.
    fn bodies(&mut self) {
        for document in std::mem::take(&mut self.documents) {
            let mut at = 0;
            let end = self.rest.split_inclusive('\n').find_map(|line| {
                let start = at;
                at += line.len();
                let line = line.strip_suffix('\n').unwrap_or(line);
                let line = if document.tabs {
                    line.trim_start_matches('\t')
                } else {
                    line
                };
                (line == document.end).then_some(start)
            });
            let end = end.unwrap_or(at);
            // A malformed `case` pattern can have dropped its command.
            if let Some(part) = self.parts.get_mut(document.part) {
                let body = &self.rest[..end];
                part.input = Some(body.to_owned());
                if document.expands {
                    let effect = Lexer::new(body, self.depth).expansions();
                    part.nested = part.nested.max(effect);
                }
            }
            self.rest = &self.rest[at..];
        }
    }
}
