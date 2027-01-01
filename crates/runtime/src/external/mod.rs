// SPDX-License-Identifier: AGPL-3.0-only
//! A single outward tool, bound by the host to an authenticated session.
//! The journal issues the only capability that can release its request.
#[cfg(all(target_arch = "x86_64", target_pointer_width = "64"))]
mod supervisor;
mod wire;

use psys_outlets::{
    BoxFuture,
    worker::{Progress, Protocol},
};
use psys_session_journal::{
    Begun,
    tools::{Effect, Gone, Identity, Pending, Release, Reopened, Running, Stopped, Tools},
};
use psys_types::{ActResult, Call, Kind, SessionKey};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    os::unix::{fs::DirBuilderExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{ChildStdin, Command, Stdio},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::{mpsc, oneshot};

const MAX_FRAME: usize = 4096;
const SUPERVISE: &str = "--psyche-supervise-worker";

/// Call at the very start of a trusted single-threaded executable, before
/// starting the application or its async runtime. Return this status directly.
pub fn supervisor_entry() -> Option<std::process::ExitCode> {
    use std::process::ExitCode;
    let mut args = std::env::args_os().skip(1);
    if args.next()?.as_os_str() != SUPERVISE {
        return None;
    }
    #[cfg(all(target_arch = "x86_64", target_pointer_width = "64"))]
    if let (Some(worker), Some(proof), None) = (args.next(), args.next(), args.next())
        && supervisor::run(Path::new(&worker), Path::new(&proof)).unwrap_or(false)
    {
        return Some(ExitCode::SUCCESS);
    }
    Some(ExitCode::FAILURE)
}

struct ExternalWorker {
    session: SessionKey,
    tool: String,
    supervisor: PathBuf,
    program: PathBuf,
    state: PathBuf,
    protocol: Protocol,
    send: mpsc::Sender<Progress>,
}

/// Install a dedicated child tool factory. The host owns the executable
/// running supervisor_entry, the worker and a private persistent state
/// directory outside writable project trees. Keep paths independent of model input.
pub fn install(
    parts: &mut crate::Parts,
    tool: String,
    supervisor: PathBuf,
    program: PathBuf,
    state: PathBuf,
    protocol: Protocol,
    send: mpsc::Sender<Progress>,
) {
    parts.external_tool = Some(tool.clone());
    parts.child_hands = Some(Arc::new(move |key, _| {
        Ok(Arc::new(ExternalWorker {
            session: key.clone(),
            tool: tool.clone(),
            supervisor: supervisor.clone(),
            program: program.clone(),
            state: state.clone(),
            protocol,
            send: send.clone(),
        }))
    }));
}

impl ExternalWorker {
    fn prepare(&self, begun: Begun) -> Option<Handle> {
        let call = begun.call();
        if begun.session() != &self.session
            || call.tool != self.tool
            || call.act.kind != Kind::Outward
            || call.args.len() > MAX_FRAME
            || !self.supervisor.is_absolute()
            || !self.program.is_absolute()
            || !self.state.is_absolute()
        {
            return None;
        }
        let request: wire::Request = serde_json::from_str(&call.args).ok()?;
        let mut launch_id = [0; 16];
        File::open("/dev/urandom")
            .ok()?
            .read_exact(&mut launch_id)
            .ok()?;
        let id = hex(launch_id);
        let bytes = request.encode(self.protocol, &id)?;
        let root = self.state.join(&id);
        let work = root.join("work");
        let private = |p: &Path| fs::DirBuilder::new().mode(0o700).create(p);
        private(&root).ok()?;
        private(&work).ok()?;
        let mut child = Command::new(&self.supervisor)
            .process_group(0)
            .arg(SUPERVISE)
            .arg(&self.program)
            .arg(root.join("gone"))
            .env_clear()
            .env("PSYCHE_LAUNCH", &id)
            .env("PSYCHE_HOST_PID", std::process::id().to_string())
            .current_dir(&work)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let pid = child.id();
        let Ok(start_time) = started(pid) else {
            drop(child.stdin.take());
            let _ = child.wait();
            return None;
        };
        let identity = Identity {
            pid,
            start_time,
            launch_id,
        };
        let launch = identity.clone();
        let event = Progress {
            session: self.session.clone(),
            run: begun.run(),
            act: call.act,
            id: id.clone(),
            percent: 0,
        };
        let gate = Arc::new(Mutex::new(child.stdin.take()));
        let input = Arc::downgrade(&gate);
        let output = child.stdout.take().expect("piped stdout");
        let send = self.send.clone();
        let protocol = self.protocol;
        let (done, finished) = oneshot::channel();
        // Always reap, including when the pending handle is dropped during sync.
        tokio::task::spawn_blocking(move || {
            let claims = wire::collect(output, protocol, event, &send);
            if claims.is_none()
                && let Some(pipe) = input.upgrade()
            {
                pipe.lock().unwrap().take();
            }
            let success = child.wait().is_ok_and(|s| s.success());
            let gone = confirmed(&root, &launch);
            let verified = if gone && success {
                claims.and_then(|c| crate::children::worker::verify(&work, &request.outputs, c))
            } else {
                None
            };
            // The core owns retention. Even a verified result has not
            // reached durable storage yet and may lose a race with stop.
            let result = verified.map_or(ActResult::Unknown, |files| {
                ActResult::Completed(wire::receipt(&id, files))
            });
            let _ = done.send((gone, result));
        });
        Some(Handle {
            call: call.clone(),
            identity,
            bytes,
            gate,
            finished,
        })
    }
}

fn hex(id: [u8; 16]) -> String {
    format!("{:032x}", u128::from_be_bytes(id))
}
fn confirmed(root: &Path, launch: &Identity) -> bool {
    let expected = format!(
        "{} {} {}",
        hex(launch.launch_id),
        launch.pid,
        launch.start_time
    );
    fs::read(root.join("gone")).is_ok_and(|bytes| bytes == expected.as_bytes())
        && match started(launch.pid) {
            Ok(start) => start != launch.start_time,
            Err(e) => e.kind() == io::ErrorKind::NotFound,
        }
}
fn started(pid: u32) -> io::Result<u64> {
    fs::read_to_string(format!("/proc/{pid}/stat"))?
        .rsplit_once(')')
        .and_then(|(_, tail)| tail.split_whitespace().nth(19)?.parse().ok())
        .ok_or_else(|| io::Error::other("missing supervisor start time"))
}

impl Tools for ExternalWorker {
    fn launch(&self, begun: Begun) -> BoxFuture<'_, Result<Box<dyn Pending>, String>> {
        Box::pin(async move {
            self.prepare(begun)
                .map(|h| Box::new(h) as Box<dyn Pending>)
                .ok_or_else(|| "Cannot prepare external worker.".into())
        })
    }

    fn reopen<'a>(&'a self, identity: &'a Identity) -> BoxFuture<'a, Reopened> {
        Box::pin(async move {
            let id = hex(identity.launch_id);
            // Only the trusted supervisor can write this marker. A dead
            // leader or a recycled PID alone says nothing about descendants.
            if confirmed(&self.state.join(&id), identity) {
                Reopened::Gone
            } else {
                Reopened::CannotTell
            }
        })
    }

    fn check<'a>(&'a self, _: Gone<'a>) -> BoxFuture<'a, Effect> {
        Box::pin(async { Effect::Unknown })
    }
}

struct Handle {
    call: Call,
    identity: Identity,
    bytes: Vec<u8>,
    gate: Arc<Mutex<Option<ChildStdin>>>,
    finished: oneshot::Receiver<(bool, ActResult)>,
}

impl Pending for Handle {
    fn final_call(&self) -> Option<&Call> {
        Some(&self.call)
    }
    fn identity(&self) -> Identity {
        self.identity.clone()
    }
    fn release(self: Box<Self>, permit: Release<'_>) -> Option<Box<dyn Running>> {
        if permit.receipt().identity != self.identity {
            return None;
        }
        self.gate
            .lock()
            .ok()?
            .as_mut()?
            .write_all(&self.bytes)
            .ok()?;
        Some(self)
    }
}

impl Running for Handle {
    fn finish(&mut self) -> BoxFuture<'_, ActResult> {
        Box::pin(async {
            (&mut self.finished)
                .await
                .map_or(ActResult::Unknown, |(_, result)| result)
        })
    }

    fn stop(mut self: Box<Self>) -> BoxFuture<'static, Stopped> {
        self.gate.lock().unwrap().take();
        Box::pin(async move {
            let gone = matches!(
                tokio::time::timeout(Duration::from_secs(2), &mut self.finished).await,
                Ok(Ok((true, _)))
            );
            Stopped {
                gone,
                text: "Cancelled. External effects are unknown.".into(),
            }
        })
    }
}
