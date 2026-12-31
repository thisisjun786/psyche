// SPDX-License-Identifier: AGPL-3.0-only
//! Signing in without a terminal, and signing out.
//!
//! Psyche removes only a sign-in that it holds itself. An official client
//! forgets its own when asked, so nothing here deletes another program's file.
use super::{Provider, SIGN_IN, SignIn, Subscription, chatgpt, fatal, process};
use psys_types::ModelError;
use reqwest::Url;
use std::{
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::Duration,
};

/// How long a client may take to show its code.
const SHOWN: Duration = Duration::from_secs(45);
/// A client that opens a browser fails within this time or waits for it.
const OPENED: Duration = Duration::from_secs(2);
const LINES: usize = 256;
const START: &str = "The official subscription client did not start";
const CODE: &str =
    "The official subscription client showed no sign-in code. Sign in from a terminal instead";

pub(super) fn grok_file(folder: &Path) -> PathBuf {
    folder.join("grok-direct.json")
}

impl Subscription {
    /// The file of a sign-in that Psyche holds. `None` if the official client
    /// holds it.
    fn held(&self, sign_in: &SignIn) -> Option<PathBuf> {
        let folder = sign_in.directory.as_deref()?;
        match self.provider {
            Provider::ChatGpt if sign_in.managed => Some(chatgpt::file(folder)),
            Provider::GrokDirect => Some(grok_file(folder)),
            _ => None,
        }
    }

    /// Whether Psyche holds a sign-in for this account. `None` if the official
    /// client does, or the account is unknown.
    #[must_use]
    pub fn holds(&self, account: &str) -> Option<bool> {
        let file = self.held(self.find(Some(account))?)?;
        Some(std::fs::symlink_metadata(file).is_ok())
    }

    /// Remove a sign-in that Psyche holds. Returns whether there was one.
    ///
    /// # Errors
    /// Fails for a sign-in of an official client, or if the file stays.
    pub async fn sign_out(&self, account: &str) -> Result<bool, ModelError> {
        let sign_in = self.find(Some(account)).ok_or_else(|| fatal(SIGN_IN))?;
        let file = self.held(sign_in).ok_or_else(|| {
            fatal("This sign-in belongs to its official client, which has to sign out itself")
        })?;
        chatgpt::remove(&file)
            .await
            .map_err(|_| fatal("The sign-in file could not be removed"))
    }

    /// The official client's own sign-out for one account.
    ///
    /// # Errors
    /// Fails if the account is not configured, the client is not installed or
    /// it can only sign out of its usual folder.
    pub fn logout(&self, account: &str) -> Result<Command, ModelError> {
        let sign_in = self.find(Some(account)).ok_or_else(|| fatal(SIGN_IN))?;
        let harness = self.provider.harness()?;
        let program = harness.program(self.program.as_deref())?;
        harness
            .logout(&program, sign_in.directory.as_deref())
            .ok_or_else(|| fatal("The official client cannot sign out of one folder"))
    }

    /// Forget what is known about an account after its sign-out. `stays` says
    /// whether it is still configured.
    pub fn left(&self, account: &str, stays: bool) {
        if let Some(sign_in) = self.find(Some(account)) {
            self.slot(sign_in).left(stays);
        }
    }

    /// Run the official client's sign-in without a terminal. Drop the result
    /// to end the client.
    ///
    /// # Errors
    /// Fails if the account is not configured or the client does not start.
    pub fn client_login(&self, account: &str) -> Result<ClientLogin, ModelError> {
        let command = self.login(Some(account))?;
        ClientLogin::start(self.provider, command).map_err(|_| fatal(START))
    }
}

/// What a client's sign-in needs from the person.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClientStep {
    /// Open the page in any browser and enter the code.
    Code { url: String, code: String },
    /// Finish on the page that the client opened on this computer.
    Browser,
    /// Nothing. The client has ended.
    Ended,
}

/// The sign-in of an official client. Dropping it ends the client and
/// everything it started. The client's own words are never passed on.
pub struct ClientLogin {
    provider: Provider,
    child: Option<Child>,
    lines: tokio::sync::mpsc::Receiver<String>,
    /// The client works in an empty folder, away from what an agent can write.
    _scratch: tempfile::TempDir,
}

impl ClientLogin {
    fn start(provider: Provider, mut command: Command) -> std::io::Result<Self> {
        let scratch = tempfile::tempdir()?;
        let (output, all) = std::io::pipe()?;
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        let child = command
            .current_dir(scratch.path())
            // Open but silent. A closed one could look like a refusal.
            .stdin(Stdio::piped())
            .stdout(all.try_clone()?)
            .stderr(all)
            .spawn()?;
        // The command still holds the writing ends, which would hide the end.
        drop(command);
        let (heard, lines) = tokio::sync::mpsc::channel(LINES);
        let login = Self {
            provider,
            child: Some(child),
            lines,
            _scratch: scratch,
        };
        std::thread::Builder::new()
            .name("subscription-sign-in".into())
            .spawn(move || {
                let mut output = BufReader::new(output);
                loop {
                    let mut line = Vec::new();
                    let read = (&mut output).take(64 * 1024).read_until(b'\n', &mut line);
                    if !read.is_ok_and(|n| n > 0) {
                        return;
                    }
                    // Keep reading for a client that would block on a full pipe.
                    let _ = heard.try_send(String::from_utf8_lossy(&line).into_owned());
                }
            })?;
        Ok(login)
    }

    /// Wait until the client shows what the person has to do.
    ///
    /// # Errors
    /// Fails if it shows nothing usable in time.
    pub async fn step(&mut self) -> Result<ClientStep, ModelError> {
        if self.provider == Provider::Claude {
            // Its printed link asks for a code to paste, which needs a terminal.
            let ended = tokio::time::timeout(OPENED, self.ended()).await;
            return Ok(ended.map_or(ClientStep::Browser, |_| ClientStep::Ended));
        }
        let (mut url, mut code) = (None, None);
        let read = async {
            while let Some(line) = self.lines.recv().await {
                for word in plain(&line).split_whitespace() {
                    if let Some((page, filled)) = page(self.provider, word) {
                        url = Some(page);
                        code = filled.or(code.take());
                    } else if one_time(word) {
                        code = Some(word.to_owned());
                    }
                }
                if let (Some(url), Some(code)) = (&url, &code) {
                    return ClientStep::Code {
                        url: url.clone(),
                        code: code.clone(),
                    };
                }
            }
            ClientStep::Ended
        };
        tokio::time::timeout(SHOWN, read)
            .await
            .map_err(|_| fatal(CODE))
    }

    /// Wait for the client to end. Returns whether it signed in.
    pub async fn finish(mut self) -> bool {
        self.ended().await
    }

    async fn ended(&mut self) -> bool {
        loop {
            match self.child.as_mut().map(succeeded) {
                Some(Some(done)) => return done,
                None => return false,
                Some(None) => tokio::time::sleep(Duration::from_millis(50)).await,
            }
        }
    }
}

impl Drop for ClientLogin {
    fn drop(&mut self) {
        if let Some(child) = self.child.take() {
            process::end(child, Duration::ZERO);
        }
    }
}

/// How the client ended, without reaping it. Its ID still names its group.
#[cfg(unix)]
fn succeeded(child: &mut Child) -> Option<bool> {
    use rustix::process::{Pid, WaitId, WaitIdOptions, waitid};
    let id = i32::try_from(child.id()).ok().and_then(Pid::from_raw)?;
    let look = WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT;
    match waitid(WaitId::Pid(id), look) {
        Ok(None) => None,
        Ok(Some(status)) => Some(status.exit_status() == Some(0)),
        Err(_) => Some(false),
    }
}

#[cfg(not(unix))]
fn succeeded(child: &mut Child) -> Option<bool> {
    match child.try_wait() {
        Ok(status) => status.map(|status| status.success()),
        Err(_) => Some(false),
    }
}

/// A line without the terminal's color codes.
fn plain(line: &str) -> String {
    let mut text = String::new();
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            chars.by_ref().find(char::is_ascii_alphabetic);
        } else {
            text.push(c);
        }
    }
    text
}

/// A page of this provider, and the code when the address already holds it.
/// Every other part of the address is left out.
fn page(provider: Provider, word: &str) -> Option<(String, Option<String>)> {
    let mut url = Url::parse(word.trim_end_matches(['.', ','])).ok()?;
    let host = url.host_str()?;
    let hosts: &[&str] = match provider {
        Provider::Codex => &["openai.com", "chatgpt.com"],
        Provider::Grok => &["x.ai", "grok.com"],
        _ => &[],
    };
    let own = hosts.iter().any(|own| {
        let rest = host.strip_suffix(own);
        rest.is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
    });
    if url.scheme() != "https" || !own || !url.username().is_empty() {
        return None;
    }
    let mut pairs = url.query_pairs();
    let code = pairs.find(|(name, _)| name == "user_code");
    let code = code
        .map(|(_, code)| code.into_owned())
        .filter(|code| one_time(code));
    url.set_query(None);
    url.set_fragment(None);
    Some((url.into(), code))
}

/// A short code such as `ABCD-12345`. A token never looks like this.
fn one_time(word: &str) -> bool {
    let part = |part: &str| {
        (3..=8).contains(&part.len())
            && part
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
    };
    word.len() <= 17 && word.contains('-') && word.split('-').all(part)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn client(provider: Provider, script: &str) -> ClientLogin {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", script]);
        ClientLogin::start(provider, command).unwrap()
    }

    #[tokio::test]
    async fn only_the_page_and_the_code_of_a_client_are_passed_on() {
        let script = "printf 'Hello person@example.invalid sk-secret-token\\n'
            printf 'Open \\033[94mhttps://auth.openai.com/codex/device?token=secret\\033[0m\\n'
            printf '   \\033[94mABCD-12345\\033[0m\\n' >&2";
        let mut login = client(Provider::Codex, script);
        assert_eq!(
            login.step().await.unwrap(),
            ClientStep::Code {
                url: "https://auth.openai.com/codex/device".into(),
                code: "ABCD-12345".into()
            }
        );
        assert!(login.finish().await);

        let filled = "echo https://accounts.x.ai/device?user_code=WXYZ-1234; exit 3";
        let mut login = client(Provider::Grok, filled);
        let step = login.step().await.unwrap();
        assert!(matches!(step, ClientStep::Code { code, .. } if code == "WXYZ-1234"));
        assert!(!login.finish().await);

        for other in [
            "https://openai.com.evil.invalid/x",
            "https://evilopenai.com/x",
            "http://openai.com/x",
        ] {
            assert_eq!(page(Provider::Codex, other), None, "{other}");
        }
        for word in ["sk-secret", "ABCDEFGHIJKL", "device-code", "A-B"] {
            assert!(!one_time(word), "{word}");
        }
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn an_abandoned_sign_in_ends_the_client_and_its_helpers() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("helper");
        let script = format!("sleep 600 & echo $! > '{}'; wait", file.display());
        let mut login = client(Provider::Claude, &script);
        assert_eq!(login.step().await.unwrap(), ClientStep::Browser);
        let helper = std::fs::read_to_string(&file).unwrap();
        drop(login);
        let state = Path::new("/proc").join(helper.trim()).join("stat");
        for _ in 0..100 {
            // A zombie waits only for whoever adopted it.
            match std::fs::read_to_string(&state) {
                Ok(text) if !text.contains(") Z ") => {}
                _ => return,
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("the helper outlived its client");
    }

    #[tokio::test]
    async fn signing_out_removes_one_held_sign_in() {
        let state = tempfile::tempdir().unwrap();
        let sign_in = |name: &str| SignIn {
            account: name.into(),
            directory: Some(state.path().join(name)),
            managed: true,
        };
        let mut settings = Subscription {
            provider: Provider::ChatGpt,
            sign_ins: vec![sign_in("a"), sign_in("b")],
            pin: None,
            order: vec![],
            program: None,
            state: Some(state.path().join("state")),
            oauth: None,
            cutoff: Default::default(),
        };
        for name in ["a", "b"] {
            std::fs::create_dir(state.path().join(name)).unwrap();
            for file in ["chatgpt.json", "chatgpt.json.new", "grok-direct.json"] {
                std::fs::write(state.path().join(name).join(file), "{}").unwrap();
            }
        }
        let there = |name: &str, file: &str| state.path().join(name).join(file).exists();
        assert!(settings.sign_out("a").await.unwrap());
        assert!(!settings.sign_out("a").await.unwrap());
        assert_eq!(settings.holds("a"), Some(false));
        assert_eq!(settings.holds("b"), Some(true));
        assert!(!there("a", "chatgpt.json.new") && there("a", "grok-direct.json"));
        settings.provider = Provider::GrokDirect;
        assert!(settings.sign_out("a").await.unwrap());
        // The folder of an official client is never touched.
        settings.provider = Provider::ChatGpt;
        settings.sign_ins[1].managed = false;
        assert!(settings.sign_out("b").await.is_err());
        settings.provider = Provider::Codex;
        assert!(settings.sign_out("b").await.is_err());
        assert!(there("b", "chatgpt.json"));

        settings.left("b", true);
        assert!(settings.standings()[1].needs_sign_in);
        settings.renewed(Some("b"));
        assert!(!settings.standings()[1].needs_sign_in);
    }
}
