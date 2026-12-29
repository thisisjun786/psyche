// SPDX-License-Identifier: AGPL-3.0-only
//! Read a `sh` command without running it. Anything this reader does not
//! understand counts as crossing, never as safe.
use super::{Crossing, Workspace, resolve};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// Stands for a value known only when the command runs.
const VALUE: char = '\u{1}';
const MAX_BYTES: usize = 64 * 1024;
const MAX_DEPTH: usize = 8;
/// How many files a pattern may be compared with.
const MAX_ENTRIES: usize = 4096;
/// How many combinations of values one command is judged with.
const MAX_FORMS: usize = 64;

pub(super) fn crossing(workspace: &Workspace, command: &str) -> Option<Crossing> {
    if command.len() > MAX_BYTES || command.contains(VALUE) {
        return Some(Crossing::Unclear);
    }
    Reader {
        workspace,
        folders: vec![workspace.root.clone()],
        names: BTreeMap::new(),
        depth: 0,
    }
    .script(command)
}

#[derive(Clone, Debug, Default)]
struct Word {
    text: String,
    /// What each [`VALUE`] in the text stands for, in order. A name also tells
    /// whether it stood in quotes. Output of a command has none.
    values: Vec<Option<(String, bool)>>,
    /// Names whose values the word takes.
    names: Vec<String>,
    /// Commands whose output becomes part of the word.
    nested: Vec<String>,
    glob: bool,
}

impl Word {
    fn dynamic(&self) -> bool {
        self.text.contains(VALUE)
    }
}

#[derive(Debug)]
enum Token {
    Word(Word),
    /// The next word is a file, and this tells whether it is written.
    Redirect(bool),
    /// Index of the text given to the command as its input.
    Input(usize),
    Break(&'static str),
}

struct Lexer {
    text: Vec<char>,
    at: usize,
    tokens: Vec<Token>,
    word: Option<Word>,
    inputs: Vec<Word>,
    /// Delimiter, whether tabs are stripped and whether the text is literal.
    waiting: Vec<(usize, String, bool, bool)>,
}

impl Lexer {
    fn new(text: &str) -> Self {
        Self {
            text: text.chars().collect(),
            at: 0,
            tokens: Vec::new(),
            word: None,
            inputs: Vec::new(),
            waiting: Vec::new(),
        }
    }

    fn peek(&self) -> Option<char> {
        self.text.get(self.at).copied()
    }

    fn next(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.at += 1;
        Some(c)
    }

    fn eat(&mut self, c: char) -> bool {
        let found = self.peek() == Some(c);
        self.at += usize::from(found);
        found
    }

    fn end_word(&mut self) {
        if let Some(word) = self.word.take() {
            self.tokens.push(Token::Word(word));
        }
    }

    fn push(&mut self, c: char) {
        self.word.get_or_insert_default().text.push(c);
    }

    /// Text that a command supplies.
    fn output(&mut self, command: String) {
        self.push(VALUE);
        let word = self.word.get_or_insert_default();
        word.values.push(None);
        word.nested.push(command);
    }

    fn separate(&mut self, by: &'static str) {
        self.end_word();
        self.tokens.push(Token::Break(by));
    }

    /// The text up to the bracket that closes the one just read.
    fn bracketed(&mut self, open: char, close: char) -> Option<String> {
        let start = self.at;
        let mut depth = 1;
        while let Some(c) = self.next() {
            match c {
                '\\' => drop(self.next()?),
                '\'' => while self.next()? != '\'' {},
                '"' => loop {
                    match self.next()? {
                        '\\' => drop(self.next()?),
                        '"' => break,
                        _ => {}
                    }
                },
                c if c == open => depth += 1,
                c if c == close => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(self.text[start..self.at - 1].iter().collect());
                    }
                }
                _ => {}
            }
        }
        None
    }

    /// Everything a `$` or a backquote can start, after that character.
    fn expansion(&mut self, start: char, quoted: bool) -> Option<()> {
        if start == '`' {
            let mut nested = String::new();
            loop {
                match self.next()? {
                    '`' => break,
                    '\\' => nested.push(self.next()?),
                    c => nested.push(c),
                }
            }
            self.output(nested);
            return Some(());
        }
        let name = match self.peek() {
            Some('(') => {
                self.at += 1;
                let nested = self.bracketed('(', ')')?;
                self.output(nested);
                return Some(());
            }
            Some('{') => {
                self.at += 1;
                let inner = self.bracketed('{', '}')?;
                let length = inner
                    .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                    .unwrap_or(inner.len());
                // A default or a replacement can hold anything.
                if inner[length..].contains(['$', '`', '/', '~', '\'', '"', '\\']) || length == 0 {
                    return None;
                }
                inner[..length].to_owned()
            }
            // These spell characters by number.
            Some('\'' | '"') if !quoted => return None,
            Some('?' | '#' | '$' | '!' | '-') => {
                self.at += 1;
                self.push('0');
                return Some(());
            }
            Some(c @ ('@' | '*' | '0'..='9')) => {
                self.at += 1;
                c.to_string()
            }
            Some(c) if c.is_ascii_alphabetic() || c == '_' => {
                let mut name = String::new();
                while let Some(c) = self
                    .peek()
                    .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
                {
                    name.push(c);
                    self.at += 1;
                }
                name
            }
            _ => {
                self.push('$');
                return Some(());
            }
        };
        if name == "PWD" {
            self.push('.');
        } else {
            self.push(VALUE);
            let word = self.word.get_or_insert_default();
            word.values.push(Some((name.clone(), quoted)));
            word.names.push(name);
        }
        Some(())
    }

    fn double_quoted(&mut self) -> Option<()> {
        self.word.get_or_insert_default();
        loop {
            match self.next()? {
                '"' => return Some(()),
                '\\' => match self.next()? {
                    '\n' => {}
                    c @ ('$' | '`' | '"' | '\\') => self.push(c),
                    c => {
                        self.push('\\');
                        self.push(c);
                    }
                },
                c @ ('$' | '`') => self.expansion(c, true)?,
                c => self.push(c),
            }
        }
    }

    fn redirect(&mut self, start: char) -> Option<()> {
        // A number before the sign names a stream.
        if let Some(word) = &self.word
            && !word.text.is_empty()
            && word.text.bytes().all(|b| b.is_ascii_digit())
        {
            self.word = None;
        }
        self.end_word();
        if self.peek() == Some('(') {
            self.at += 1;
            let nested = self.bracketed('(', ')')?;
            self.output(nested);
            return Some(());
        }
        if start == '<' && self.eat('<') {
            if self.eat('<') {
                // The next word is text, and scanned like an argument.
                return Some(());
            }
            let tabs = self.eat('-');
            while self.eat(' ') || self.eat('\t') {}
            let (mut end, mut literal) = (String::new(), false);
            while let Some(c) = self.peek() {
                match c {
                    '\'' | '"' => {
                        literal = true;
                        self.at += 1;
                        loop {
                            match self.next()? {
                                q if q == c => break,
                                other => end.push(other),
                            }
                        }
                    }
                    '\\' => {
                        literal = true;
                        self.at += 1;
                        end.push(self.next()?);
                    }
                    c if c.is_whitespace() || ";&|<>()".contains(c) => break,
                    c => {
                        self.at += 1;
                        end.push(c);
                    }
                }
            }
            if end.is_empty() {
                return None;
            }
            let index = self.inputs.len();
            self.inputs.push(Word::default());
            self.tokens.push(Token::Input(index));
            self.waiting.push((index, end, tabs, literal));
            return Some(());
        }
        let both = start == '<' && self.eat('>');
        let _ = self.eat('>') || self.eat('&') || self.eat('|');
        self.tokens.push(Token::Redirect(start == '>' || both));
        Some(())
    }

    /// Texts promised by `<<` start on the line after the command.
    fn read_inputs(&mut self) -> Option<()> {
        for (index, end, tabs, literal) in std::mem::take(&mut self.waiting) {
            let mut body = String::new();
            while self.at < self.text.len() {
                let rest = &self.text[self.at..];
                let length = rest.iter().position(|c| *c == '\n').unwrap_or(rest.len());
                let line: String = rest[..length].iter().collect();
                self.at = (self.at + length + 1).min(self.text.len());
                let line = if tabs {
                    line.trim_start_matches('\t')
                } else {
                    &line
                };
                if line == end {
                    break;
                }
                body.push_str(line);
                body.push('\n');
            }
            self.inputs[index] = if literal {
                Word {
                    text: body,
                    ..Word::default()
                }
            } else {
                let mut inner = Lexer::new(&body);
                while let Some(c) = inner.next() {
                    match c {
                        '\\' => inner.push(inner.peek().unwrap_or('\\')),
                        '$' | '`' => inner.expansion(c, true)?,
                        c => inner.push(c),
                    }
                }
                inner.word.unwrap_or_default()
            };
        }
        Some(())
    }

    fn run(mut self) -> Option<(Vec<Token>, Vec<Word>)> {
        while let Some(c) = self.next() {
            match c {
                '\n' => {
                    self.separate("\n");
                    self.read_inputs()?;
                }
                c if c.is_whitespace() => self.end_word(),
                '#' if self.word.is_none() => {
                    while self.peek().is_some_and(|c| c != '\n') {
                        self.at += 1;
                    }
                }
                '\\' => match self.next()? {
                    '\n' => {}
                    c => self.push(c),
                },
                '\'' => {
                    self.word.get_or_insert_default();
                    loop {
                        match self.next()? {
                            '\'' => break,
                            c => self.push(c),
                        }
                    }
                }
                '"' => self.double_quoted()?,
                '$' | '`' => self.expansion(c, false)?,
                '&' if self.peek() == Some('>') => {
                    self.at += 1;
                    self.redirect('>')?;
                }
                '<' | '>' => self.redirect(c)?,
                '&' if self.eat('&') => self.separate("&&"),
                '|' if self.eat('|') => self.separate("||"),
                '|' => {
                    self.eat('&');
                    self.separate("|");
                }
                '&' | ';' => self.separate(";"),
                '(' => self.separate("("),
                ')' => self.separate(")"),
                c => {
                    self.push(c);
                    if matches!(c, '*' | '?' | '[') {
                        self.word.get_or_insert_default().glob = true;
                    }
                }
            }
        }
        self.separate("\n");
        self.waiting
            .is_empty()
            .then_some((self.tokens, self.inputs))
    }
}

/// Names a shell or a system sets, which never hold a place.
const PLAIN_NAMES: &[&str] = &[
    "CI", "HOSTNAME", "IFS", "LANG", "LINENO", "PATH", "PPID", "RANDOM", "SECONDS", "TERM", "UID",
    "USER",
];

/// Folders whose programs every account on the computer uses.
const PROGRAM_FOLDERS: &[&str] = &[
    "/bin",
    "/opt/homebrew/bin",
    "/sbin",
    "/usr/bin",
    "/usr/local/bin",
    "/usr/sbin",
];

/// Programs that run the command in their arguments.
const WRAPPERS: &[&str] = &[
    "builtin", "bundle", "busybox", "bunx", "command", "env", "exec", "ionice", "nice", "nohup",
    "npx", "parallel", "pdm", "pipenv", "pnpx", "poetry", "setsid", "stdbuf", "time", "timeout",
    "uv", "uvx", "watch", "xargs",
];

/// Programs that exist to reach another machine or service.
const REMOTE: &[&str] = &[
    "ansible",
    "ansible-playbook",
    "aria2c",
    "aws",
    "az",
    "cloudflared",
    "dig",
    "doctl",
    "firebase",
    "fly",
    "flyctl",
    "ftp",
    "gcloud",
    "gh",
    "glab",
    "gsutil",
    "helm",
    "heroku",
    "host",
    "hub",
    "kubectl",
    "mail",
    "mailx",
    "mosh",
    "msmtp",
    "mutt",
    "nc",
    "ncat",
    "netcat",
    "netlify",
    "ngrok",
    "nmap",
    "nslookup",
    "ping",
    "ping6",
    "pulumi",
    "rclone",
    "restic",
    "s3cmd",
    "scp",
    "sendmail",
    "sftp",
    "socat",
    "ssh",
    "swaks",
    "tailscale",
    "telnet",
    "terraform",
    "tofu",
    "traceroute",
    "twine",
    "vercel",
    "whois",
    "wrangler",
];

/// Programs that change the computer rather than a folder.
const COMPUTER: &[&str] = &[
    "apt",
    "apt-get",
    "at",
    "brew",
    "crontab",
    "defaults",
    "dnf",
    "doas",
    "halt",
    "killall",
    "launchctl",
    "loginctl",
    "mktemp",
    "mount",
    "osascript",
    "pacman",
    "pkexec",
    "pkill",
    "port",
    "poweroff",
    "reboot",
    "security",
    "shutdown",
    "snap",
    "su",
    "sudo",
    "systemctl",
    "umount",
    "yum",
];

/// Tools whose subcommand decides whether they send something.
const PUBLISHERS: &[&str] = &[
    "buildah", "bun", "cargo", "docker", "dotnet", "flit", "gem", "gradle", "gradlew", "hatch",
    "mvn", "mvnw", "npm", "pnpm", "podman", "poetry", "skopeo", "uv", "yarn",
];

const SENDS: &[&str] = &[
    "access",
    "adduser",
    "deploy",
    "deprecate",
    "dist-tag",
    "login",
    "logout",
    "owner",
    "publish",
    "push",
    "token",
    "unpublish",
    "yank",
];

/// Folders that a build or an install makes again.
const GENERATED: &[&str] = &[
    ".build",
    ".cache",
    ".eggs",
    ".gradle",
    ".mypy_cache",
    ".next",
    ".nuxt",
    ".parcel-cache",
    ".pytest_cache",
    ".ruff_cache",
    ".tox",
    ".turbo",
    ".venv",
    "DerivedData",
    "__pycache__",
    "build",
    "coverage",
    "dist",
    "node_modules",
    "target",
    "venv",
];

/// Endings of files that only a build or an editor leaves behind.
const LEFTOVERS: &[&str] = &[
    "bak", "class", "log", "o", "obj", "orig", "pyc", "rej", "swp", "tmp",
];

/// Programs that only read the files they name.
const READERS: &[&str] = &[
    ":",
    "[",
    "[[",
    "basename",
    "bat",
    "cat",
    "cd",
    "cmp",
    "cut",
    "diff",
    "dirname",
    "du",
    "echo",
    "export",
    "fd",
    "file",
    "find",
    "head",
    "hexdump",
    "less",
    "ls",
    "md5sum",
    "more",
    "od",
    "printf",
    "readlink",
    "realpath",
    "sha256sum",
    "shasum",
    "sort",
    "stat",
    "tail",
    "test",
    "tree",
    "uniq",
    "wc",
    "xxd",
];

/// Programs whose output is a name in this folder, a number or a short label.
const LISTS: &[&str] = &[
    "basename", "cut", "date", "fd", "find", "git", "grep", "head", "id", "ls", "nproc", "pwd",
    "rg", "sort", "tail", "tr", "uname", "uniq", "wc", "whoami",
];

/// Their expressions look like paths.
const PATTERNS: &[&str] = &[
    "ag", "awk", "egrep", "fgrep", "gawk", "grep", "jq", "rg", "sed",
];

const INTERPRETERS: &[&str] = &[
    "bun", "deno", "node", "perl", "php", "python", "python2", "python3", "ruby",
];

/// Git runs an unknown name as an alias, which can be any command.
const GIT: &[&str] = &[
    "add",
    "am",
    "annotate",
    "apply",
    "archive",
    "bisect",
    "blame",
    "branch",
    "bundle",
    "cat-file",
    "check-attr",
    "check-ignore",
    "checkout",
    "cherry",
    "cherry-pick",
    "clean",
    "clone",
    "commit",
    "commit-tree",
    "config",
    "count-objects",
    "describe",
    "diff",
    "diff-files",
    "diff-index",
    "diff-tree",
    "fetch",
    "for-each-ref",
    "format-patch",
    "fsck",
    "gc",
    "grep",
    "hash-object",
    "help",
    "init",
    "lfs",
    "log",
    "ls-files",
    "ls-remote",
    "ls-tree",
    "maintenance",
    "merge",
    "merge-base",
    "merge-file",
    "merge-tree",
    "mv",
    "name-rev",
    "notes",
    "prune",
    "pull",
    "range-diff",
    "read-tree",
    "rebase",
    "reflog",
    "remote",
    "repack",
    "replace",
    "rerere",
    "reset",
    "restore",
    "rev-list",
    "rev-parse",
    "revert",
    "rm",
    "shortlog",
    "show",
    "show-branch",
    "show-ref",
    "sparse-checkout",
    "stage",
    "stash",
    "status",
    "submodule",
    "switch",
    "symbolic-ref",
    "tag",
    "update-index",
    "update-ref",
    "var",
    "verify-commit",
    "verify-tag",
    "version",
    "whatchanged",
    "worktree",
    "write-tree",
];

struct Reader<'a> {
    workspace: &'a Workspace,
    /// Every folder the next command could run in.
    folders: Vec<PathBuf>,
    /// Names the command sets.
    names: BTreeMap<String, Held>,
    depth: usize,
}

/// Everything a name may hold by now, whichever branch ran.
#[derive(Clone, Debug, Default)]
struct Held {
    texts: Vec<Word>,
    /// Part of it is only known when the command runs.
    later: bool,
}

/// One command between separators.
#[derive(Clone, Default)]
struct Simple {
    words: Vec<Word>,
    files: Vec<(Word, bool)>,
    inputs: Vec<usize>,
}

impl Reader<'_> {
    fn script(&mut self, text: &str) -> Option<Crossing> {
        if self.depth == MAX_DEPTH {
            return Some(Crossing::Unclear);
        }
        self.depth += 1;
        let result = match Lexer::new(text).run() {
            None => Some(Crossing::Unclear),
            Some((tokens, inputs)) => self.commands(tokens, &inputs),
        };
        self.depth -= 1;
        result
    }

    fn commands(&mut self, tokens: Vec<Token>, inputs: &[Word]) -> Option<Crossing> {
        let mut command = Simple::default();
        // A folder change holds only while the commands after it depend on it.
        let mut earlier: Option<Vec<PathBuf>> = None;
        let mut file = None;
        for token in tokens {
            match token {
                Token::Redirect(written) => file = Some(written),
                Token::Input(index) => command.inputs.push(index),
                Token::Word(word) => match file.take() {
                    Some(written) => command.files.push((word, written)),
                    None => command.words.push(word),
                },
                Token::Break(by) => {
                    let before = self.folders.clone();
                    let found = self.command(&std::mem::take(&mut command), inputs, by == "|");
                    if found.is_some() {
                        return found;
                    }
                    if self.folders != before {
                        earlier.get_or_insert_default().extend(before);
                    }
                    if by != "&&"
                        && let Some(before) = earlier.take()
                    {
                        self.folders.extend(before);
                        self.folders.sort();
                        self.folders.dedup();
                    }
                }
            }
        }
        None
    }

    /// Commands inside a word run first, in the same folder.
    fn nested(&mut self, word: &Word) -> Option<Crossing> {
        for script in &word.nested {
            let (folders, names) = (self.folders.clone(), self.names.clone());
            let found = self.script(script);
            (self.folders, self.names) = (folders, names);
            if found.is_some() {
                return found;
            }
        }
        None
    }

    /// Judge the command once for every value its names may hold.
    fn command(&mut self, command: &Simple, inputs: &[Word], piped: bool) -> Option<Crossing> {
        let mut forms = vec![(command.clone(), inputs.to_vec())];
        let names: BTreeSet<String> = (command.words.iter())
            .chain(command.files.iter().map(|(file, _)| file))
            .chain(command.inputs.iter().map(|index| &inputs[*index]))
            .flat_map(|word| word.names.iter().cloned())
            .collect();
        for name in names {
            let Some(held) = self.names.get(&name).filter(|held| !held.texts.is_empty()) else {
                continue;
            };
            let mut next = Vec::new();
            for (command, inputs) in &forms {
                if held.later {
                    next.push((command.clone(), inputs.clone()));
                }
                for value in &held.texts {
                    next.push(with(command, inputs, &name, value));
                }
            }
            if next.len() > MAX_FORMS {
                return Some(Crossing::Unclear);
            }
            forms = next;
        }
        forms
            .iter()
            .find_map(|(command, inputs)| self.judge(command, inputs, piped))
    }

    /// Remember a value, next to those of other branches.
    fn hold(&mut self, name: String, value: Word) {
        let later = self.later(&value);
        let held = self.names.entry(name).or_default();
        if value.dynamic() {
            held.later |= later;
        } else if held.texts.iter().all(|old| old.text != value.text) {
            held.texts.push(value);
        }
    }

    fn judge(&mut self, command: &Simple, inputs: &[Word], piped: bool) -> Option<Crossing> {
        let given = command.inputs.iter().map(|index| &inputs[*index]);
        for word in (command.words.iter())
            .chain(command.files.iter().map(|(file, _)| file))
            .chain(given)
        {
            if let found @ Some(_) = self.nested(word) {
                return found;
            }
        }
        for (file, written) in &command.files {
            if self.later(file) || self.outside(file) {
                return Some(Crossing::Outside);
            }
            if let found @ Some(_) = self.scan(file, false) {
                return found;
            }
            if *written && self.records(file) {
                return Some(Crossing::Destructive);
            }
        }
        let mut words = &command.words[..];
        while let Some((first, rest)) = words.split_first() {
            match first.text.as_str() {
                "if" | "then" | "elif" | "else" | "fi" | "while" | "until" | "do" | "done"
                | "esac" | "!" | "{" | "}" | "function" => words = rest,
                "for" | "select" => {
                    let (name, values) = rest.split_first()?;
                    for value in values.iter().skip(1) {
                        self.hold(name.text.clone(), value.clone());
                    }
                    // Without a list the arguments of the script come next.
                    if values.is_empty() {
                        self.names.entry(name.text.clone()).or_default().later = true;
                    }
                    return values.iter().find_map(|word| self.scan(word, false));
                }
                "case" => return rest.iter().find_map(|word| self.scan(word, false)),
                _ => {
                    let Some((name, value)) = assigned(first) else {
                        break;
                    };
                    if let found @ Some(_) = self.scan(first, false) {
                        return found;
                    }
                    self.hold(name, value);
                    words = rest;
                }
            }
        }
        let (program, args) = words.split_first()?;
        if program.dynamic()
            || program.text.contains(char::is_whitespace)
            || (program.glob && !matches!(program.text.as_str(), "[" | "[["))
        {
            return Some(Crossing::Unclear);
        }
        let name = match self.program(&program.text) {
            Ok(name) => name,
            Err(found) => return Some(found),
        };
        // These arguments only become text, unless another program reads it.
        if piped || !matches!(name, "echo" | "printf" | ":") {
            for (word, use_) in args.iter().zip(uses(name, args)) {
                if use_ != Use::Text
                    && let found @ Some(_) = self.scan(word, use_ == Use::Pattern)
                {
                    return found;
                }
            }
        }
        if INTERPRETERS.contains(&name) {
            for index in &command.inputs {
                if let found @ Some(_) = self.scan(&inputs[*index], false) {
                    return found;
                }
                if let found @ Some(_) = inline(name, &inputs[*index].text) {
                    return found;
                }
            }
            // A program that arrives through a pipe cannot be read here.
            if command.inputs.is_empty() && (args.is_empty() || args.iter().any(|a| a.text == "-"))
            {
                return Some(Crossing::Unclear);
            }
        }
        self.effect(name, args)
    }

    /// The name of a program that may run, wherever its command names it.
    fn program<'w>(&self, text: &'w str) -> Result<&'w str, Crossing> {
        let Some((folder, name)) = text.rsplit_once('/') else {
            return Ok(text);
        };
        // A virtual environment links to the system's own interpreter.
        let inside = !text.starts_with(['/', '~']) && !text.split('/').any(|part| part == "..");
        if inside
            || PROGRAM_FOLDERS.contains(&folder)
            || (self.folders.iter()).all(|from| self.workspace.contains(from, Path::new(text)))
        {
            Ok(name)
        } else {
            Err(Crossing::Outside)
        }
    }

    /// Judge what a known program does with these arguments.
    fn effect(&mut self, name: &str, args: &[Word]) -> Option<Crossing> {
        let has = |names: &[&str]| args.iter().any(|a| names.contains(&a.text.as_str()));
        let operands = || args.iter().filter(|a| !a.text.starts_with('-'));
        if COMPUTER.contains(&name) {
            return Some(Crossing::Outside);
        }
        if REMOTE.contains(&name) {
            return Some(Crossing::Outward);
        }
        if PUBLISHERS.contains(&name) {
            // Gradle joins the verb with the repository's name.
            let sends = |word: &str| {
                SENDS.contains(&word) || (name.starts_with("gradle") && word.starts_with("publish"))
            };
            if args.iter().any(|a| sends(&a.text)) {
                return Some(Crossing::Outward);
            }
            if has(&["-g", "--global", "global"])
                || (name == "cargo"
                    && operands()
                        .next()
                        .is_some_and(|a| matches!(a.text.as_str(), "install" | "uninstall")))
            {
                return Some(Crossing::Outside);
            }
            if has(&["prune"]) {
                return Some(Crossing::Destructive);
            }
        }
        let holds = |flag: char| {
            args.iter().any(|a| {
                a.text.starts_with('-') && !a.text.starts_with("--") && a.text.contains(flag)
            })
        };
        match name {
            // One argument holds the whole command.
            "env" if holds('S') || args.iter().any(|a| a.text.starts_with("--split")) => {
                return Some(Crossing::Unclear);
            }
            "flock" | "script" if holds('c') || has(&["--command"]) => {
                return Some(Crossing::Unclear);
            }
            "parallel" | "watch" => {
                for word in args.iter().filter(|a| a.text.contains(char::is_whitespace)) {
                    if let found @ Some(_) = self.text(std::iter::once(word)) {
                        return found;
                    }
                }
            }
            _ => {}
        }
        if WRAPPERS.contains(&name) {
            for at in 0..args.len() {
                let Ok(inner) = self.program(&args[at].text) else {
                    continue;
                };
                if let found @ Some(_) = self.effect(inner, &args[at + 1..]) {
                    return found;
                }
            }
            return None;
        }
        if INTERPRETERS.contains(&name)
            && let found @ Some(_) = args.iter().find_map(|a| inline(name, &a.text))
        {
            return found;
        }
        let reads = (READERS.contains(&name) && !(name == "sort" && holds('o')))
            || (PATTERNS.contains(&name)
                && !(name == "sed" && args.iter().any(|a| a.text.starts_with("-i"))));
        if !reads && name != "git" && args.iter().any(|a| self.records(a)) {
            return Some(Crossing::Destructive);
        }
        match name {
            "sh" | "bash" | "dash" | "zsh" | "ksh" | "fish" => {
                let flag = |a: &Word| a.text.starts_with('-') && !a.text.starts_with("--");
                if let Some(at) = args.iter().position(|a| flag(a) && a.text.contains('c')) {
                    let script = args[at + 1..].iter().find(|a| !flag(a));
                    return self.text(script.into_iter());
                }
                let reads = operands().next().is_none()
                    || args.iter().any(|a| flag(a) && a.text.contains('s'));
                (reads && !has(&["--version", "--help"])).then_some(Crossing::Unclear)
            }
            "eval" => self.text(args.iter()),
            "trap" => self.text(args.iter().take(1)),
            "alias" => (!args.is_empty()).then_some(Crossing::Unclear),
            "read" => {
                for name in operands() {
                    self.names.entry(name.text.clone()).or_default().later = true;
                }
                None
            }
            "export" | "local" | "readonly" | "declare" | "typeset" => {
                for word in args {
                    if let Some((name, value)) = assigned(word) {
                        self.hold(name, value);
                    }
                }
                None
            }
            "cd" => self.enter(args),
            "pushd" | "popd" => Some(Crossing::Outside),
            // The folder that holds this one.
            "dirname" if operands().any(|a| self.top(a)) => Some(Crossing::Outside),
            "mongosh" | "mysql" | "mysqldump" | "pg_dump" | "pg_restore" | "psql" | "redis-cli" => {
                database(args)
            }
            "curl" | "wget" | "http" | "https" | "xh" => fetch(args),
            "rsync" if args.iter().any(|a| a.text.contains(':')) => Some(Crossing::Outward),
            "rsync" if args.iter().any(|a| a.text.starts_with("--del")) => {
                Some(Crossing::Destructive)
            }
            "shred" | "srm" | "wipefs" | "fdisk" | "rimraf" => Some(Crossing::Destructive),
            _ if name.starts_with("mkfs") => Some(Crossing::Destructive),
            "rm" => {
                let recursive = args.iter().any(|a| {
                    a.text == "--recursive"
                        || (a.text.starts_with('-')
                            && !a.text.starts_with("--")
                            && a.text.contains(['r', 'R']))
                });
                self.removes(recursive, operands())
                    .then_some(Crossing::Destructive)
            }
            "mv" => operands()
                .any(|a| self.repository(a))
                .then_some(Crossing::Destructive),
            "find" => {
                if has(&["-delete"]) {
                    return Some(Crossing::Destructive);
                }
                for at in 0..args.len() {
                    if matches!(
                        args[at].text.as_str(),
                        "-exec" | "-execdir" | "-ok" | "-okdir"
                    ) {
                        // It runs for every file that is found.
                        if let Some(program) = args.get(at + 1)
                            && self.program(&program.text) == Ok("rm")
                        {
                            return Some(Crossing::Destructive);
                        }
                        if let found @ Some(_) = self.effect("command", &args[at + 1..]) {
                            return found;
                        }
                    }
                }
                None
            }
            "git" => self.git(args),
            _ => None,
        }
    }

    /// Words that the shell reads as a command.
    fn text<'w>(&mut self, words: impl Iterator<Item = &'w Word>) -> Option<Crossing> {
        let words: Vec<_> = words.collect();
        if words.is_empty() || words.iter().any(|word| word.dynamic()) {
            return Some(Crossing::Unclear);
        }
        let texts: Vec<_> = words.iter().map(|word| word.text.as_str()).collect();
        self.script(&texts.join(" "))
    }

    fn enter(&mut self, args: &[Word]) -> Option<Crossing> {
        let [to] = args else {
            return Some(Crossing::Outside);
        };
        if to.dynamic() || to.glob || to.text.starts_with('-') || self.outside(to) {
            return Some(Crossing::Outside);
        }
        let to = Path::new(&to.text);
        self.folders = (self.folders.iter())
            .filter_map(|from| resolve(from, to))
            .collect();
        None
    }

    fn removes<'w>(&self, recursive: bool, mut what: impl Iterator<Item = &'w Word>) -> bool {
        let mut any = false;
        let broad = what.any(|word| {
            any = true;
            let name = word.text.trim_end_matches('/').rsplit('/').next();
            let name = name.unwrap_or_default();
            if self.later(word) || self.repository(word) {
                return true;
            }
            let parts = || word.text.split('/');
            if !word.dynamic()
                && !parts().any(|part| part == "..")
                && parts().any(|part| GENERATED.contains(&part))
            {
                return false;
            }
            let leftover = (name.rsplit_once('.')).is_some_and(|(_, end)| LEFTOVERS.contains(&end));
            recursive || matches!(name, "" | "." | "..") || (word.glob && !leftover)
        });
        // Without a name the targets arrive while the command runs.
        broad || !any
    }

    fn git(&mut self, args: &[Word]) -> Option<Crossing> {
        let at = subcommand(args);
        let options = &args[..at.min(args.len())];
        for (n, _) in (options.iter().enumerate())
            .filter(|(_, a)| matches!(a.text.as_str(), "-c" | "--config-env"))
        {
            // Some settings hold a command that git runs.
            let value = args.get(n + 1)?.text.to_ascii_lowercase();
            if !value.starts_with("user.") && !value.starts_with("color.") {
                return Some(Crossing::Unclear);
            }
        }
        let (command, args) = args.get(at..)?.split_first()?;
        let has = |names: &[&str]| args.iter().any(|a| names.contains(&a.text.as_str()));
        let short = |flag: char| {
            args.iter().any(|a| {
                a.text.starts_with('-') && !a.text.starts_with("--") && a.text.contains(flag)
            })
        };
        let force = has(&["--force", "--discard-changes"]) || short('f');
        let destroys = match command.text.as_str() {
            "push" | "send-email" | "send-pack" | "svn" | "p4" | "request-pull" => {
                return Some(Crossing::Outward);
            }
            "lfs" if has(&["push"]) => return Some(Crossing::Outward),
            "config" if has(&["--global", "--system"]) => return Some(Crossing::Outside),
            // An alias or a helper would run later without a look at it.
            "config" => {
                return args
                    .iter()
                    .any(|a| a.text.contains('!') || a.text.starts_with("alias."))
                    .then_some(Crossing::Unclear);
            }
            "submodule" => {
                let at = args.iter().position(|a| a.text == "foreach")?;
                let script = args[at + 1..]
                    .iter()
                    .skip_while(|a| a.text.starts_with('-'));
                return self.text(script);
            }
            "bisect" => return self.effect("command", args),
            "rebase" => {
                for (at, word) in args.iter().enumerate() {
                    let found = match word.text.as_str() {
                        "-x" | "--exec" => self.text(args.get(at + 1).into_iter()),
                        text if text.starts_with("-x") || text.starts_with("--exec=") => {
                            Some(Crossing::Unclear)
                        }
                        _ => None,
                    };
                    if found.is_some() {
                        return found;
                    }
                }
                return None;
            }
            "filter-branch" | "filter-repo" => true,
            "clean" => !(has(&["--dry-run"]) || short('n')),
            "reset" => has(&["--hard", "--merge", "--keep"]),
            "stash" => has(&["drop", "clear"]),
            "reflog" => has(&["expire", "delete"]),
            "update-ref" => has(&["-d", "--stdin"]),
            "branch" => short('D') || (force && (has(&["--delete"]) || short('d'))),
            "worktree" => has(&["remove"]) && force,
            "checkout" | "switch" | "restore" => {
                let staged = has(&["--staged", "-S"]) && !has(&["--worktree", "-W"]);
                let creates = has(&["-b", "-B", "-c", "-C", "--orphan"]);
                let folder = |a: &Word| {
                    (self.folders.iter())
                        .any(|from| resolve(from, Path::new(&a.text)).is_some_and(|p| p.is_dir()))
                };
                // Changes in a whole folder go at once.
                let all = |a: &Word| {
                    let text = a.text.trim_end_matches('/');
                    matches!(text, "." | "*" | ":" | "")
                        || a.glob
                        || (a.dynamic() && a.names.is_empty())
                        || (command.text != "switch" && folder(a))
                };
                force || (!staged && !creates && args.iter().any(all))
            }
            "rm" => {
                let what = args.iter().filter(|a| !a.text.starts_with('-'));
                !has(&["--cached"]) && self.removes(short('r'), what)
            }
            other if GIT.contains(&other) => false,
            _ => return Some(Crossing::Unclear),
        };
        destroys.then_some(Crossing::Destructive)
    }

    fn repository(&self, word: &Word) -> bool {
        (self.folders.iter()).any(|from| self.workspace.repository(from, &word.text))
    }

    fn records(&self, word: &Word) -> bool {
        (self.folders.iter()).any(|from| self.workspace.records(from, &word.text))
    }

    /// Whether the word names the whole folder.
    fn top(&self, word: &Word) -> bool {
        (self.folders.iter()).any(|from| {
            resolve(from, Path::new(&word.text))
                .is_none_or(|path| self.workspace.root.starts_with(path))
        })
    }

    /// Whether the word can start with a place that is only known later. The
    /// output of a program that lists files or prints a number cannot.
    fn elsewhere(&self, word: &Word) -> bool {
        let listed = |script: &String| {
            script.split('|').all(|part| {
                let name = part.split_whitespace().next().unwrap_or_default();
                LISTS.contains(&name)
            })
        };
        self.later(word) && (!word.names.is_empty() || !word.nested.iter().all(listed))
    }

    /// Whether a pattern of file names can lead out through a link.
    fn expands_outside(&self, path: &str) -> bool {
        let parts: Vec<_> = path
            .split('/')
            .filter(|p| !matches!(*p, "" | "."))
            .collect();
        let mut left = MAX_ENTRIES;
        (self.folders.iter()).any(|from| self.follow(from, &parts, &mut left))
    }

    fn follow(&self, at: &Path, parts: &[&str], left: &mut usize) -> bool {
        let Some((part, rest)) = parts.split_first() else {
            return false;
        };
        if !part.contains(['*', '?', '[']) {
            return match resolve(at, Path::new(part)) {
                Some(next) if next.starts_with(&self.workspace.root) => {
                    self.follow(&next, rest, left)
                }
                _ => true,
            };
        }
        let Ok(entries) = at.read_dir() else {
            return false;
        };
        for entry in entries.flatten() {
            if *left == 0 {
                return true;
            }
            *left -= 1;
            let name = entry.file_name();
            if !name.to_str().is_none_or(|name| matches(part, name)) {
                continue;
            }
            let link = entry.file_type().is_ok_and(|kind| kind.is_symlink());
            let next = if link {
                resolve(at, Path::new(&name))
            } else {
                Some(entry.path())
            };
            let Some(next) = next.filter(|next| next.starts_with(&self.workspace.root)) else {
                return true;
            };
            if !rest.is_empty() && next.is_dir() && self.follow(&next, rest, left) {
                return true;
            }
        }
        false
    }

    /// Whether part of the word comes from output, input or an argument.
    fn later(&self, word: &Word) -> bool {
        !word.nested.is_empty()
            || word
                .names
                .iter()
                .any(|name| self.names.get(name).is_none_or(|held| held.later))
    }

    /// The whole word as one path.
    fn outside(&self, word: &Word) -> bool {
        !device(&word.text)
            && (self.folders.iter())
                .any(|from| !self.workspace.contains(from, Path::new(&word.text)))
    }

    /// Look for places and addresses anywhere in a word, including inside a
    /// quoted program.
    fn scan(&self, word: &Word, pattern: bool) -> Option<Crossing> {
        let known = |name: &String| {
            self.names.contains_key(name)
                || PLAIN_NAMES.contains(&name.as_str())
                || name.starts_with(|c: char| c.is_ascii_digit() || "@*".contains(c))
        };
        let text = word.text.as_str();
        // An awk program uses the same sign for its fields.
        if !pattern && !word.names.iter().all(known) {
            return Some(Crossing::Outside);
        }
        let root = self.workspace.root.to_str();
        let mut previous = None;
        let mut skip = 0;
        for (at, c) in text.char_indices() {
            let start = previous.is_none_or(|p| !in_path(p))
                // An option can hold its value, such as -I../include.
                || (at == 2 && text.starts_with('-') && !text.starts_with("--"));
            previous = Some(c);
            if at < skip || !start {
                continue;
            }
            let rest = &text[at..];
            if let Some((scheme, address)) = rest.split_once("://")
                && !scheme.is_empty()
                && scheme
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"+-.".contains(&b))
            {
                if pattern {
                    skip = text.len();
                    continue;
                }
                if !loopback(address) {
                    return Some(if scheme == "file" {
                        Crossing::Outside
                    } else {
                        Crossing::Outward
                    });
                }
                skip = at + scheme.len() + 3 + address.find(ends_path).unwrap_or(address.len());
                continue;
            }
            // The folder's own name can hold a space, which ends other paths.
            let own = root.filter(|root| rest.starts_with(root)).map(str::len);
            let own = own.filter(|n| {
                rest[*n..]
                    .chars()
                    .next()
                    .is_none_or(|c| !in_path(c) || c == '/')
            });
            let from = own.unwrap_or(0);
            let path = &rest[..from + rest[from..].find(ends_path).unwrap_or(rest.len() - from)];
            let leaves = |path: &str| {
                self.folders
                    .iter()
                    .any(|from| !self.workspace.contains(from, Path::new(path)))
            };
            let found = if path.starts_with('/') {
                let bare = path.bytes().all(|b| b == b'/');
                let top = path.trim_start_matches('/').split('/').next();
                let real = |top: &str| Path::new("/").join(top).symlink_metadata().is_ok();
                !device(path)
                    && (!bare || path.len() == text.len())
                    && (!pattern || top.is_some_and(real))
                    && leaves(path)
            } else if let Some(home) = path.strip_prefix('~') {
                home.starts_with('/')
                    || text.len() == 1
                    || (!pattern && home.starts_with(|c: char| c.is_ascii_alphabetic()))
            } else if path.split('/').any(|part| part == "..") {
                path.contains(VALUE) || leaves(path)
            } else if path.split('/').any(|part| {
                // A value next to a dot can complete `..`.
                part.contains(VALUE)
                    && part.contains('.')
                    && part.chars().all(|c| c == VALUE || c == '.')
            }) {
                true
            } else if path.starts_with(VALUE) && path[1..].starts_with('/') {
                self.elsewhere(word)
            } else if at != 0 && !text[..at].ends_with('=') || path.len() > 4096 {
                false
            } else if word.glob {
                self.expands_outside(path)
            } else {
                // Only a link can take a plain name out of the folder.
                leaves(path)
            };
            if found {
                return Some(Crossing::Outside);
            }
        }
        None
    }
}

/// Put a value in the place of a name. A bare word splits at its spaces.
fn with(command: &Simple, inputs: &[Word], name: &str, value: &Word) -> (Simple, Vec<Word>) {
    let one = |word: &Word| {
        let mut filled = Word {
            nested: word.nested.clone(),
            glob: word.glob,
            ..Word::default()
        };
        let mut values = word.values.iter();
        for c in word.text.chars() {
            if c != VALUE {
                filled.text.push(c);
                continue;
            }
            match values.next() {
                Some(Some((found, quoted))) if found == name => {
                    filled.text.push_str(&value.text);
                    filled.glob |= value.glob && !quoted;
                }
                other => {
                    filled.text.push(c);
                    let other = other.cloned().flatten();
                    filled
                        .names
                        .extend(other.iter().map(|(name, _)| name.clone()));
                    filled.values.push(other);
                }
            }
        }
        filled
    };
    let words = command.words.iter().flat_map(|word| {
        let filled = one(word);
        let bare = matches!(&word.values[..], [Some((found, false))] if found == name);
        if bare && word.text.chars().eq([VALUE]) {
            let split = value.text.split_whitespace();
            split
                .map(|text| Word {
                    text: text.to_owned(),
                    glob: filled.glob,
                    ..Word::default()
                })
                .collect()
        } else {
            vec![filled]
        }
    });
    let filled = Simple {
        words: words.collect(),
        files: (command.files.iter())
            .map(|(file, written)| (one(file), *written))
            .collect(),
        inputs: command.inputs.clone(),
    };
    (filled, inputs.iter().map(one).collect())
}

/// The name and the value in `NAME=value`.
fn assigned(word: &Word) -> Option<(String, Word)> {
    let (name, value) = word.text.split_once('=')?;
    let mut value = Word {
        text: value.to_owned(),
        ..word.clone()
    };
    let name = match name.strip_suffix('+') {
        // The earlier text comes before it.
        Some(name) => {
            value.text.insert(0, VALUE);
            value.nested.push(String::new());
            name
        }
        None => name,
    };
    let mut chars = name.chars();
    (chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_'))
    .then(|| (name.to_owned(), value))
}

fn in_path(c: char) -> bool {
    c.is_alphanumeric() || c == VALUE || "/._-~+%*?[]\\$^".contains(c)
}

fn ends_path(c: char) -> bool {
    c.is_whitespace() || "'\"`:;,()<>|&=#{}".contains(c)
}

fn device(path: &str) -> bool {
    path.starts_with("/dev/fd/")
        || matches!(
            path,
            "/dev/null"
                | "/dev/stdin"
                | "/dev/stdout"
                | "/dev/stderr"
                | "/dev/tty"
                | "/dev/zero"
                | "/dev/random"
                | "/dev/urandom"
        )
}

fn loopback(address: &str) -> bool {
    let host = address.split(['/', '?', '#']).next().unwrap_or_default();
    let host = match host.strip_prefix("[::1]") {
        Some(port) => return port.is_empty() || port.starts_with(':'),
        None => host.split(':').next().unwrap_or_default(),
    };
    // A name before an @ is an account, and the real host follows it.
    !address.contains(['@', '\\', VALUE]) && matches!(host, "localhost" | "127.0.0.1" | "0.0.0.0")
}

/// A request to this computer is part of testing a server. Every operand has
/// to be such an address, so an option this list lacks asks as well.
fn fetch(args: &[Word]) -> Option<Crossing> {
    const VALUES: &[&str] = &[
        "-A",
        "-H",
        "-X",
        "-b",
        "-c",
        "-d",
        "-m",
        "-o",
        "-u",
        "-w",
        "--connect-timeout",
        "--cookie",
        "--cookie-jar",
        "--data",
        "--data-binary",
        "--data-raw",
        "--header",
        "--json",
        "--max-time",
        "--output",
        "--request",
        "--retry",
        "--user",
        "--user-agent",
        "--write-out",
    ];
    let about = matches!(args, [only] if matches!(only.text.as_str(), "--version" | "-V" | "--help" | "-h"));
    let mut args = args.iter();
    let mut any = false;
    while let Some(word) = args.next() {
        let text = word.text.as_str();
        if VALUES.contains(&text) {
            args.next();
        } else if !text.starts_with('-') {
            let address = text.split_once("://").map_or(text, |(_, rest)| rest);
            if !loopback(address) {
                return Some(Crossing::Outward);
            }
            any = true;
        }
    }
    (!any && !about).then_some(Crossing::Outward)
}

/// A database client only leaves this computer for a named host. Addresses
/// were judged before.
fn database(args: &[Word]) -> Option<Crossing> {
    let mut args = args.iter().map(|a| a.text.as_str());
    while let Some(arg) = args.next() {
        let host = match arg {
            "-h" | "--host" => args.next(),
            _ if arg.starts_with("--host=") => arg.strip_prefix("--host="),
            _ if arg.starts_with("--") => None,
            _ => arg.strip_prefix("-h"),
        };
        if host.is_some_and(|host| !host.starts_with(['/', '.']) && !loopback(host)) {
            return Some(Crossing::Outward);
        }
    }
    None
}

/// How a program takes one of its arguments.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Use {
    /// It may name a place or an address.
    Place,
    /// An expression that can look like a path.
    Pattern,
    /// Only text, such as a commit message.
    Text,
}

/// Where the subcommand of `git` stands after its own options.
fn subcommand(args: &[Word]) -> usize {
    let mut at = 0;
    while let Some(word) = args.get(at) {
        at += match word.text.as_str() {
            "-c" | "--config-env" | "-C" | "--git-dir" | "--work-tree" | "--namespace" => 2,
            flag if flag.starts_with('-') => 1,
            _ => break,
        };
    }
    at
}

fn uses(name: &str, args: &[Word]) -> Vec<Use> {
    let mut found = vec![Use::Place; args.len()];
    let mut mark = |at: usize, use_| {
        if let Some(slot) = found.get_mut(at) {
            *slot = use_;
        }
    };
    // `-am` ends in the option that takes the next word.
    let ends = |text: &str, flags: &[char]| {
        text.len() < 6 && text.starts_with('-') && !text.starts_with("--") && text.ends_with(flags)
    };
    let mut at = 0;
    let mut name = name;
    if name == "git" {
        at = subcommand(args);
        let command = args.get(at).map_or("", |word| word.text.as_str());
        at += 1;
        match command {
            "grep" => name = "grep",
            "commit" | "tag" | "merge" | "stash" | "notes" => {
                while let Some(word) = args.get(at) {
                    let text = word.text.as_str();
                    if text == "--message" || ends(text, &['m']) {
                        at += 1;
                        mark(at, Use::Text);
                    } else if text.starts_with("--message=") || text.starts_with("-m") {
                        mark(at, Use::Text);
                    }
                    at += 1;
                }
                return found;
            }
            _ => return found,
        }
    }
    if !PATTERNS.contains(&name) {
        return found;
    }
    // An awk or sed program can open files. Any other expression only matches.
    let expression = if name.ends_with("awk") || name == "sed" {
        Use::Pattern
    } else {
        Use::Text
    };
    // One expression comes first, unless an option already gave it.
    let mut given = false;
    while let Some(word) = args.get(at) {
        let text = word.text.as_str();
        let next = at + 1;
        match text {
            "" => {}
            "--" => {}
            "--files" | "--from-file" => given = true,
            "--arg" | "--argjson" if name == "jq" => {
                mark(at + 1, expression);
                mark(at + 2, expression);
                at += 2;
            }
            "--slurpfile" | "--rawfile" if name == "jq" => {
                mark(at + 1, expression);
                at += 2;
            }
            "--regexp" | "--expression" => {
                given = true;
                mark(next, expression);
                at = next;
            }
            "--file" => {
                given = true;
                at = next;
            }
            "-g" | "-t" | "-T" | "-j" | "-F" | "-v" | "--glob" | "--iglob" | "--type"
                if name == "rg" || (name.ends_with("awk") && matches!(text, "-F" | "-v")) =>
            {
                // In rg the last two take no value.
                if name != "rg" || !matches!(text, "-F" | "-v") {
                    mark(next, expression);
                    at = next;
                }
            }
            _ if name != "jq" && ends(text, &['e']) => {
                given = true;
                mark(next, expression);
                at = next;
            }
            _ if ends(text, &['f']) => {
                given = true;
                at = next;
            }
            _ if name.ends_with(['p', 'g']) && ends(text, &['A', 'B', 'C', 'm']) => {
                mark(next, expression);
                at = next;
            }
            _ if text.starts_with("--regexp=") || text.starts_with("--expression=") => {
                given = true;
                mark(at, expression);
            }
            _ if ["-e", "-g", "--glob=", "--include=", "--exclude"]
                .iter()
                .any(|flag| text.starts_with(flag)) =>
            {
                given |= text.starts_with("-e");
                mark(at, expression);
            }
            _ if text.starts_with('-') => {}
            _ if !given => {
                given = true;
                mark(at, expression);
            }
            _ => {}
        }
        at += 1;
    }
    found
}

/// Match one file name against `*` and `?`. A set in brackets matches anything.
fn matches(pattern: &str, name: &str) -> bool {
    if pattern.contains('[') {
        return true;
    }
    let Some(c) = pattern.chars().next() else {
        return name.is_empty();
    };
    let rest = &pattern[c.len_utf8()..];
    match c {
        '*' => (name.char_indices().map(|(at, _)| at))
            .chain([name.len()])
            .any(|at| matches(rest, &name[at..])),
        _ => name
            .chars()
            .next()
            .is_some_and(|n| (c == '?' || c == n) && matches(rest, &name[n.len_utf8()..])),
    }
}

/// Judge a program written into the command. A file name is not one.
fn inline(name: &str, program: &str) -> Option<Crossing> {
    if !program.contains(|c: char| c == '(' || c.is_whitespace()) {
        return None;
    }
    let has = |parts: &[&str]| parts.iter().any(|part| program.contains(part));
    if removes_a_tree(program) || has(&[".git/"]) {
        return Some(Crossing::Destructive);
    }
    let here = ["://localhost", "://127.0.0.1", "://0.0.0.0"];
    if has(&["smtplib", "ftplib", "paramiko", "http.client", "socket."])
        || (has(&["requests.", "urlopen(", "fetch("]) && !has(&here))
    {
        return Some(Crossing::Outward);
    }
    // It starts other programs, whose command this reader does not see.
    (has(&[
        "os.system",
        "os.popen",
        "os.exec",
        "os.spawn",
        "pty.spawn",
        "subprocess",
        "child_process",
        "popen",
        "Open3",
        "shell_exec",
        "system(",
        "system ",
        "Bun.spawn",
        "Bun.$",
        "Deno.Command",
    ]) || (matches!(name, "perl" | "ruby" | "php") && program.contains('`')))
    .then_some(Crossing::Unclear)
}

fn removes_a_tree(program: &str) -> bool {
    [
        "rmtree",
        "rmSync",
        "rm_rf",
        "rm_r(",
        "rimraf",
        "remove_tree",
    ]
    .iter()
    .any(|name| program.contains(name))
}
