// SPDX-License-Identifier: AGPL-3.0-only
use crate::{
    catalog::{self, Access, Action},
    excerpt::{self, Reader},
    kept::Kept,
    outbound::Outbound,
    process::{Process, Start},
    stencil::StencilSearch,
    tree,
};
use psys_outlets::{BoxFuture, Relevance, media};
use psys_session_journal::{
    Begun,
    tools::{
        Effect, Gone, Identity, Launched, Output, Pending, Release, Reopened, Running, Stopped,
        Tools,
    },
};
use psys_types::{ActResult, Call, Kind, SessionKey};
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;
use tokio::sync::oneshot;

/// A trusted session binding. If the session folder holds the worker executable
/// or the journal, name them with [`Hands::with_kept`].
///
/// ```compile_fail,E0308
/// use psys_tools::Hands;
/// use psys_session_journal::tools::Tools;
/// fn bypass(hands: &Hands, call: psys_types::Call) {
///     let _future = hands.launch(call);
/// }
/// ```
///
/// ```compile_fail,E0382
/// use psys_tools::Hands;
/// use psys_session_journal::{Begun, tools::Tools};
/// fn twice(hands: &Hands, begun: Begun) {
///     drop(hands.launch(begun));
///     drop(hands.launch(begun));
/// }
/// ```
pub struct Hands {
    key: SessionKey,
    root: PathBuf,
    worker: PathBuf,
    access: Access,
    search: Option<String>,
    stencil: Option<StencilSearch>,
    relevance: Option<Arc<dyn Relevance>>,
    kept: Kept,
    quiet: Duration,
    environment: Vec<(String, OsString)>,
    outbound: Arc<Outbound>,
}

impl Hands {
    pub fn new(key: SessionKey, root: PathBuf, worker: PathBuf) -> Self {
        Self {
            key,
            root,
            worker,
            access: Access::Session,
            search: None,
            stencil: None,
            relevance: None,
            kept: Kept::default(),
            quiet: crate::idle::LIMIT,
            environment: Vec::new(),
            outbound: Arc::default(),
        }
    }

    /// Search with this SearXNG-compatible address instead of the public
    /// default. Only the worker of a `web_search` receives it.
    pub fn with_search(mut self, url: Option<String>) -> Self {
        self.search = url.filter(|url| !url.is_empty());
        self
    }

    /// Ask Stencil Cloud before the public default. Whenever it does not
    /// answer, the default does. An address of [`Hands::with_search`] comes
    /// before both.
    pub fn with_stencil(mut self, search: Option<StencilSearch>) -> Self {
        self.stencil = search;
        self
    }

    /// Let a `web_fetch` that says what it is about return only the lines that
    /// matter for that. The scorer runs here, so no worker learns its key.
    /// Whenever it has no scores, the page is read in order. A `read` that says
    /// what it is about then reads further, for an outline that has this scorer too.
    pub fn with_relevance(mut self, relevance: Option<Arc<dyn Relevance>>) -> Self {
        self.relevance = relevance;
        self
    }

    /// The reader of a call that asks for a part of a page.
    fn reader(&self, call: &Call) -> Option<Reader> {
        let scorer = self
            .relevance
            .clone()
            .filter(|_| call.tool == "web_fetch")?;
        let Ok(Action::WebFetch { url, offset, about }) = catalog::parse(&call.tool, &call.args)
        else {
            return None;
        };
        Some(Reader {
            scorer,
            runtime: tokio::runtime::Handle::try_current().ok()?,
            url,
            offset,
            about: about.filter(|about| !about.trim().is_empty())?,
        })
    }

    /// Keep these paths out of reach of every tool in any access mode. A shell
    /// is refused where the system cannot enforce it.
    pub fn with_kept(mut self, kept: Kept) -> Self {
        self.kept = kept;
        self
    }

    /// How long a shell command may neither print, compute nor wait for
    /// something the system can name before it counts as stuck.
    pub fn with_quiet_limit(mut self, limit: Duration) -> Self {
        self.quiet = limit;
        self
    }

    /// Set these variables for every tool, such as the job's own `TMPDIR`.
    pub fn with_environment(mut self, variables: Vec<(String, OsString)>) -> Self {
        self.environment = variables;
        self
    }

    /// Hold every tool of this session to one job's outbound network policy.
    /// The default changes nothing.
    pub fn with_outbound(mut self, outbound: Arc<Outbound>) -> Self {
        self.outbound = outbound;
        self
    }

    /// Require OS confinement for shell calls. Refuse if unavailable.
    pub fn with_confinement(mut self, required: bool) -> Self {
        self.access = if required {
            Access::Confined
        } else {
            Access::Session
        };
        self
    }

    /// Give every tool the host account's own access: an ordinary shell and
    /// any file path. Use only after the person chose to run unconfined.
    /// Stops and time limits still end the whole process tree.
    pub fn with_full_access(mut self) -> Self {
        self.access = Access::Full;
        self
    }
}

/// The result of a `read` whose worker returned a file and no text.
fn returned(path: &str, bytes: Vec<u8>) -> ActResult {
    let size = bytes.len();
    let Some(file) = media::attach(path, bytes) else {
        return ActResult::Failed("Tool refused: the file changed while it was read".into());
    };
    let kind = media::Kind::of(&file.mime).map_or("file", media::Kind::label);
    ActResult::Attached {
        text: format!("[{} · {kind} · {size} bytes · attached]", file.name),
        files: vec![file],
    }
}

fn marker(id: &Identity) -> String {
    format!("{:032x}", u128::from_be_bytes(id.launch_id))
}

struct Waiting {
    expected: Launched,
    gate: std::sync::mpsc::Sender<()>,
    handle: Handle,
}

impl Pending for Waiting {
    fn identity(&self) -> Identity {
        self.expected.identity.clone()
    }
    fn release(self: Box<Self>, permit: Release<'_>) -> Option<Box<dyn Running>> {
        if permit.receipt() != &self.expected {
            return None;
        }
        self.gate.send(()).ok()?;
        Some(Box::new(self.handle))
    }
}

struct Handle {
    identity: Identity,
    cancel: Arc<AtomicBool>,
    done: Option<oneshot::Receiver<(ActResult, usize)>>,
    gone: bool,
    output: Option<Output>,
    background: bool,
}

impl Running for Handle {
    fn output(&self) -> Option<Output> {
        self.output.clone()
    }

    fn background(&self) -> bool {
        self.background
    }

    fn finish(&mut self) -> BoxFuture<'_, ActResult> {
        Box::pin(async move {
            let Some(rx) = &mut self.done else {
                return ActResult::Unknown;
            };
            // Await by reference. A cancelled finish still owns the receiver.
            let result = rx.await;
            self.done = None;
            match result {
                Ok((result, _)) => {
                    self.gone = !matches!(
                        result,
                        ActResult::Stopped { gone: false, .. } | ActResult::Unknown
                    );
                    result
                }
                Err(_) => ActResult::Unknown,
            }
        })
    }

    fn stop(mut self: Box<Self>) -> BoxFuture<'static, Stopped> {
        // Cancellation belongs to the call. The receiver only waits for
        // the process thread, which must finish even if nobody polls it.
        self.cancel.store(true, Ordering::Release);
        if !self.gone && self.done.is_none() {
            return stop_recorded(self.identity);
        }
        Box::pin(async move {
            if self.gone {
                return Stopped {
                    gone: true,
                    text: String::new(),
                };
            }
            if let Some(rx) = self.done.take() {
                match rx.await {
                    Ok((ActResult::Stopped { gone, text }, _)) => return Stopped { gone, text },
                    Ok((ActResult::Completed(mut text) | ActResult::Failed(mut text), raw_len)) => {
                        // Completion may already be queued when the caller stops.
                        text.truncate(raw_len);
                        return Stopped { gone: true, text };
                    }
                    Ok((
                        ActResult::Quoted { .. }
                        | ActResult::Attached { .. }
                        | ActResult::Unknown
                        | ActResult::Interrupted
                        | ActResult::Blocked,
                        _,
                    ))
                    | Err(_) => {}
                }
            }
            stop_recorded(self.identity).await
        })
    }
}

fn stop_recorded(id: Identity) -> BoxFuture<'static, Stopped> {
    let (tx, rx) = oneshot::channel();
    let _ = std::thread::Builder::new().spawn(move || {
        let _ = tx.send(tree::stop(id.pid, id.start_time, &marker(&id)).unwrap_or(false));
    });
    Box::pin(async move {
        Stopped {
            gone: rx.await.unwrap_or(false),
            text: String::new(),
        }
    })
}

fn drive(process: &mut Process, cancel: &AtomicBool) -> std::io::Result<String> {
    process.release()?;
    loop {
        if cancel.load(Ordering::Acquire) {
            return process.interrupt("Stopped");
        }
        if let Some(text) = process.poll()? {
            return Ok(text);
        }
    }
}

impl Tools for Hands {
    fn launch(&self, begun: Begun) -> BoxFuture<'_, Result<Box<dyn Pending>, String>> {
        Box::pin(async move {
            let call = begun.call();
            let kind = if catalog::is_read(&call.tool) {
                Kind::Read
            } else {
                Kind::Outward
            };
            if begun.session() != &self.key || call.act.kind != kind {
                return Err("session or tool kind does not match authorization".into());
            }
            if !self.worker.is_absolute() || !self.root.is_absolute() {
                return Err("worker and session paths must be absolute".into());
            }
            let own = self.search.as_deref().map(|url| [(crate::SEARCH_URL, url)]);
            let cloud = self.stencil.as_ref().filter(|_| own.is_none());
            let settings = cloud.and_then(StencilSearch::settings);
            let reader = self.reader(call);
            let search = match (&own, &settings) {
                // Only an outline can choose the lines of a file. A program, or
                // a session without `look_back`, has none and gets one page.
                _ if reader.is_some()
                    || call.tool == "read" && begun.outlined() && self.relevance.is_some() =>
                {
                    &[(excerpt::LONG, "1")]
                }
                (Some(own), _) => own.as_slice(),
                (None, Some(settings)) => settings,
                (None, None) => &[],
            };
            let start = Start {
                command: self.outbound.command(&self.worker),
                prepare: &|command| {
                    command.envs(self.environment.iter().map(|(name, value)| (name, value)));
                    self.outbound.environment(command);
                },
            };
            let mut process = Process::gated(
                start,
                &self.root,
                &call.tool,
                &call.args,
                self.access,
                search,
                &self.kept,
            )
            .map_err(|e| format!("cannot launch worker: {e}"))?;
            process.quiet_limit(self.quiet);
            let identity = Identity {
                pid: process.pid(),
                start_time: process.start,
                launch_id: u128::from_str_radix(&process.nonce, 16)
                    .expect("generated hex")
                    .to_be_bytes(),
            };
            let expected = Launched {
                run: begun.run(),
                act: call.act.id,
                revision: call.act.rev,
                identity: identity.clone(),
            };
            let (gate, wait) = std::sync::mpsc::channel();
            let (tx, rx) = oneshot::channel();
            let cancel = Arc::new(AtomicBool::new(false));
            let handle = Handle {
                identity,
                cancel: cancel.clone(),
                done: Some(rx),
                gone: false,
                // A read answers all at once and never waits for the folder.
                output: (!catalog::is_read(&call.tool)).then(|| process.live.clone()),
                background: process.background,
            };
            let path = match catalog::parse(&call.tool, &call.args) {
                Ok(Action::Read { path, .. }) => Some(path),
                _ => None,
            };
            let cloud = cloud.filter(|_| call.tool == "web_search").cloned();
            std::thread::Builder::new()
                .spawn(move || {
                    if wait.recv().is_err() {
                        let _ = process.interrupt("Launch cancelled");
                        let _ = process.child.wait();
                        return;
                    }
                    let mut ended = drive(&mut process, &cancel);
                    if let (Some(cloud), Ok(text)) = (cloud, &mut ended) {
                        cloud.hear(text, process.raw_len);
                    }
                    let mut raw_len = process.raw_len;
                    if let (Some(reader), Ok(text)) = (reader, &mut ended)
                        && !process.interrupted
                    {
                        reader.cut(text, raw_len, &cancel);
                        raw_len = raw_len.min(text.len());
                    }
                    let result = match ended {
                        Ok(_) if process.interrupted => ActResult::Stopped {
                            gone: true,
                            text: process.partial(),
                        },
                        Ok(text) if process.failed() => ActResult::Failed(text),
                        Ok(text) => match process.take_file() {
                            Some(bytes) => returned(path.as_deref().unwrap_or_default(), bytes),
                            None => ActResult::Completed(text),
                        },
                        Err(_) => ActResult::Stopped {
                            gone: false,
                            text: process.partial(),
                        },
                    };
                    let _ = tx.send((result, raw_len));
                    // The receipt remains live on unconfirmed cleanup. Report
                    // immediately, then reap on this thread whenever it exits.
                    let _ = process.child.wait();
                })
                .map_err(|e| e.to_string())?;
            Ok(Box::new(Waiting {
                expected,
                gate,
                handle,
            }) as Box<dyn Pending>)
        })
    }

    fn reopen<'a>(&'a self, identity: &'a Identity) -> BoxFuture<'a, Reopened> {
        Box::pin(async move {
            let id = identity.clone();
            let (tx, rx) = oneshot::channel();
            let _ = std::thread::Builder::new().spawn(move || {
                let _ = tx.send(tree::inspect(id.pid, id.start_time, &marker(&id)));
            });
            match rx.await {
                Ok(Ok(false)) => Reopened::Gone,
                Ok(Ok(true)) => Reopened::Alive(Box::new(Handle {
                    identity: identity.clone(),
                    cancel: Arc::default(),
                    done: None,
                    gone: false,
                    output: None,
                    background: false,
                })),
                _ => Reopened::CannotTell,
            }
        })
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    /// On macOS, a leaderless session with no visible environment can
    /// yield likely survivors. The SID, start times and effective UID are
    /// checked, but continuity with the recorded launch is not proven.
    /// Never use this list as authority to signal or reopen a process.
    fn survivors<'a>(
        &'a self,
        identity: &'a Identity,
    ) -> BoxFuture<'a, psys_session_journal::tools::Survivors> {
        Box::pin(async move {
            let id = identity.clone();
            let (tx, rx) = oneshot::channel();
            std::thread::Builder::new()
                .spawn(move || {
                    let _ = tx.send(tree::survivors(id.pid, id.start_time, &marker(&id)));
                })
                .ok()?;
            rx.await.ok()?.ok()
        })
    }

    fn check<'a>(&'a self, _: Gone<'a>) -> BoxFuture<'a, Effect> {
        // A file's current contents cannot prove which launch changed it.
        // No external receipt exists for arbitrary shell side effects.
        Box::pin(async { Effect::Unknown })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stop_after_a_queued_result_keeps_only_the_captured_data() {
        let (tx, rx) = oneshot::channel();
        let text = "日 violet\nstatus".to_owned();
        let raw_len = "日 violet".len();
        tx.send((ActResult::Failed(text), raw_len)).unwrap();
        let handle = Box::new(Handle {
            identity: Identity {
                pid: 0,
                start_time: 0,
                launch_id: [0; 16],
            },
            cancel: Arc::default(),
            done: Some(rx),
            gone: false,
            output: None,
            background: false,
        });
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        assert_eq!(
            handle.stop().as_mut().poll(&mut cx),
            std::task::Poll::Ready(Stopped {
                gone: true,
                text: "日 violet".into()
            })
        );
    }
}
