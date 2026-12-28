// SPDX-License-Identifier: MIT
//! Run an official client without letting it outlive its owner.
use std::{
    env,
    io::{self, BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc,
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
/// before removing the private folder it was working in.
pub(super) struct Process {
    child: Child,
    input: Option<mpsc::Sender<Vec<u8>>>,
    lines: tokio::sync::mpsc::Receiver<String>,
    pub scratch: TempDir,
}

impl Process {
    /// `watch` sees every line as it arrives, even while nobody reads.
    pub fn spawn(
        mut command: Command,
        scratch: TempDir,
        watch: impl Fn(&str) + Send + 'static,
    ) -> io::Result<Self> {
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        let mut child = command
            .current_dir(scratch.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            // Provider diagnostics can name the account. Keep none of them.
            .stderr(Stdio::null())
            .spawn()?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let (input, queued) = mpsc::channel::<Vec<u8>>();
        let (heard, lines) = tokio::sync::mpsc::channel(256);
        // Constructed first, so an error below still ends the child.
        let process = Self {
            child,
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

    pub fn send(&self, mut line: String) {
        line.push('\n');
        // A closed pipe also ends the output, which reports the failure.
        if let Some(input) = &self.input {
            let _ = input.send(line.into_bytes());
        }
    }

    /// `None` once the client has ended or sent something that is not text.
    pub async fn line(&mut self) -> Option<String> {
        self.lines.recv().await
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        self.input = None;
        self.lines.close();
        // The child has not been waited for, so its ID still names this group.
        #[cfg(unix)]
        if let Some(group) = i32::try_from(self.child.id())
            .ok()
            .and_then(rustix::process::Pid::from_raw)
        {
            let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
