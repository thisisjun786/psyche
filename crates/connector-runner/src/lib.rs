// SPDX-License-Identifier: AGPL-3.0-only
#![forbid(unsafe_code)]
#![doc = include_str!("../README.md")]

use rustix::process::{Pid, Signal, kill_process_group};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, Command},
};

/// The version of the lines in both directions.
pub const PROTOCOL: u32 = 1;

/// Why a call has no result. Nothing here quotes the program, so an error is
/// safe to log. [`Error::code`] never changes its words.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// The path is relative, or the system could not start what is there.
    #[error("the connector could not be started")]
    Start,
    #[error("the connector took too long")]
    TimedOut,
    #[error("the connector wrote more than it may")]
    TooLarge,
    #[error("the connector does not speak version 1 of the protocol")]
    Protocol,
    /// It may have crashed. Items that came before are not handed on.
    #[error("the connector ended without a result")]
    Ended,
    #[error("the connector reported a failure: {}", .0.code())]
    Reported(Failure),
}

/// What a connector may report.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Failure {
    /// The account needs to be signed in again.
    SignIn,
    RateLimited,
    /// The service or the device did not answer. Try again later.
    Unavailable,
    /// The connector does not support this call or its input.
    Unsupported,
    Failed,
}

impl Failure {
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::SignIn => "sign_in",
            Self::RateLimited => "rate_limited",
            Self::Unavailable => "unavailable",
            Self::Unsupported => "unsupported",
            Self::Failed => "failed",
        }
    }
}

impl Error {
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::TimedOut => "timed_out",
            Self::TooLarge => "too_large",
            Self::Protocol => "protocol",
            Self::Ended => "ended",
            Self::Reported(failure) => failure.code(),
        }
    }
}

/// What one call may use. The program and its children end when it runs out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub time: Duration,
    /// Of everything on standard output.
    pub bytes: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            time: Duration::from_secs(120),
            bytes: 64 * 1024 * 1024,
        }
    }
}

/// One program that the owner installed and named by its path.
#[derive(Clone, Debug)]
pub struct Connector {
    program: PathBuf,
    args: Vec<String>,
    pass_env: Vec<String>,
    limits: Limits,
}

/// Everything a finished call returned.
#[derive(Clone, Debug, PartialEq)]
pub struct Reply {
    pub items: Vec<Value>,
    pub done: Value,
}

#[derive(Serialize)]
struct Request<'a> {
    v: u32,
    call: &'a str,
    input: &'a Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Line {
    v: u32,
    #[serde(default, deserialize_with = "present")]
    item: Option<Value>,
    #[serde(default, deserialize_with = "present")]
    done: Option<Value>,
    error: Option<Failure>,
}

/// A field that is there and holds `null` is not a field that is missing.
fn present<'de, D: Deserializer<'de>>(field: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(field).map(Some)
}

impl Connector {
    /// # Errors
    /// [`Error::Start`] for a path that is not absolute. Nothing is looked up in
    /// `PATH`, so only the program that the owner named can run.
    pub fn new(program: impl Into<PathBuf>) -> Result<Self, Error> {
        let program = program.into();
        if !program.is_absolute() {
            return Err(Error::Start);
        }
        Ok(Self {
            program,
            args: Vec::new(),
            pass_env: Vec::new(),
            limits: Limits::default(),
        })
    }

    #[must_use]
    pub fn args(mut self, args: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.args = args.into_iter().map(Into::into).collect();
        self
    }

    /// The names of the variables that the program gets from this process. It gets
    /// no others. A name that is not set here is left out.
    #[must_use]
    pub fn pass_env(mut self, names: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.pass_env = names.into_iter().map(Into::into).collect();
        self
    }

    #[must_use]
    pub const fn limits(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }

    /// Start the program in `folder`, hand it one request and wait for the result.
    /// Its process group ends with the call, also when the caller stops waiting.
    ///
    /// # Errors
    /// See [`Error`]. A failed call hands on none of its items.
    pub async fn call(&self, call: &str, input: &Value, folder: &Path) -> Result<Reply, Error> {
        let request = Request {
            v: PROTOCOL,
            call,
            input,
        };
        let mut request = serde_json::to_vec(&request).map_err(|_| Error::Protocol)?;
        request.push(b'\n');
        let passed = self
            .pass_env
            .iter()
            .filter_map(|name| Some((name, std::env::var_os(name)?)));
        let child = Command::new(&self.program)
            .args(&self.args)
            .env_clear()
            .envs(passed)
            .current_dir(folder)
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| Error::Start)?;
        let mut group = Group(child);
        let (Some(mut stdin), Some(stdout)) = (group.0.stdin.take(), group.0.stdout.take()) else {
            return Err(Error::Start);
        };
        let write = async {
            // A program may answer without reading all of its input.
            let _ = stdin.write_all(&request).await;
            drop(stdin);
            std::future::pending().await
        };
        let result = tokio::select! {
            result = read(stdout, self.limits.bytes) => result,
            () = write => Err(Error::Ended),
            () = tokio::time::sleep(self.limits.time) => Err(Error::TimedOut),
        };
        group.end();
        // The leader is killed or gone. This only collects it.
        let _ = group.0.wait().await;
        result
    }
}

async fn read(stdout: impl AsyncRead + Unpin, limit: u64) -> Result<Reply, Error> {
    // One byte more tells a full allowance from one that ran over.
    let mut stdout = BufReader::new(stdout.take(limit.saturating_add(1)));
    let mut items = Vec::new();
    let mut line = Vec::new();
    let mut total = 0;
    loop {
        line.clear();
        let read = stdout.read_until(b'\n', &mut line).await;
        let read = read.map_err(|_| Error::Ended)?;
        total += read as u64;
        if total > limit {
            return Err(Error::TooLarge);
        }
        // A line that was cut off says nothing.
        if line.last() != Some(&b'\n') {
            return Err(Error::Ended);
        }
        let parsed: Line = serde_json::from_slice(&line).map_err(|_| Error::Protocol)?;
        if parsed.v != PROTOCOL {
            return Err(Error::Protocol);
        }
        match (parsed.item, parsed.done, parsed.error) {
            (Some(item), None, None) => items.push(item),
            (None, Some(done), None) => return Ok(Reply { items, done }),
            (None, None, Some(failure)) => return Err(Error::Reported(failure)),
            _ => return Err(Error::Protocol),
        }
    }
}

/// The program and what it started. Its leader is collected only after the group
/// was ended, so the number still names this group.
struct Group(Child);

impl Group {
    fn end(&self) {
        let id = self.0.id().and_then(|id| i32::try_from(id).ok());
        if let Some(group) = id.and_then(Pid::from_raw) {
            let _ = kill_process_group(group, Signal::KILL);
        }
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        // `id` is `None` once the leader was collected.
        self.end();
    }
}
