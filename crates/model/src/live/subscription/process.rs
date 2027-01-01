// SPDX-License-Identifier: AGPL-3.0-only
//! Run an official client without letting it outlive its owner.
use super::unfinished::Unfinished;
use std::{
    env,
    io::{self, BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex, PoisonError, mpsc},
    time::Duration,
};
use tempfile::TempDir;

/// Everything a client inherits. Provider keys, tokens, endpoints, model
/// overrides and the marks of an enclosing client session are never listed,
/// so a new one cannot slip past a list of names to remove.
const KEPT: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TZ",
    "TMPDIR",
    "TEMP",
    "TMP",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_CACHE_HOME",
    "XDG_STATE_HOME",
    "XDG_RUNTIME_DIR",
    "DBUS_SESSION_BUS_ADDRESS",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "http_proxy",
    "https_proxy",
    "all_proxy",
    "no_proxy",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "NODE_EXTRA_CA_CERTS",
    "SYSTEMROOT",
    "SYSTEMDRIVE",
    "WINDIR",
    "COMSPEC",
    "PATHEXT",
    "USERNAME",
    "USERPROFILE",
    "HOMEDRIVE",
    "HOMEPATH",
    "APPDATA",
    "LOCALAPPDATA",
    "PROGRAMDATA",
    "PROGRAMFILES",
];

pub(super) fn command(program: &Path) -> Command {
    let mut command = Command::new(program);
    command.env_clear();
    command.envs(
        KEPT.iter()
            .filter_map(|name| Some((name, env::var_os(name)?))),
    );
    command
}

fn executable(path: &Path) -> bool {
    #[cfg(unix)]
    let runs = |meta: &std::fs::Metadata| {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    };
    #[cfg(not(unix))]
    let runs = |_: &std::fs::Metadata| true;
    path.metadata()
        .is_ok_and(|meta| meta.is_file() && runs(&meta))
}

pub(super) fn home() -> Option<PathBuf> {
    let name = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    env::var_os(name)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
}

/// Search `PATH`, then the client's usual install folders. Relative entries
/// are skipped: the agent can write to the current folder.
pub(super) fn find(name: &str, folders: &[&str]) -> Option<PathBuf> {
    let path = env::var_os("PATH").unwrap_or_default();
    let names: Vec<_> = if cfg!(windows) {
        ["exe", "cmd"].map(|kind| format!("{name}.{kind}")).into()
    } else {
        vec![name.to_owned()]
    };
    let home = home();
    let usual = folders
        .iter()
        .filter_map(|folder| match folder.strip_prefix("~/") {
            Some(rest) => home.as_ref().map(|home| home.join(rest)),
            None => Some(PathBuf::from(folder)),
        });
    env::split_paths(&path)
        .chain(usual)
        .filter(|folder| folder.is_absolute())
        .flat_map(|folder| {
            names
                .iter()
                .map(move |name| folder.join(name))
                .collect::<Vec<_>>()
        })
        .find(|file| executable(file))
}

pub(super) fn chosen(path: &Path) -> Option<PathBuf> {
    (path.is_absolute() && executable(path)).then(|| path.to_owned())
}

/// One line of output, tool results and images included.
const MAX_LINE: u64 = 64 * 1024 * 1024;

/// A client in its own process group. Drop kills and reaps the whole group
/// before removing the private folder it was working in, unless another client
/// goes on there.
pub(super) struct Process {
    /// Present until drop.
    child: Option<Child>,
    grace: Duration,
    input: Option<mpsc::Sender<Vec<u8>>>,
    lines: tokio::sync::mpsc::Receiver<String>,
    pub scratch: Arc<TempDir>,
}

impl Process {
    /// `watch` sees every line as it arrives, even while nobody reads.
    pub fn spawn(
        command: Command,
        scratch: impl Into<Arc<TempDir>>,
        watch: impl Fn(&str) + Send + 'static,
    ) -> io::Result<Self> {
        // Provider diagnostics can name the account. Keep none of them.
        Self::spawn_noting(command, Stdio::null(), scratch, watch)
    }

    /// Like [`Self::spawn`], with a place for what the client warns about.
    pub fn spawn_noting(
        mut command: Command,
        notes: Stdio,
        scratch: impl Into<Arc<TempDir>>,
        watch: impl Fn(&str) + Send + 'static,
    ) -> io::Result<Self> {
        let scratch = scratch.into();
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        let mut child = command
            .current_dir(scratch.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(notes)
            .spawn()?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let (input, queued) = mpsc::channel::<Vec<u8>>();
        let (heard, lines) = tokio::sync::mpsc::channel(256);
        // Constructed first, so an error below still ends the child.
        let process = Self {
            child: Some(child),
            grace: Duration::ZERO,
            input: Some(input),
            lines,
            scratch,
        };
        let (Some(mut stdin), Some(stdout)) = (stdin, stdout) else {
            return Err(io::ErrorKind::BrokenPipe.into());
        };
        // Pipe threads keep a full pipe on one side from blocking the other,
        // and work under any runtime. Both end with the child or the owner.
        std::thread::Builder::new()
            .name("subscription-input".into())
            .spawn(move || {
                for bytes in queued {
                    if stdin
                        .write_all(&bytes)
                        .and_then(|()| stdin.flush())
                        .is_err()
                    {
                        return;
                    }
                }
            })?;
        std::thread::Builder::new()
            .name("subscription-output".into())
            .spawn(move || {
                let mut stdout = BufReader::new(stdout);
                loop {
                    let mut line = Vec::new();
                    let read = (&mut stdout).take(MAX_LINE).read_until(b'\n', &mut line);
                    if !read.is_ok_and(|n| n > 0) || line.last() != Some(&b'\n') {
                        return;
                    }
                    let Ok(line) = String::from_utf8(line) else {
                        return;
                    };
                    watch(&line);
                    if heard.blocking_send(line).is_err() {
                        return;
                    }
                }
            })?;
        Ok(process)
    }

    /// Let the client finish saving its own sign-in before it is killed.
    #[must_use]
    pub fn with_grace(mut self, grace: Duration) -> Self {
        self.grace = grace;
        self
    }

    pub fn send(&self, mut line: String) {
        line.push('\n');
        // A closed pipe also ends the output, which reports the failure.
        if let Some(input) = &self.input {
            let _ = input.send(line.into_bytes());
        }
    }

    /// The private folder that lives as long as the client.
    pub fn folder(&self) -> &Path {
        self.scratch.path()
    }

    /// `None` once the client has ended or sent something that is not text.
    pub async fn line(&mut self) -> Option<String> {
        self.lines.recv().await
    }

    /// Wait until the client has closed its output, which it does at its end.
    /// What it still says is dropped.
    pub async fn ended(&mut self) {
        while self.line().await.is_some() {}
    }

    /// A line that has already arrived.
    pub fn waiting(&mut self) -> Option<String> {
        self.lines.try_recv().ok()
    }
}

/// End the whole group and reap the child.
pub(super) fn end(mut child: Child, grace: Duration) {
    // The child has not been waited for, so its ID still names this group.
    #[cfg(unix)]
    if let Some(group) = i32::try_from(child.id())
        .ok()
        .and_then(rustix::process::Pid::from_raw)
    {
        use rustix::process::{Signal, WaitId, WaitIdOptions, kill_process_group, waitid};
        if !grace.is_zero() {
            let _ = kill_process_group(group, Signal::TERM);
            let deadline = std::time::Instant::now() + grace;
            // Look without reaping. A reaped ID could name another group.
            let look = WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT;
            while std::time::Instant::now() < deadline
                && matches!(waitid(WaitId::Pid(group), look), Ok(None))
            {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        let _ = kill_process_group(group, Signal::KILL);
    }
    #[cfg(not(unix))]
    let _ = grace;
    let _ = child.kill();
    let _ = child.wait();
}

impl Drop for Process {
    fn drop(&mut self) {
        self.input = None;
        self.lines.close();
        let Some(child) = self.child.take() else {
            return;
        };
        let grace = self.grace;
        if grace.is_zero() {
            return end(child, grace);
        }
        // Waiting here would hold up the caller, who may just have cancelled.
        let held = Arc::new(Mutex::new(Some((child, self.scratch.clone()))));
        let (taken, unfinished) = (held.clone(), Unfinished::new());
        let finish = |held: &Mutex<Option<(Child, Arc<TempDir>)>>, grace| {
            let held = held.lock().unwrap_or_else(PoisonError::into_inner).take();
            if let Some((child, _scratch)) = held {
                end(child, grace);
            }
        };
        let ending = std::thread::Builder::new()
            .name("subscription-ending".into())
            .spawn(move || {
                finish(&taken, grace);
                drop(unfinished);
            });
        if ending.is_err() {
            finish(&held, Duration::ZERO);
        }
    }
}
