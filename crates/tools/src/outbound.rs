// SPDX-License-Identifier: AGPL-3.0-only
//! Hold one job to its [`OutboundPolicy`]. An unrestricted job is started as
//! if this module did not exist.
//!
//! A restricted job gets no network of its own. The kernel refuses its
//! sockets, also for everything it starts. An allow list adds one way out: a
//! proxy on this computer, which the usual variables such as `HTTPS_PROXY`
//! name and which connects only to listed hosts. A program that ignores those
//! variables reaches nothing. Local TCP servers are out of reach too, unless
//! the list names them.
//!
//! This covers the job's own processes. Another service that acts for it,
//! such as a Docker daemon behind a Unix socket, keeps its own access. Landlock
//! matches the port of the proxy but not its address, so the proxy takes a
//! random one.
//!
//! Linux on x86-64 or ARM64 enforces this, and an allow list needs Landlock
//! ABI 4 (Linux 6.7). Elsewhere [`Outbound::open`] fails for a restricted job.
use psys_contract::outbound::OutboundPolicy;
use std::io;
use std::path::PathBuf;
use std::process::{Command, ExitCode, Stdio};

mod proxy;
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod sockets;

const FLAG: &str = "--outbound";
/// Tells the web tools of a restricted worker which proxy to use.
#[doc(hidden)]
pub const PROXY: &str = "PSYCHE_OUTBOUND_PROXY";

/// Call this early in the `main` of a program that serves as the launcher,
/// before it starts a thread. With the status it returns, exit at once. Any
/// other start of the program gets `None`.
pub fn worker_entry() -> Option<ExitCode> {
    let mut args = std::env::args_os().skip(1);
    if args.next()? != FLAG {
        return None;
    }
    let result = run(args);
    if let Err(error) = result {
        eprintln!("The outbound network policy cannot be enforced: {error}");
        return Some(ExitCode::FAILURE);
    }
    Some(ExitCode::SUCCESS)
}

/// Restrict this process and become the program. Without a program, only
/// find out whether restricting works.
fn run(mut args: impl Iterator<Item = std::ffi::OsString>) -> io::Result<()> {
    let port = args.next().ok_or(io::ErrorKind::InvalidInput)?;
    let port = port.to_str().ok_or(io::ErrorKind::InvalidInput)?;
    let port = match port {
        "none" => None,
        port => Some(port.parse().map_err(|_| io::ErrorKind::InvalidInput)?),
    };
    restrict(port)?;
    let Some(program) = args.next() else {
        return Ok(());
    };
    Err(std::os::unix::process::CommandExt::exec(
        Command::new(program).args(args),
    ))
}

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
fn restrict(port: Option<u16>) -> io::Result<()> {
    sockets::restrict(port)
}

#[cfg(not(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
)))]
fn restrict(_: Option<u16>) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "this system has no way to restrict one job",
    ))
}

/// The network access of one job. Keep it until the job has ended, because
/// dropping it closes the proxy.
#[derive(Default)]
pub struct Outbound(Option<Limit>);

struct Limit {
    launcher: PathBuf,
    proxy: Option<proxy::Proxy>,
}

impl Outbound {
    /// `launcher` is an absolute path to a trusted program that calls
    /// [`worker_entry`], such as `psyche-worker`. An unrestricted job never
    /// uses it.
    ///
    /// # Errors
    /// Fails if this computer cannot enforce the policy. Do not start the job
    /// then. Other jobs are not affected.
    pub fn open(policy: &OutboundPolicy, launcher: PathBuf) -> io::Result<Self> {
        if !policy.restricts() {
            return Ok(Self(None));
        }
        if !launcher.is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the launcher path is not absolute",
            ));
        }
        let proxy = match policy {
            OutboundPolicy::AllowList { .. } => Some(proxy::Proxy::open(policy.clone())?),
            _ => None,
        };
        let limit = Limit { launcher, proxy };
        let probe = limit
            .launch()
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()?;
        if !probe.status.success() {
            let reason = String::from_utf8_lossy(&probe.stderr).trim().to_owned();
            return Err(io::Error::new(io::ErrorKind::Unsupported, reason));
        }
        Ok(Self(Some(limit)))
    }

    /// Start a command that keeps to the policy. Clear or change its
    /// environment first if you need to, then call [`Self::environment`].
    #[must_use]
    pub fn command(&self, program: impl AsRef<std::ffi::OsStr>) -> Command {
        match &self.0 {
            None => Command::new(program),
            Some(limit) => {
                let mut command = limit.launch();
                command.arg(program);
                command
            }
        }
    }

    /// Point the command at the proxy. Does nothing for an unrestricted job.
    pub fn environment(&self, command: &mut Command) {
        let Some(limit) = &self.0 else {
            return;
        };
        for name in ["no_proxy", "NO_PROXY"] {
            command.env_remove(name);
        }
        let url = limit
            .proxy
            .as_ref()
            .map(|proxy| format!("http://127.0.0.1:{}", proxy.port()));
        for name in [
            "http_proxy",
            "https_proxy",
            "all_proxy",
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
            PROXY,
        ] {
            match &url {
                Some(url) => command.env(name, url),
                None => command.env_remove(name),
            };
        }
        if url.is_some() {
            // Node ignores the variables above unless asked.
            command.env("NODE_USE_ENV_PROXY", "1");
        }
    }
}

impl Limit {
    fn launch(&self) -> Command {
        let mut command = Command::new(&self.launcher);
        command.arg(FLAG).arg(match &self.proxy {
            Some(proxy) => proxy.port().to_string(),
            None => "none".into(),
        });
        command
    }
}
