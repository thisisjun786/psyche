// SPDX-License-Identifier: AGPL-3.0-only
//! Find a command that wipes the whole computer, a whole home folder or a raw
//! disk. This prevents an accident and does not contain hostile code. What the
//! reader does not understand runs, because ordinary shell work is full of it.
use std::{
    collections::HashMap,
    path::{Component, Path, PathBuf},
};

/// Stands for an unquoted `*`.
const GLOB: char = '\u{1}';
/// Stand for an unquoted `{`, `,` and `}`.
const BRACES: [char; 3] = ['\u{2}', '\u{3}', '\u{4}'];
const MAX_DEPTH: usize = 8;
/// More words than this from one pair of braces name no whole folder by accident.
const MAX_WORDS: usize = 64;

/// Whether `command`, started in `folder`, is such a wipe. `homes` holds each
/// spelling of the home folder.
pub(super) fn wipes(command: &str, folder: &Path, homes: &[PathBuf]) -> bool {
    let mut reader = Reader {
        whole: command,
        homes,
        folder: Some(folder.to_owned()),
        stayed: None,
        left: Vec::new(),
        values: HashMap::new(),
        said: None,
        listens: None,
        depth: 0,
        found: false,
    };
    reader.script(command);
    reader.found
}

struct Reader<'a> {
    /// All that runs.
    whole: &'a str,
    homes: &'a [PathBuf],
    /// Where the next command runs, if known.
    folder: Option<PathBuf>,
    /// Where it runs instead once the `&&` chain of a `cd` that fails ends.
    stayed: Option<PathBuf>,
    /// The folders that `popd` returns to.
    left: Vec<Option<PathBuf>>,
    /// The variables that hold one value from here on. See `assign`.
    values: HashMap<String, String>,
    /// What the command before writes into the pipe, if known.
    said: Option<Said>,
    /// What the last command knows, if it was a shell that takes its script from the input.
    listens: Option<HashMap<String, String>>,
    depth: usize,
    found: bool,
}

struct Said {
    words: Vec<String>,
    /// What stands between the words.
    gap: &'static str,
    /// It lists every file below these folders.
    files: bool,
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
        let mut reads = false;
        let mut outer = Vec::new();
        let mut documents: Vec<(String, bool)> = Vec::new();
        while let Some(&c) = text.get(at) {
            at += 1;
            if matches!(c, '<' | '>') && numbered(&text[..at - 1], word.as_deref()) {
                word = None;
            }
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
                            '$' | '`' => {
                                let before = word.len();
                                at = self.expand(&text, at, c, word);
                                // Quotes keep a star in a value from matching.
                                let value = word.split_off(before);
                                word.push_str(&value.replace(GLOB, "*"));
                            }
                            c => word.push(c),
                        }
                    }
                    at += 1;
                }
                '$' | '`' => at = self.expand(&text, at, c, word.get_or_insert_default()),
                '*' => word.get_or_insert_default().push(GLOB),
                '{' => word.get_or_insert_default().push(BRACES[0]),
                ',' => word.get_or_insert_default().push(BRACES[1]),
                '}' => word.get_or_insert_default().push(BRACES[2]),
                '~' if word
                    .as_deref()
                    .is_none_or(|word| word.strip_suffix('=').is_some_and(assigned)) =>
                {
                    let end = (at..text.len())
                        .find(|n| text[*n] == '/' || ends_word(text[*n]))
                        .unwrap_or(text.len());
                    let name: String = text[at..end].iter().collect();
                    let word = word.get_or_insert_default();
                    if name.is_empty() {
                        word.push_str(&self.home());
                        at = end;
                    } else if Some(name.as_str()) == self.user() {
                        word.push_str(&self.own());
                        at = end;
                    } else {
                        word.push('~');
                    }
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
                    let plain = name.replace(['\'', '"', '\\'], "");
                    let expands = plain == name;
                    documents.push((plain, expands));
                    at = end;
                }
                '&' if text.get(at) == Some(&'>') => {}
                c if ends_word(c) => {
                    if let Some(word) = word.take() {
                        match next {
                            Next::Argument => words.extend(spread(&word)),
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
                            let pipe = c == '|' && text.get(at) != Some(&'|');
                            // The command that reads the pipe can still come.
                            let waits =
                                words.is_empty() && (pipe || reads && matches!(c, '\n' | '('));
                            if !waits {
                                self.command(&words);
                                words.clear();
                            }
                            reads = pipe || waits;
                            let chained = c == '&' && text.get(at) == Some(&'&');
                            at += usize::from(chained);
                            // What a group writes goes into the pipe behind it.
                            if !waits && !pipe && c != ')' {
                                self.said = None;
                            }
                            if !chained && let Some(folder) = self.stayed.take() {
                                self.folder = Some(folder);
                            }
                            next = Next::Argument;
                            match c {
                                '(' => outer.push((self.folder.clone(), self.values.clone())),
                                ')' => {
                                    if let Some(before) = outer.pop() {
                                        (self.folder, self.values) = before;
                                    }
                                }
                                '\n' => {
                                    let listens = self.listens.take();
                                    for (name, expands) in documents.drain(..) {
                                        let (body, after) = document(&text, at, &name);
                                        at = after;
                                        match &listens {
                                            // The values go into the text before the shell gets it.
                                            Some(_) if expands => self.inside(&body),
                                            Some(values) => self.started(values.clone(), &body),
                                            None => {}
                                        }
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
            (Some(word), Next::Argument) => words.extend(spread(&word)),
            (Some(word), Next::Target) => self.found |= disk(&word),
            _ => {}
        }
        self.command(&words);
        self.said = None;
        self.depth -= 1;
    }

    /// Read a script that runs in a shell of its own.
    fn inside(&mut self, text: &str) {
        let before = (self.folder.clone(), self.values.clone());
        self.script(text);
        (self.folder, self.values) = before;
    }

    /// Read the script of a shell that starts with these values.
    fn started(&mut self, values: HashMap<String, String>, text: &str) {
        let before = std::mem::replace(&mut self.values, values);
        self.inside(text);
        self.values = before;
    }

    /// Read what follows a `$` or a backquote and return where it ends. Known are
    /// the home folder, the person, the folder and what the script itself set.
    fn expand(&mut self, text: &[char], at: usize, start: char, word: &mut String) -> usize {
        let nested = |reader: &mut Self, end: usize, from: usize| {
            let script: String = text[from.min(end)..end].iter().collect();
            let said = reader.said.take();
            reader.inside(&script);
            reader.said = said;
            let known = match script.trim() {
                "pwd" => reader.here(),
                "whoami" | "id -un" => reader.user().map(ToOwned::to_owned),
                script => looked_up(script),
            };
            known.unwrap_or_else(|| "$".into())
        };
        if start == '`' {
            let end = find(text, at, '`');
            word.push_str(&nested(self, end, at));
            return end + 1;
        }
        match text.get(at) {
            Some('(') => {
                let end = closing(text, at + 1);
                word.push_str(&nested(self, end, at + 1));
                end + 1
            }
            other => {
                let braced = other == Some(&'{');
                let from = at + usize::from(braced);
                let end = (from..text.len())
                    .find(|n| !(text[*n].is_ascii_alphanumeric() || text[*n] == '_'))
                    .unwrap_or(text.len());
                let close = if braced { find(text, end, '}') } else { end };
                let name: String = text[from..end].iter().collect();
                let change: String = text[end..close].iter().collect();
                // These leave a value that is set as it is.
                let kept = ["", "%/"].contains(&change.as_str())
                    || [":?", ":-", ":=", "?", "-", "="]
                        .iter()
                        .any(|op| change.starts_with(op));
                let value = match name.as_str() {
                    "HOME" => Some(self.home()),
                    _ if !kept => None,
                    name => self.values.get(name).cloned().or_else(|| match name {
                        "PWD" => self.here(),
                        "USER" | "LOGNAME" => self.user().map(ToOwned::to_owned),
                        _ => None,
                    }),
                };
                word.push_str(&value.unwrap_or_else(|| format!("${name}")));
                close + usize::from(braced)
            }
        }
    }

    /// The home folder of the person, whatever the script set.
    fn own(&self) -> String {
        let home = self.homes.first().and_then(|home| home.to_str());
        home.unwrap_or("~").to_owned()
    }

    /// What `HOME` says, as a script can work with another one.
    fn home(&self) -> String {
        self.values
            .get("HOME")
            .cloned()
            .unwrap_or_else(|| self.own())
    }

    fn user(&self) -> Option<&str> {
        self.homes.first()?.file_name()?.to_str()
    }

    fn here(&self) -> Option<String> {
        Some(self.folder.as_ref()?.to_str()?.to_owned())
    }

    /// Something that this reader does not see may have set any of them.
    fn forget(&mut self) {
        self.values.retain(|name, _| name == "HOME");
    }

    /// Keep what `NAME=VALUE` says if nothing else in the whole script can change it.
    /// Otherwise the variable stays unknown, because only a shell can follow it. `HOME`
    /// always counts, as a script that moves it works there.
    fn assign(&mut self, words: &[String]) {
        for (name, value) in words.iter().filter_map(|word| word.split_once('=')) {
            if value.is_empty() {
                self.values.remove(name);
            } else if name == "HOME" || assigned(name) && once(self.whole, name) {
                self.values.insert(name.to_owned(), value.to_owned());
            }
        }
    }

    fn command(&mut self, words: &[String]) {
        let fed = self.said.take();
        self.listens = None;
        let mut words = words;
        let (mut set, mut piped, mut mark) = (Vec::new(), false, None);
        // What `env` gives to the command alone.
        let mut homes = Vec::new();
        while let Some((first, rest)) = words.split_first() {
            words = match first.rsplit('/').next().unwrap_or_default() {
                "if" | "then" | "elif" | "else" | "while" | "until" | "do" | "!" | "{" => rest,
                name @ ("sudo" | "doas" | "env" | "command" | "exec" | "nohup" | "time"
                | "timeout" | "nice" | "ionice" | "xargs" | "setsid" | "stdbuf"
                | "builtin" | "busybox" | "caffeinate") => {
                    let runs = program(name, rest);
                    let options = &rest[..rest.len() - runs.len()];
                    if name == "xargs" {
                        piped = true;
                        mark = placeholder(options);
                    }
                    homes.extend(options.iter().filter(|a| a.starts_with("HOME=")).cloned());
                    runs
                }
                _ if first.contains('=') => {
                    set.push(first.clone());
                    rest
                }
                _ => break,
            };
        }
        let Some((name, args)) = words.split_first() else {
            self.assign(&set);
            return;
        };
        // What `xargs` adds to the command.
        let more = fed.as_ref().filter(|_| piped);
        let operands = || args.iter().filter(|a| !a.starts_with('-'));
        self.found |= match name.rsplit('/').next().unwrap_or_default() {
            name @ ("cd" | "pushd") => {
                let from = self.folder.clone();
                let home = self.home();
                let to = match operands().next() {
                    None if args.is_empty() => Some(&home),
                    to => to,
                };
                self.folder = to
                    .filter(|to| !to.contains(['$', GLOB]))
                    .and_then(|to| self.place(to));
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
            "export" | "readonly" | "local" | "declare" | "typeset" => {
                let set: Vec<_> = operands().filter(|a| a.contains('=')).cloned().collect();
                self.assign(&set);
                if operands().any(|a| a.starts_with('$')) {
                    self.forget();
                }
                false
            }
            "." | "source" => {
                self.forget();
                false
            }
            "echo" => {
                self.said = Some(Said {
                    words: operands().cloned().collect(),
                    gap: " ",
                    files: false,
                });
                false
            }
            "printf" => {
                self.said = printed(args);
                false
            }
            "sh" | "bash" | "dash" | "zsh" | "ksh" | "fish" | "su" => {
                let runs =
                    |a: &String| a.starts_with('-') && !a.starts_with("--") && a.contains('c');
                let mut after = args.iter().skip_while(|a| !runs(a)).skip(1);
                // Of the values here, a program that starts surely gets only this one.
                homes.extend(set.into_iter().filter(|a| a.starts_with("HOME=")));
                let before = self.values.clone();
                self.forget();
                self.assign(&homes);
                let values = std::mem::replace(&mut self.values, before);
                if name.rsplit('/').next() != Some("su") && only_checks(args) {
                    // It reads the script and runs none of it.
                } else if let Some(script) = after.find(|a| !a.starts_with('-')) {
                    self.started(values, script);
                } else if operands().next().is_none() {
                    match fed.filter(|fed| !fed.files) {
                        Some(fed) => self.started(values, &fed.words.join(fed.gap)),
                        None => self.listens = Some(values),
                    }
                }
                false
            }
            "eval" => {
                if args.iter().any(|a| a.starts_with('$')) {
                    self.forget();
                }
                self.script(&args.join(" "));
                false
            }
            "trap" => {
                if let Some(script) = operands().next() {
                    self.inside(script);
                }
                false
            }
            "rm" => {
                let recursive = recursive(args);
                let listed = more.filter(|fed| recursive || fed.files);
                (recursive && operands().any(|a| self.whole(a)))
                    || listed.is_some_and(|fed| self.takes(args, mark, &fed.words))
            }
            "find" => {
                let run = args.iter().position(|a| a.starts_with("-exec"));
                let (tests, runs) = args.split_at(run.unwrap_or(args.len()));
                let removes = removal(runs.get(1..).unwrap_or_default());
                let listed = listed(tests);
                let found = listed.is_some_and(|all| {
                    (all.files
                        && tests.iter().any(|a| a == "-delete")
                        && all.words.iter().any(|a| self.whole(a)))
                        || removes.is_some_and(|args| {
                            (recursive(args) || all.files)
                                && self.takes(args, Some("{}"), &all.words)
                        })
                });
                if runs.is_empty() {
                    // A listing that starts deeper leaves out what lies in the folder itself.
                    let deeper = tests
                        .windows(2)
                        .any(|pair| pair[0] == "-mindepth" && !["0", "1"].contains(&&*pair[1]));
                    self.said = self::listed(tests).filter(|_| !deeper);
                }
                found
            }
            "rsync" => emptied(args).is_some_and(|to| self.whole(to)),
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

    /// Whether `rm` gets a whole folder when these names are put in place of `mark`,
    /// or after its arguments when there is none.
    fn takes(&self, args: &[String], mark: Option<&str>, names: &[String]) -> bool {
        names.iter().any(|name| match mark {
            None => self.whole(name),
            Some(mark) => args
                .iter()
                .any(|a| a.contains(mark) && self.whole(&a.replace(mark, name))),
        })
    }

    /// Whether a word names everything in `/`, in a home folder or in a folder
    /// that holds one.
    fn whole(&self, word: &str) -> bool {
        let mut what = word.trim_end_matches('/');
        // `~/*`, `~/.*` and `~/.[!.]*` empty the folder like `~` does.
        while let start = what.rfind('/').map_or(0, |slash| slash + 1)
            && everything(&what[start..])
        {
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
            place == Path::new("/") || self.homes.iter().any(|home| reaches(&place, home))
        })
    }
}

/// Whether `rm` also takes folders with these arguments.
fn recursive(args: &[String]) -> bool {
    args.iter().any(|a| match a.strip_prefix("--") {
        Some(name) => !name.is_empty() && "recursive".starts_with(name),
        None => a.starts_with('-') && a.contains(['r', 'R']),
    })
}

/// The program that `$(which rm)` or `$(command -v rm)` stands for.
fn looked_up(script: &str) -> Option<String> {
    let words: Vec<_> = script.split_whitespace().collect();
    let (["which", name] | ["command", "-v", name] | ["type", "-P" | "-p", name]) = words[..]
    else {
        return None;
    };
    let plain = |c: char| c.is_ascii_alphanumeric() || "/._+-".contains(c);
    (name.chars().all(plain) && name.contains(|c: char| c.is_ascii_alphanumeric()))
        .then(|| name.to_owned())
}

/// The folder in which `rsync` deletes all that its sources lack. A source without a slash
/// at its end gets a folder of its own there, and nothing beside that one goes.
fn emptied(args: &[String]) -> Option<&str> {
    // These take the next word with them.
    let pairs = [
        "--rsh",
        "--exclude",
        "--include",
        "--exclude-from",
        "--include-from",
        "--filter",
        "--log-file",
        "--link-dest",
        "--compare-dest",
        "--copy-dest",
        "--temp-dir",
        "--partial-dir",
        "--suffix",
        "--password-file",
        "--port",
        "--bwlimit",
        "--timeout",
        "--max-size",
        "--min-size",
        "--rsync-path",
        "--chmod",
        "--chown",
        "--out-format",
        "--info",
        "--debug",
        "--block-size",
        "--modify-window",
    ];
    let (mut deletes, mut limited, mut places) = (false, false, Vec::new());
    // A number below zero is no limit.
    let limits = |most: &str| most.parse::<u64>().is_ok();
    // A rule for every name leaves alone what an earlier rule did not choose.
    let every = |name: &str| ["*", "/*", "**", "/**"].contains(&name);
    let (mut excluded, mut kept, mut excluded_too) = (false, false, false);
    let rule = |rule: &str, excluded: &mut bool, kept: &mut bool| {
        let (kind, name) = rule.split_once([' ', '_']).unwrap_or_default();
        *excluded |= ["-", "exclude"].contains(&kind) && every(name);
        *kept |= ["P", "protect"].contains(&kind) && every(name);
    };
    let mut words = args.iter().map(String::as_str);
    while let Some(word) = words.next() {
        match word {
            "--" => places.extend(words.by_ref()),
            // Nothing goes in a rehearsal, and with whole paths each source has its own place.
            "--dry-run" | "--list-only" | "--relative" => return None,
            // A list names what this is about, and a backup keeps what goes.
            "--files-from" | "--backup" | "--backup-dir" | "--only-write-batch" => return None,
            word if ["--files-from=", "--backup-dir=", "--only-write-batch="]
                .iter()
                .any(|option| word.starts_with(option)) =>
            {
                return None;
            }
            "--del" | "--delete" | "--delete-before" | "--delete-during" | "--delete-delay"
            | "--delete-after" => deletes = true,
            "--delete-excluded" => (deletes, excluded_too) = (true, true),
            // Who allows only so many deletions does not empty the folder. The last one counts.
            "--max-delete" => limited = words.next().is_some_and(limits),
            word if word.starts_with("--max-delete=") => {
                limited = word.strip_prefix("--max-delete=").is_some_and(limits);
            }
            word if word.starts_with("--") => {
                let (name, value) = match word.split_once('=') {
                    Some((name, value)) => (name, Some(value)),
                    None if pairs.contains(&word) => (word, words.next()),
                    None => (word, None),
                };
                let value = value.unwrap_or_default();
                excluded |= name == "--exclude" && every(value);
                if name == "--filter" {
                    rule(value, &mut excluded, &mut kept);
                }
            }
            word if word.len() > 1 && word.starts_with('-') => {
                // The rest of the word, or the next one, belongs to an option with a value.
                let value = word.find(|c| "efBTM@".contains(c));
                if word[..value.unwrap_or(word.len())].contains(['n', 'R', 'b']) {
                    return None;
                }
                if let Some(at) = value {
                    let own = Some(&word[at + 1..]).filter(|own| !own.is_empty());
                    let value = own.or_else(|| words.next()).unwrap_or_default();
                    if word[at..].starts_with('f') {
                        rule(value, &mut excluded, &mut kept);
                    }
                }
            }
            word => places.push(word),
        }
    }
    let to = places.pop().filter(|_| deletes && !limited && !kept)?;
    if excluded && !excluded_too {
        return None;
    }
    let inside = |from: &str| {
        let last = from.rsplit(['/', ':']).next().unwrap_or_default();
        ["", ".", ".."].contains(&last)
    };
    places.into_iter().any(inside).then_some(to)
}

/// The arguments of the `rm` that `find` starts.
fn removal(mut words: &[String]) -> Option<&[String]> {
    while let Some((first, rest)) = words.split_first() {
        words = match first.rsplit('/').next().unwrap_or_default() {
            "rm" => return Some(rest),
            name @ ("sudo" | "doas" | "env" | "command" | "nice") => program(name, rest),
            _ => return None,
        };
    }
    None
}

/// The folders that `find` lists as a whole with these arguments. A test such as
/// `-name` narrows what it finds, so there are none then.
fn listed(args: &[String]) -> Option<Said> {
    let args: Vec<_> = args
        .iter()
        .map(String::as_str)
        .skip_while(|a| ["-H", "-L", "-P"].contains(a))
        .collect();
    let path = |a: &&&str| !a.starts_with('-') && !["(", "!"].contains(*a);
    let paths: Vec<_> = args.iter().take_while(path).collect();
    let tests = &args[paths.len()..];
    let all = [
        "-delete",
        "-depth",
        "-d",
        "-ignore_readdir_race",
        "-maxdepth",
        "-mindepth",
        "-mount",
        "-print",
        "-print0",
        "-type",
        "-xdev",
    ];
    let mut options = tests.iter().filter(|a| a.starts_with('-'));
    if !options.all(|a| all.contains(a)) {
        return None;
    }
    let all_of = |kind: char| {
        tests.iter().enumerate().all(|(at, a)| {
            let not = at > 0 && tests[at - 1] == "!";
            *a != "-type" || tests.get(at + 1).is_some_and(|a| a.contains(kind)) != not
        })
    };
    // On the first level alone, only its folders hold everything.
    let files = !tests.contains(&"-maxdepth") && all_of('f');
    if !files && !all_of('d') {
        return None;
    }
    let words = match paths.is_empty() {
        true => vec![".".to_owned()],
        false => paths.into_iter().map(|a| (*a).to_owned()).collect(),
    };
    Some(Said {
        words,
        gap: "\n",
        files,
    })
}

/// What `xargs` puts each name in place of, by its own options.
fn placeholder(options: &[String]) -> Option<&str> {
    options.iter().enumerate().find_map(|(at, option)| {
        if let Some(mark) = option.strip_prefix("--replace") {
            return Some(mark.strip_prefix('=').unwrap_or("{}"));
        }
        let short = option.strip_prefix('-').filter(|a| !a.starts_with('-'))?;
        // Options without a value can stand in front.
        let short = short.trim_start_matches(['0', 'r', 't', 'p', 'x']);
        match (short.strip_prefix('I'), short.strip_prefix('i')) {
            (Some(""), _) => options.get(at + 1).map(String::as_str),
            (_, Some("")) => Some("{}"),
            (mark, other) => mark.or(other),
        }
    })
}

/// The lines that `printf` writes. They stay unknown when its format holds more than `%s`.
fn printed(args: &[String]) -> Option<Said> {
    let (format, mut values) = args.split_first()?;
    let format = format.replace("\\n", "\n").replace("\\0", "\n");
    let parts: Vec<_> = format.split("%s").collect();
    if parts.iter().any(|part| part.contains('%')) {
        return None;
    }
    let mut text = String::new();
    loop {
        for (at, part) in parts.iter().enumerate() {
            if at > 0
                && let Some((value, rest)) = values.split_first()
            {
                text.push_str(value);
                values = rest;
            }
            text.push_str(part);
        }
        // The format comes again until every value is used.
        if values.is_empty() || parts.len() == 1 {
            break;
        }
    }
    Some(Said {
        words: text.lines().map(ToOwned::to_owned).collect(),
        gap: "\n",
        files: false,
    })
}

/// Whether a shell only checks the script, as with `bash -n`.
fn only_checks(args: &[String]) -> bool {
    let mut options = args.iter().take_while(|a| a.starts_with('-'));
    options.any(|a| !a.starts_with("--") && a.contains('n'))
        || args.windows(2).any(|pair| pair == ["-o", "noexec"])
}

/// The command that `sudo`, `env` or `timeout` runs, after its own options.
fn program<'a>(name: &str, mut words: &'a [String]) -> &'a [String] {
    // These take the next word with them.
    let pairs: &[&str] = match name {
        "sudo" | "doas" => &["-u", "-g", "-h", "-p", "-C", "-D", "-R", "-T", "-r", "-t"],
        "env" => &["-u", "-C"],
        "timeout" => &["-s", "-k"],
        "xargs" => &["-I", "-L", "-n", "-P", "-s", "-d", "-E", "-a"],
        "nice" | "ionice" => &["-n", "-c"],
        "stdbuf" => &["-i", "-o", "-e"],
        "exec" => &["-a"],
        _ => &[],
    };
    while let Some((first, rest)) = words.split_first() {
        words = match first.as_str() {
            text if pairs.contains(&text) || name == "xargs" && joined(text) => {
                rest.get(1..).unwrap_or_default()
            }
            text if text.starts_with(|c: char| c == '-' || c.is_ascii_digit()) => rest,
            text if text.contains('=') => rest,
            _ => break,
        };
    }
    words
}

/// Whether this is an `-I` of `xargs` behind options without a value, as in `-0I`.
fn joined(option: &str) -> bool {
    option.starts_with('-') && option.trim_start_matches(['-', '0', 'r', 't', 'p', 'x']) == "I"
}

/// Whether a script names this variable once besides its uses as `$NAME`, and has no
/// functions that run at another place than they stand.
fn once(script: &str, name: &str) -> bool {
    // Bash sets these on its own.
    let own = ["REPLY", "MAPFILE", "OPTARG", "OPTIND", "COPROC"];
    let part = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let named = script.match_indices(name).filter(|(at, _)| {
        let (before, after) = (&script[..*at], &script[at + name.len()..]);
        !before.ends_with(|c| part(c) || c == '$')
            && !before.ends_with("${")
            && !after.starts_with(part)
    });
    !own.contains(&name)
        && named.count() == 1
        && !script.contains("()")
        && !script.contains("function ")
}

/// Whether this can be the name of a variable.
fn assigned(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// The words that braces make of one: `a{b,c}` is `ab` and `ac`.
fn spread(word: &str) -> Vec<String> {
    let mut done = Vec::new();
    let mut open = vec![word.to_owned()];
    while let Some(word) = open.pop() {
        let pair = if done.len() + open.len() < MAX_WORDS {
            choice(&word)
        } else {
            None
        };
        let Some((start, end)) = pair else {
            let [left, comma, right] = BRACES;
            done.push(
                word.replace(left, "{")
                    .replace(comma, ",")
                    .replace(right, "}"),
            );
            continue;
        };
        let (before, after) = (&word[..start], &word[end + 1..]);
        // The innermost pair comes first, so its choices hold no other.
        for part in word[start + 1..end].split(BRACES[1]).rev() {
            open.push(format!("{before}{part}{after}"));
        }
    }
    done
}

/// The first innermost pair of braces that holds a comma.
fn choice(word: &str) -> Option<(usize, usize)> {
    let mut start = None;
    for (at, c) in word.char_indices() {
        if c == BRACES[0] {
            start = Some(at);
        } else if c == BRACES[2]
            && let Some(start) = start.take()
            && word[start..at].contains(BRACES[1])
        {
            return Some((start, at));
        }
    }
    None
}

/// Whether the last part of a path matches all names in the folder, or all hidden ones.
fn everything(part: &str) -> bool {
    part.ends_with(GLOB)
        && part
            .replace("[!.]", "")
            .replace("[^.]", "")
            .chars()
            .all(|c| [GLOB, '.', '?'].contains(&c))
}

/// Whether a place, which can hold patterns, is `home` or a folder above it.
fn reaches(place: &Path, home: &Path) -> bool {
    let mut names = home.components();
    place.components().all(|part| {
        let (part, name) = (part.as_os_str(), names.next().map(Component::as_os_str));
        name.is_some_and(|name| {
            name == part
                || (part.to_str())
                    .zip(name.to_str())
                    .is_some_and(|(part, name)| part.contains(GLOB) && like(part, name))
        })
    })
}

fn like(pattern: &str, name: &str) -> bool {
    let mut parts = pattern.split(GLOB);
    let Some(mut rest) = name.strip_prefix(parts.next().unwrap_or_default()) else {
        return false;
    };
    let last = parts.next_back().unwrap_or_default();
    for part in parts {
        let Some(at) = rest.find(part) else {
            return false;
        };
        rest = &rest[at + part.len()..];
    }
    rest.ends_with(last)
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

/// Whether the word right before `<` or `>` says which stream to redirect, as in
/// `2>&1`. Such a number is no argument, and the last word of `rsync` is what it
/// empties. A quoted number and one with a space behind it are arguments.
fn numbered(before: &[char], word: Option<&str>) -> bool {
    let digits = (before.iter().rev())
        .take_while(|c| c.is_ascii_digit())
        .count();
    let start = before.len() - digits;
    word.is_some_and(|word| word.len() == digits && word.chars().all(|c| c.is_ascii_digit()))
        && (start == 0 || ends_word(before[start - 1]))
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

/// The lines of a `<<` text, which are input and no commands, and where they end.
fn document(text: &[char], start: usize, name: &str) -> (String, usize) {
    let (mut at, mut body) = (start, start);
    while at < text.len() {
        let end = find(text, at, '\n');
        let line: String = text[at..end].iter().collect();
        at = (end + 1).min(text.len());
        if line.trim_start_matches('\t') == name {
            break;
        }
        body = at;
    }
    (text[start..body].iter().collect(), at)
}
