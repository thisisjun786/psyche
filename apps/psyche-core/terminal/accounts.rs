// SPDX-License-Identifier: AGPL-3.0-only
//! `/accounts`, `/login` and `/logout` through the sibling core. A sign-in runs
//! beside the conversation: its words arrive over a pipe and are shown only
//! here, so the full screen keeps the terminal and no agent reads them.
use crate::transcript::Entry;
use psys_model::Provider;
use std::{
    io::{self, BufRead, BufReader, Read},
    path::Path,
    process::{Child, ChildStdin, Command, ExitStatus, Stdio},
    sync::mpsc::{self, Receiver, TryRecvError},
    thread,
    time::{Duration, Instant},
};

/// A little longer than a provider keeps a code.
const PATIENCE: Duration = Duration::from_secs(16 * 60);
/// Words can still be on their way when the program has ended.
const LAST_WORDS: Duration = Duration::from_millis(300);
/// More than any sign-in says. A line can hold one long link.
const LINES: usize = 60;
const LINE: u64 = 8 * 1024;

/// Run one short command of the core and return everything it says.
pub fn ask(core: &Path, args: &[String]) -> Result<String, String> {
    let output = Command::new(core)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| error.to_string())?;
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).trim().to_owned();
    if output.status.success() {
        return Ok(text(&output.stdout));
    }
    let why = text(&output.stderr);
    Err(match why.strip_prefix("psyche: ").unwrap_or(&why) {
        "" => "Psyche Core gave no reason.".into(),
        why => why.into(),
    })
}

/// The rows of `/accounts`, from the lines of `psyche accounts`.
pub fn sheet(lines: &str) -> Vec<Entry> {
    let mut rows = vec![Entry::Title("Sign-ins and stored keys".into())];
    for line in lines.lines() {
        let (provider, rest) = line.split_once("  ").unwrap_or((line, ""));
        // A label can hold spaces, but a state never holds two in a row.
        let (account, state) = rest.rsplit_once("  ").unwrap_or((rest, ""));
        rows.push(Entry::Pair(format!("{provider}  {account}"), state.into()));
    }
    rows.push(Entry::Text(
        "Use /login PROVIDER ACCOUNT to add one, /logout to leave one, and /accounts pin, unpin or order to choose between them.".into(),
    ));
    rows
}

/// The words after `/login` or `/logout`: a provider, then a label that can
/// hold spaces, in quotes or not.
pub fn named(args: &str) -> Vec<String> {
    let args = args.trim();
    let (provider, label) = args.split_once(char::is_whitespace).unwrap_or((args, ""));
    let label = label.trim();
    let label = match quoted(label) {
        Some((inner, "")) => inner,
        _ => label,
    };
    let words = [provider, label].into_iter();
    words
        .filter(|word| !word.is_empty())
        .map(Into::into)
        .collect()
}

/// The words after `/accounts`. `pin` takes one label, so its spaces are clear.
/// `order` takes several, so a label with spaces needs quotes there.
pub fn chosen(args: &str) -> Vec<String> {
    let (action, rest) = args.split_once(char::is_whitespace).unwrap_or((args, ""));
    let mut words = vec![action.to_owned()];
    if action == "pin" {
        words.extend(named(rest));
        return words;
    }
    let mut rest = rest.trim_start();
    while !rest.is_empty() {
        let (word, left) = quoted(rest)
            .or_else(|| rest.split_once(char::is_whitespace))
            .unwrap_or((rest, ""));
        words.push(word.into());
        rest = left.trim_start();
    }
    words
}

/// A word in quotes at the start of `text`, and what follows it. A quote that
/// nothing closes before a space or the end belongs to the word.
fn quoted(text: &str) -> Option<(&str, &str)> {
    let quote = text.chars().next().filter(|c| matches!(c, '"' | '\''))?;
    let inner = &text[1..];
    let mut ends = inner.match_indices(quote).map(|(at, _)| at);
    let end = ends.find(|at| {
        let after = inner[at + 1..].chars().next();
        after.is_none_or(char::is_whitespace)
    })?;
    Some((&inner[..end], &inner[end + 1..]))
}

pub enum Step {
    Says(String),
    Ended(bool),
}

/// A sign-in that runs beside the conversation. Drop ends it and what it
/// started.
pub struct Login {
    provider: Provider,
    account: Option<String>,
    child: Child,
    /// Held open because a client can take the end of its input for a refusal.
    _input: Option<ChildStdin>,
    words: Receiver<String>,
    started: Instant,
    ended: Option<(ExitStatus, Instant)>,
}

impl Login {
    pub fn start(core: &Path, provider: Provider, account: Option<&str>) -> io::Result<Self> {
        let (output, writer) = io::pipe()?;
        let mut command = Command::new(core);
        command.args(["login", provider.name()]).args(account);
        // A code works from any browser and fits on the screen.
        if matches!(provider, Provider::ChatGpt | Provider::GrokDirect) {
            command.arg("--device");
        }
        command
            .stdin(Stdio::piped())
            .stdout(writer.try_clone()?)
            .stderr(writer);
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        let mut child = command.spawn()?;
        // The command holds this side's copies of the pipe.
        drop(command);
        let input = child.stdin.take();
        let (tx, words) = mpsc::channel();
        thread::spawn(move || read(output, &tx));
        Ok(Self {
            provider,
            account: account.map(Into::into),
            child,
            _input: input,
            words,
            started: Instant::now(),
            ended: None,
        })
    }

    /// Whether this core command signs out of the account that signs in here.
    /// Approving its code later would undo that.
    pub fn undone_by(&self, args: &[String]) -> bool {
        let [command, provider, rest @ ..] = args else {
            return false;
        };
        let named = |account: &String| {
            // Without a label it is the usual account, whatever its name is.
            account == "--all" || self.account.as_ref().is_none_or(|own| own == account)
        };
        command == "logout"
            && (provider == "--all"
                || (Provider::parse(provider) == Some(self.provider)
                    && rest.first().is_none_or(named)))
    }

    /// What happened since the last look. Nothing follows [`Step::Ended`].
    pub fn poll(&mut self) -> Option<Step> {
        let done = match self.words.try_recv() {
            Ok(line) => return Some(Step::Says(line)),
            Err(TryRecvError::Disconnected) => true,
            Err(TryRecvError::Empty) => false,
        };
        if self.ended.is_none() {
            if self.started.elapsed() > PATIENCE {
                self.end();
                return Some(Step::Ended(false));
            }
            let status = self.child.try_wait().ok().flatten()?;
            self.ended = Some((status, Instant::now()));
        }
        // A browser that the client opened can hold the pipe for long.
        let (status, at) = self.ended?;
        (done || at.elapsed() > LAST_WORDS).then(|| Step::Ended(status.success()))
    }

    fn end(&mut self) {
        // Once it was waited for, its number can belong to something else.
        if self.ended.is_some() {
            return;
        }
        #[cfg(unix)]
        {
            use rustix::process::{Pid, Signal, kill_process_group};
            let _ = kill_process_group(Pid::from_child(&self.child), Signal::KILL);
        }
        let _ = self.child.kill();
        if let Ok(status) = self.child.wait() {
            self.ended = Some((status, Instant::now()));
        }
    }
}

impl Drop for Login {
    fn drop(&mut self) {
        self.end();
    }
}

fn read(output: impl Read, words: &mpsc::Sender<String>) {
    let mut output = BufReader::new(output);
    let mut left = LINES;
    loop {
        let mut line = Vec::new();
        match output.by_ref().take(LINE).read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => return,
            Ok(_) => (),
        }
        let line = plain(&String::from_utf8_lossy(&line));
        // Keep reading past the limit, because a full pipe would stop the client.
        if !line.is_empty() && left > 0 {
            left -= 1;
            if words.send(line).is_err() {
                return;
            }
        }
    }
}

/// A line without the codes that color it or move the cursor.
fn plain(line: &str) -> String {
    let mut text = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            if !c.is_control() {
                text.push(c);
            }
            continue;
        }
        match chars.next() {
            // A control sequence ends with a letter or one of a few signs.
            Some('[') => {
                chars.by_ref().find(|c| ('@'..='~').contains(c));
            }
            // A link or a title ends with a bell or with an escape and a backslash.
            Some(']') => {
                while let Some(c) = chars.next() {
                    if c == '\u{7}' || (c == '\u{1b}' && chars.next_if_eq(&'\\').is_some()) {
                        break;
                    }
                }
            }
            _ => (),
        }
    }
    let line = text.trim();
    line.strip_prefix("psyche: ").unwrap_or(line).to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sheet_keeps_labels_with_spaces_and_a_line_loses_its_codes() {
        let rows = sheet("claude  my work  ready; pinned\nkey  openai  ready");
        assert_eq!(
            rows[1],
            Entry::Pair("claude  my work".into(), "ready; pinned".into())
        );
        assert_eq!(rows[2], Entry::Pair("key  openai".into(), "ready".into()));
        let line = "\u{1b}[1;32mOpen\u{1b}[0m \u{1b}]8;;https://a.invalid\u{7}here\u{1b}]8;;\u{1b}\\ now\r\n";
        assert_eq!(plain(line), "Open here now");
        assert_eq!(plain("psyche: it failed\n"), "it failed");
        assert_eq!(named("claude  my work "), ["claude", "my work"]);
        assert_eq!(named("claude"), ["claude"]);
        assert_eq!(named("claude \"my work\""), ["claude", "my work"]);
        assert!(named("").is_empty());
        assert_eq!(chosen("pin claude  my work"), ["pin", "claude", "my work"]);
        assert_eq!(chosen("pin claude 'my work'"), ["pin", "claude", "my work"]);
        assert_eq!(chosen("unpin claude"), ["unpin", "claude"]);
        assert_eq!(
            chosen("order claude \"my work\" home 'jun's own' 'open"),
            ["order", "claude", "my work", "home", "jun's own", "'open"]
        );
    }

    #[cfg(unix)]
    fn core(root: &Path, script: &str) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let core = root.join("psyche");
        std::fs::write(&core, format!("#!/bin/sh\n{script}\n")).unwrap();
        std::fs::set_permissions(&core, std::fs::Permissions::from_mode(0o700)).unwrap();
        core
    }

    #[cfg(unix)]
    #[test]
    fn a_sign_in_tells_its_words_and_how_it_ended() {
        let root = tempfile::tempdir().unwrap();
        // What it leaves behind holds the pipe, as a browser can.
        let core = core(
            root.path(),
            "echo \"$*\"\necho problem >&2\nsleep 3 &\nexit 4",
        );
        let mut login = Login::start(&core, Provider::ChatGpt, Some("my work")).unwrap();
        let (mut said, start) = (Vec::new(), Instant::now());
        let succeeded = loop {
            match login.poll() {
                Some(Step::Says(line)) => said.push(line),
                Some(Step::Ended(succeeded)) => break succeeded,
                None => thread::sleep(Duration::from_millis(5)),
            }
            assert!(start.elapsed() < Duration::from_secs(20));
        };
        assert!(!succeeded);
        assert_eq!(said, ["login chatgpt my work --device", "problem"]);
    }

    #[cfg(unix)]
    #[test]
    fn leaving_ends_the_sign_in_and_everything_it_started() {
        let root = tempfile::tempdir().unwrap();
        let core = core(root.path(), "sleep 600 &\necho $!\nwait");
        let mut login = Login::start(&core, Provider::Claude, Some("work")).unwrap();
        let start = Instant::now();
        let helper = loop {
            if let Some(Step::Says(line)) = login.poll() {
                break line;
            }
            assert!(start.elapsed() < Duration::from_secs(20));
            thread::sleep(Duration::from_millis(5));
        };
        let undone = |args: &str| {
            let args: Vec<_> = args.split(' ').map(String::from).collect();
            login.undone_by(&args)
        };
        for args in [
            "logout claude work",
            "logout claude",
            "logout claude --all",
            "logout --all",
        ] {
            assert!(undone(args), "{args}");
        }
        for args in [
            "logout claude home",
            "logout codex work",
            "accounts pin claude work",
        ] {
            assert!(!undone(args), "{args}");
        }
        drop(login);
        let runs = || {
            let found = Command::new("ps")
                .args(["-o", "stat=", "-p", &helper])
                .output()
                .unwrap();
            let state = String::from_utf8(found.stdout).unwrap();
            !state.trim().is_empty() && !state.trim().starts_with('Z')
        };
        while runs() {
            assert!(start.elapsed() < Duration::from_secs(20));
            thread::sleep(Duration::from_millis(20));
        }
    }
}
