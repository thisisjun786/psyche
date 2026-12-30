// SPDX-License-Identifier: AGPL-3.0-only
//! Find a command that wipes the whole computer, a whole home folder or a raw
//! disk. This prevents an accident and does not contain hostile code. What the
//! reader does not understand runs, because ordinary shell work is full of it.
use std::path::{Component, Path, PathBuf};

/// Stands for an unquoted `*`.
const GLOB: char = '\u{1}';
const MAX_DEPTH: usize = 8;

/// Whether `command`, started in `folder`, is such a wipe. `homes` holds each
/// spelling of the home folder.
pub(super) fn wipes(command: &str, folder: &Path, homes: &[PathBuf]) -> bool {
    let mut reader = Reader {
        homes,
        folder: Some(folder.to_owned()),
        stayed: None,
        left: Vec::new(),
        depth: 0,
        found: false,
    };
    reader.script(command);
    reader.found
}

struct Reader<'a> {
    homes: &'a [PathBuf],
    /// Where the next command runs, if known.
    folder: Option<PathBuf>,
    /// Where it runs instead once the `&&` chain of a `cd` that fails ends.
    stayed: Option<PathBuf>,
    /// The folders that `popd` returns to.
    left: Vec<Option<PathBuf>>,
    depth: usize,
    found: bool,
}

/// Where the next word goes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Next {
    Argument,
    Source,
    Target,
}

impl Reader<'_> {
    /// Read the commands of a script in order. Quoted text stays an argument,
    /// so a message or a search that mentions a wipe is not one.
    fn script(&mut self, text: &str) {
        if self.depth == MAX_DEPTH {
            return;
        }
        self.depth += 1;
        let text: Vec<char> = text.chars().collect();
        let mut at = 0;
        let mut words: Vec<String> = Vec::new();
        let mut word: Option<String> = None;
        let mut next = Next::Argument;
        let mut outer = Vec::new();
        let mut documents: Vec<String> = Vec::new();
        while let Some(&c) = text.get(at) {
            at += 1;
            match c {
                '\\' => {
                    let escaped = text.get(at).copied();
                    at += 1;
                    if let Some(c) = escaped.filter(|c| *c != '\n') {
                        word.get_or_insert_default().push(c);
                    }
                }
                '\'' => {
                    let end = find(&text, at, '\'');
                    word.get_or_insert_default().extend(&text[at..end]);
                    at = end + 1;
                }
                '"' => {
                    let word = word.get_or_insert_default();
                    while let Some(&c) = text.get(at).filter(|c| **c != '"') {
                        at += 1;
                        match c {
                            '\\' => {
                                if let Some(&c) = text.get(at) {
                                    if !matches!(c, '$' | '`' | '"' | '\\') {
                                        word.push('\\');
                                    }
                                    word.push(c);
                                }
                                at += 1;
                            }
                            '$' | '`' => at = self.expand(&text, at, c, word),
                            c => word.push(c),
                        }
                    }
                    at += 1;
                }
                '$' | '`' => at = self.expand(&text, at, c, word.get_or_insert_default()),
                '*' => word.get_or_insert_default().push(GLOB),
                '~' if word.is_none()
                    && text.get(at).is_none_or(|c| *c == '/' || ends_word(*c)) =>
                {
                    word = Some(self.home());
                }
                '#' if word.is_none() => at = find(&text, at, '\n'),
                '<' if text[at..].starts_with(&['<', '<']) => at += 2,
                '<' if text.get(at) == Some(&'<') => {
                    let start = at + 1;
                    let end = (start..text.len())
                        .find(|n| text[*n] == '\n' || (text[*n] != ' ' && ends_word(text[*n])))
                        .unwrap_or(text.len());
                    let name: String = text[start..end].iter().collect();
                    let name = name.trim_start_matches('-').trim();
                    documents.push(name.replace(['\'', '"', '\\'], ""));
                    at = end;
                }
                '&' if text.get(at) == Some(&'>') => {}
                c if ends_word(c) => {
                    if let Some(word) = word.take() {
                        match next {
                            Next::Argument => words.push(word),
                            Next::Target => self.found |= disk(&word),
                            Next::Source => {}
                        }
                        next = Next::Argument;
                    }
                    match c {
                        '<' | '>' => {
                            next = if c == '>' { Next::Target } else { Next::Source };
                            while text.get(at).is_some_and(|c| ">&|".contains(*c)) {
                                at += 1;
                            }
                        }
                        ';' | '&' | '|' | '(' | ')' | '\n' => {
                            self.command(&words);
                            words.clear();
                            let chained = c == '&' && text.get(at) == Some(&'&');
                            at += usize::from(chained);
                            if !chained && let Some(folder) = self.stayed.take() {
                                self.folder = Some(folder);
                            }
                            next = Next::Argument;
                            match c {
                                '(' => outer.push(self.folder.clone()),
                                ')' => {
                                    if let Some(folder) = outer.pop() {
                                        self.folder = folder;
                                    }
                                }
                                '\n' => {
                                    for name in documents.drain(..) {
                                        at = after_document(&text, at, &name);
                                    }
                                }
                                _ => {}
                            }
                        }
                        _ => {}
                    }
                }
                c => word.get_or_insert_default().push(c),
            }
        }
        match (word, next) {
            (Some(word), Next::Argument) => words.push(word),
            (Some(word), Next::Target) => self.found |= disk(&word),
            _ => {}
        }
        self.command(&words);
        self.depth -= 1;
    }

    /// Read what follows a `$` or a backquote and return where it ends. Only
    /// the home folder has a known value.
    fn expand(&mut self, text: &[char], at: usize, start: char, word: &mut String) -> usize {
        let nested = |reader: &mut Self, end: usize, from: usize| {
            let script: String = text[from.min(end)..end].iter().collect();
            let folder = reader.folder.clone();
            reader.script(&script);
            reader.folder = folder;
        };
        if start == '`' {
            let end = find(text, at, '`');
            nested(self, end, at);
            word.push('$');
            return end + 1;
        }
        match text.get(at) {
            Some('(') => {
                let end = closing(text, at + 1);
                nested(self, end, at + 1);
                word.push('$');
                end + 1
            }
            other => {
                let braced = other == Some(&'{');
                let from = at + usize::from(braced);
                let end = (from..text.len())
                    .find(|n| !(text[*n].is_ascii_alphanumeric() || text[*n] == '_'))
                    .unwrap_or(text.len());
                let name: String = text[from..end].iter().collect();
                if name == "HOME" {
                    word.push_str(&self.home());
                } else {
                    word.push('$');
                    word.push_str(&name);
                }
                if braced {
                    find(text, end, '}') + 1
                } else {
                    end
                }
            }
        }
    }

    fn home(&self) -> String {
        let home = self.homes.first().and_then(|home| home.to_str());
        home.unwrap_or("~").to_owned()
    }

    fn command(&mut self, words: &[String]) {
        let mut words = words;
        while let Some((first, rest)) = words.split_first() {
            words = match first.rsplit('/').next().unwrap_or_default() {
                "if" | "then" | "elif" | "else" | "while" | "until" | "do" | "!" | "{" => rest,
                "sudo" | "doas" | "env" | "command" | "exec" | "nohup" | "time" | "timeout"
                | "nice" | "ionice" | "xargs" => program(rest),
                _ if first.contains('=') => rest,
                _ => break,
            };
        }
        let Some((name, args)) = words.split_first() else {
            return;
        };
        let operands = || args.iter().filter(|a| !a.starts_with('-'));
        let short = |flags: &[char]| {
            let mut options = args.iter().filter(|a| !a.starts_with("--"));
            options.any(|a| a.starts_with('-') && a.contains(flags))
        };
        self.found |= match name.rsplit('/').next().unwrap_or_default() {
            name @ ("cd" | "pushd") => {
                let from = self.folder.clone();
                self.folder = match operands().next() {
                    None if args.is_empty() => Some(PathBuf::from(self.home())),
                    Some(to) if !to.contains(['$', GLOB]) => self.place(to),
                    _ => None,
                };
                if self.folder.as_ref().is_some_and(|to| !to.is_dir()) {
                    self.stayed = self.stayed.take().or_else(|| from.clone());
                }
                if name == "pushd" {
                    self.left.push(from);
                }
                false
            }
            "popd" => {
                self.folder = self.left.pop().flatten();
                false
            }
            "sh" | "bash" | "dash" | "zsh" | "ksh" => {
                let runs =
                    |a: &String| a.starts_with('-') && !a.starts_with("--") && a.ends_with('c');
                let mut after = args.iter().skip_while(|a| !runs(a)).skip(1);
                if let Some(script) = after.find(|a| !a.starts_with('-')) {
                    let folder = self.folder.clone();
                    self.script(script);
                    self.folder = folder;
                }
                false
            }
            "eval" => {
                self.script(&args.join(" "));
                false
            }
            "rm" => {
                (short(&['r', 'R']) || args.iter().any(|a| a == "--recursive"))
                    && operands().any(|a| self.whole(a))
            }
            // A test such as `-name` narrows what it deletes.
            "find" => {
                let run = args.iter().position(|a| a.starts_with("-exec"));
                let (tests, runs) = args.split_at(run.unwrap_or(args.len()));
                let removes = runs.get(1).is_some_and(|a| a == "rm" || a.ends_with("/rm"));
                (removes || tests.iter().any(|a| a == "-delete"))
                    && tests.iter().filter(|a| a.starts_with('-')).all(|a| {
                        [
                            "-H",
                            "-L",
                            "-P",
                            "-delete",
                            "-depth",
                            "-mindepth",
                            "-mount",
                            "-print",
                            "-type",
                            "-xdev",
                        ]
                        .contains(&a.as_str())
                    })
                    && tests.iter().any(|a| !a.starts_with('-') && self.whole(a))
            }
            "dd" => (args.iter().filter_map(|a| a.strip_prefix("of="))).any(disk),
            "shred" | "wipefs" | "blkdiscard" => args.iter().any(|a| disk(a)),
            "diskutil" => args.first().is_some_and(|verb| {
                let verb = verb.to_ascii_lowercase();
                ["erase", "zerodisk", "randomdisk", "partitiondisk"]
                    .iter()
                    .any(|wipe| verb.starts_with(wipe))
            }),
            // Making a file system inside an image file is ordinary.
            name if name == "mkfs" || name.starts_with("mkfs.") => {
                operands().any(|a| disk(a) || a.starts_with('$'))
            }
            _ => false,
        };
    }

    /// The place a word names, without following links. `rm` removes a link
    /// and leaves what it leads to.
    fn place(&self, word: &str) -> Option<PathBuf> {
        let mut at = PathBuf::new();
        for part in self
            .folder
            .as_deref()
            .map_or_else(
                || word.starts_with('/').then(|| PathBuf::from(word)),
                |folder| Some(folder.join(word)),
            )?
            .components()
        {
            match part {
                Component::ParentDir => drop(at.pop()),
                Component::CurDir => {}
                part => at.push(part),
            }
        }
        Some(at)
    }

    /// Whether a word names everything in `/`, in a home folder or in a folder
    /// that holds one.
    fn whole(&self, word: &str) -> bool {
        let mut what = word.trim_end_matches('/');
        // `~/*` and `~/.*` empty the folder like `~` does.
        while let Some(at) = what.rfind(GLOB)
            && what[at + 1..].is_empty()
        {
            let start = what.rfind('/').map_or(0, |slash| slash + 1);
            if what[start..].contains(|c| c != GLOB && c != '.') {
                return false;
            }
            what = what[..start].trim_end_matches('/');
        }
        let what = match what {
            "" if word.is_empty() => return false,
            "" if word.starts_with('/') => "/",
            "" => ".",
            what => what,
        };
        // What stands below a link is in the folder that the link leads to.
        let below = word.ends_with(['/', GLOB]);
        let real = |place: PathBuf| match place.canonicalize() {
            Ok(real) if below => real,
            _ => place,
        };
        self.place(what).map(real).is_some_and(|place| {
            place == Path::new("/") || self.homes.iter().any(|home| home.starts_with(&place))
        })
    }
}

/// The command that `sudo`, `env` or `timeout` runs, after its own options.
fn program(mut words: &[String]) -> &[String] {
    while let Some((first, rest)) = words.split_first() {
        words = match first.as_str() {
            "-u" | "-g" => rest.get(1..).unwrap_or_default(),
            text if text.starts_with(|c: char| c == '-' || c.is_ascii_digit()) => rest,
            text if text.contains('=') => rest,
            _ => break,
        };
    }
    words
}

/// A whole drive or a partition, not a pseudo-device such as `/dev/null`.
fn disk(word: &str) -> bool {
    word.strip_prefix("/dev/").is_some_and(|name| {
        [
            "disk", "rdisk", "sd", "hd", "vd", "xvd", "nvme", "mmcblk", "dm-", "mapper/", "md",
        ]
        .iter()
        .any(|kind| name.starts_with(kind))
    })
}

fn ends_word(c: char) -> bool {
    c.is_whitespace() || ";&|()<>".contains(c)
}

/// Where `c` stands next, or the end of the text.
fn find(text: &[char], from: usize, c: char) -> usize {
    (from..text.len())
        .find(|at| text[*at] == c)
        .unwrap_or(text.len())
}

/// Where the bracket opened before `at` closes.
fn closing(text: &[char], mut at: usize) -> usize {
    let mut depth = 1;
    while let Some(&c) = text.get(at) {
        match c {
            '\\' => at += 1,
            '\'' => at = find(text, at + 1, '\''),
            '"' => {
                at += 1;
                while text.get(at).is_some_and(|c| *c != '"') {
                    at += 1 + usize::from(text[at] == '\\');
                }
            }
            '(' => depth += 1,
            ')' => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            return at;
        }
        at += 1;
    }
    text.len()
}

/// Skip the lines of a `<<` text, which are input and no commands.
fn after_document(text: &[char], mut at: usize, name: &str) -> usize {
    while at < text.len() {
        let end = find(text, at, '\n');
        let line: String = text[at..end].iter().collect();
        at = (end + 1).min(text.len());
        if line.trim_start_matches('\t') == name {
            break;
        }
    }
    at
}
