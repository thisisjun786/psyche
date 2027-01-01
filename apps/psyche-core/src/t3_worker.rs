// SPDX-License-Identifier: AGPL-3.0-only
#![doc = include_str!("../T3-WORKER.md")]

mod code;
pub mod command;

pub use code::entry;

use psys_outlets::{
    BoxFuture,
    model::{Answering, Model},
    store::StoreError,
    worker::{Progress, Protocol},
};
use psys_permission::{Gate, Rules};
use psys_runtime::{
    Error, EventKind, How as Open, Icarus, Live, Parts, Stopped, delegate_tool, external,
};
use psys_session_journal::Sessions;
use psys_types::{
    Block, Call, Cancel, ChildGrant, Delivery, Format, How, Json, Kind, Lane, Limits, ModelError,
    Opening, Piece, Request, SessionKey, Stop, Tool, Wire,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
    time::Duration,
};
use tokio::sync::mpsc;

const TOOL: &str = "t3_task";
const REPORT: &str = "review.md";
const PATCH: &str = "change.diff";
const MAX_FRAME: usize = 4096;
/// For a worker in the sandbox.
const TIMEOUT: Duration = Duration::from_secs(120);
/// Only the person ends a T3 Code that still works. The core needs a number.
const UNLIMITED: Duration = Duration::from_secs(10 * 365 * 24 * 3600);

fn apart(project: &Path, state: &Path) -> io::Result<()> {
    if !project.is_dir()
        || !state.is_dir()
        || state.metadata()?.mode() & 0o077 != 0
        || state.starts_with(project)
        || project.starts_with(state)
    {
        return Err(io::Error::other("unsafe T3 installation"));
    }
    Ok(())
}

/// Trusted installation. The host must control these paths and their ancestors.
pub struct T3Worker {
    project: String,
    supervisor: PathBuf,
    program: PathBuf,
    state: PathBuf,
    output: &'static str,
    /// The arguments of a worker without the sandbox.
    open: Option<Vec<String>>,
}

/// An installed T3 Code and how it should work.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Code {
    /// Its command, `t3`.
    pub program: PathBuf,
    /// Options of `t3 thread start`, such as the provider and the model.
    pub options: Vec<String>,
}

fn utf8(path: PathBuf) -> io::Result<String> {
    path.into_os_string()
        .into_string()
        .map_err(|_| io::Error::other("a path is not UTF-8"))
}

impl T3Worker {
    /// A T3 Code of this computer. `psyche` is an executable that calls [`entry`] and
    /// `supervisor_entry` first. T3 Code works on a copy of the project, as the user who
    /// runs this and with the sign-ins of that user.
    ///
    /// # Errors
    /// A path is missing, or the state folder is open to others or overlaps the project.
    pub fn code(project: &Path, psyche: &Path, code: Code, state: &Path) -> io::Result<Self> {
        let project = project.canonicalize()?;
        let psyche = psyche.canonicalize()?;
        let state = state.canonicalize()?;
        apart(&project, &state)?;
        let project = utf8(project)?;
        let mut args = vec![code::ENTRY.into(), utf8(code.program)?, project.clone()];
        args.extend(code.options);
        Ok(Self {
            project,
            supervisor: psyche.clone(),
            program: psyche,
            state,
            output: REPORT,
            open: Some(args),
        })
    }

    pub fn new(
        project: &Path,
        supervisor: &Path,
        program: &Path,
        state: &Path,
    ) -> io::Result<Self> {
        let project = project.canonicalize()?;
        let supervisor = supervisor.canonicalize()?;
        let program = program.canonicalize()?;
        let state = state.canonicalize()?;
        for executable in [&supervisor, &program] {
            let file = executable.metadata()?;
            if !file.is_file()
                || file.mode() & 0o111 == 0
                || file.mode() & 0o022 != 0
                || file.nlink() != 1
                || executable.starts_with(&project)
                || executable.starts_with(&state)
            {
                return Err(io::Error::other("unsafe T3 executable"));
            }
        }
        apart(&project, &state)?;
        Ok(Self {
            project: utf8(project)?,
            supervisor,
            program,
            state,
            output: REPORT,
            open: None,
        })
    }

    /// Request a proposed change instead of a report. Applying it is a separate act.
    #[must_use]
    pub fn for_patch(mut self) -> Self {
        self.output = PATCH;
        self
    }

    /// Supply only shareable task text. Permission is checked again at release.
    pub async fn dispatch(
        &self,
        key: SessionKey,
        task: &str,
        permitted: impl Fn(&SessionKey, &str) -> bool + Send + Sync + 'static,
    ) -> Result<(Job, mpsc::Receiver<Progress>), Error> {
        if task.len() > MAX_FRAME || task.trim().is_empty() {
            return Err(Error::Invalid("invalid T3 task"));
        }
        self.open(key, task, Open::Create, permitted).await
    }

    /// Reconcile a prior dispatch without issuing a new grant or new work.
    pub async fn recover(&self, key: SessionKey) -> Result<Outcome, Error> {
        let (job, _) = self.open(key, "", Open::Resume, |_, _| false).await?;
        job.confirm_stop().await?;
        job.live.close().await?;
        job.tidy();
        job.result().await
    }

    fn limit(&self) -> Duration {
        match self.open {
            None => TIMEOUT,
            Some(_) => UNLIMITED,
        }
    }

    async fn open(
        &self,
        key: SessionKey,
        task: &str,
        how: Open,
        permitted: impl Fn(&SessionKey, &str) -> bool + Send + Sync + 'static,
    ) -> Result<(Job, mpsc::Receiver<Progress>), Error> {
        let params = json!({"task":task,"outputs":[self.output]});
        // Mirror the Icarus JSON-RPC envelope before reserving a journal.
        // Launch IDs always have 32 hex digits. Leave one byte for LF.
        let frame =
            json!({"jsonrpc":"2.0","method":"session/prompt","id":"0".repeat(32),"params":params});
        if frame.to_string().len() >= MAX_FRAME {
            return Err(Error::Invalid("encoded T3 request exceeds 4096 bytes"));
        }
        let plan = Arc::new(Plan {
            delegate: json!({"name":"t3","task":task,"tools":[TOOL]}).to_string(),
            work: params.to_string(),
        });
        let child = Arc::new(OnceLock::new());
        let gate = Gate::new(Box::new(Scope {
            parent: key.clone(),
            child: child.clone(),
            plan: plan.clone(),
            task: task.into(),
            permitted,
        }));
        let sessions = Sessions::at(self.state.join("sessions"));
        let parent = key.clone();
        let mut parts = Parts::new(plan, gate, move |session| {
            let first = session == &parent || child.set(session.clone()).is_ok();
            if !first && child.get() != Some(session) {
                return Err(StoreError::Unsure("unexpected T3 child".into()));
            }
            // An unconfirmed stop can reopen the same child to recheck exit.
            if how == Open::Create && first {
                sessions.create(session)
            } else {
                sessions.resume(session)
            }
            .map_err(|_| StoreError::Unsure("cannot open T3 journal".into()))
        });
        let (send, progress) = mpsc::channel(8);
        let (tool, supervisor) = (TOOL.to_owned(), self.supervisor.clone());
        let (program, state) = (self.program.clone(), self.state.clone());
        let (to, rpc) = (&mut parts, Protocol::JsonRpc);
        match self.open.clone() {
            None => external::install(to, tool, supervisor, program, state, rpc, send),
            Some(args) => {
                let program = (program, args);
                external::install_open(to, tool, supervisor, program, state, rpc, send);
            }
        }
        let limit = self.limit();
        let work = Tool {
            name: TOOL.into(),
            about: "Request a T3 Code artifact.".into(),
            schema: Json(
                json!({
                    "type":"object", "additionalProperties":false, "required":["task","outputs"],
                    "properties":{"task":{"type":"string"},"outputs":{"const":[self.output]}}
                })
                .to_string(),
            ),
        };
        let tools = vec![delegate_tool(), work];
        let opening = Opening {
            affinity: key.clone(),
            format: Format::Messages,
            model: "t3-dispatch".into(),
            effort: "none".into(),
            thinking: None,
            max_output: 4096,
            lane: Lane("t3".into()),
            fixed: String::new(),
            tail: String::new(),
            shape: None,
            parent: None,
            grant: ChildGrant {
                folder: self.project.clone(),
                tools: tools.iter().map(|t| t.name.clone()).collect(),
                limits: Limits {
                    turns: 3,
                    retries: 0,
                    deaths: 1,
                    all_deaths: 1,
                    ms: limit.as_millis() as u64,
                },
            },
            tools,
        };
        let first = (how == Open::Create)
            .then(|| ("Request a T3 Code artifact.".into(), Delivery::Immediate));
        let live = Icarus::new(parts).open(key, opening, how, first).await?;
        Ok((
            Job {
                live,
                output: self.output,
                limit,
                state: self.open.is_some().then(|| self.state.clone()),
            },
            progress,
        ))
    }
}

struct Scope<F> {
    parent: SessionKey,
    child: Arc<OnceLock<SessionKey>>,
    plan: Arc<Plan>,
    task: String,
    permitted: F,
}

impl<F: Fn(&SessionKey, &str) -> bool + Send + Sync> Rules for Scope<F> {
    fn may(&self, who: &SessionKey, call: &Call, _: bool) -> Option<bool> {
        // Icarus checks the outward action against both parent and child.
        let exact = match (call.act.kind, call.tool.as_str()) {
            (Kind::Child, "delegate") => who == &self.parent && call.args == self.plan.delegate,
            (Kind::Outward, TOOL) => {
                (who == &self.parent || self.child.get() == Some(who))
                    && call.args == self.plan.work
            }
            _ => false,
        };
        Some(
            exact
                && call.act.id == 0
                && call.act.rev == 0
                && (self.permitted)(&self.parent, &self.task),
        )
    }
}

// A deterministic local caller. Only the first turn in either session can
// propose a call. Neither prompts nor worker text select tools or arguments.
struct Plan {
    delegate: String,
    work: String,
}

impl Model for Plan {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        psys_outlets::wire::wire(request, Format::Messages, "local")
    }

    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async move {
            let pieces = if wire.ends.len() == 1 {
                let request: Value = serde_json::from_slice(&wire.bytes)
                    .map_err(|_| ModelError::Fatal("invalid T3 request".into()))?;
                let (tool, args) = if request["tools"]
                    .as_array()
                    .is_some_and(|tools| tools.iter().any(|t| t["name"] == "delegate"))
                {
                    ("delegate", &self.delegate)
                } else {
                    (TOOL, &self.work)
                };
                [
                    Piece::Block(Block::Call {
                        item_id: None,
                        id: TOOL.into(),
                        tool: tool.into(),
                        args: Json(args.clone()),
                    }),
                    Piece::End(Stop::Calls),
                ]
            } else {
                [Piece::Text("Task settled.".into()), Piece::End(Stop::Done)]
            };
            Ok(Box::new(Reply(pieces.into_iter())) as Box<dyn Answering>)
        })
    }
}

struct Reply(std::array::IntoIter<Piece, 2>);
impl Answering for Reply {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        Box::pin(async { self.0.next().map(Ok) })
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Verified {
        id: String,
        path: String,
        text: String,
    },
    Refused,
    Unknown,
}

pub struct Job {
    live: Live,
    output: &'static str,
    limit: Duration,
    /// Where an open worker left its copy of the project.
    state: Option<PathBuf>,
}

impl Job {
    /// Only Stopped::Stopped confirms termination. Retry the stop on StillRunning.
    pub async fn cancel(&self) -> Result<Stopped, Error> {
        self.live.stop().await
    }

    async fn confirm_stop(&self) -> Result<(), Error> {
        match self.cancel().await? {
            Stopped::Stopped => Ok(()),
            Stopped::StillRunning(_) => Err(Error::Failure("T3 termination unconfirmed".into())),
        }
    }

    pub async fn finish(&self) -> Result<Outcome, Error> {
        let result = match tokio::time::timeout(self.limit, self.result()).await {
            Ok(result) => result?,
            Err(_) => {
                self.confirm_stop().await?;
                Outcome::Unknown
            }
        };
        self.live.close().await?;
        self.tidy();
        Ok(result)
    }

    /// Remove the copy of the project and the data of its T3 Code after the proof that
    /// nothing uses them any more. The next recovery tries again what fails here.
    fn tidy(&self) {
        let launches = self.state.as_ref().and_then(|state| state.read_dir().ok());
        for launch in launches.into_iter().flatten().flatten() {
            let launch = launch.path();
            if launch.join("gone").is_file() {
                for passing in code::PASSING {
                    let _ = std::fs::remove_dir_all(launch.join("work").join(passing));
                }
            }
        }
    }

    async fn result(&self) -> Result<Outcome, Error> {
        let mut events = self.live.events_after(0);
        let mut output = String::new();
        let mut outcome = Outcome::Unknown;
        while let Some(event) = events.recv().await {
            match event.kind {
                EventKind::ToolOutput { call_id, text } if call_id == TOOL => output = text,
                EventKind::ToolEnded { call_id, how } if call_id == TOOL => {
                    outcome = match how {
                        How::Done => verified(&output, self.output).unwrap_or(Outcome::Unknown),
                        How::Failed | How::Blocked => Outcome::Refused,
                        _ => Outcome::Unknown,
                    };
                }
                EventKind::Failure(reason) => return Err(Error::Failure(reason)),
                EventKind::Ended { .. } => return Ok(outcome),
                _ => {}
            }
        }
        Ok(Outcome::Unknown)
    }
}

// Read only the durable child settlement, never the model's answer or a staged path.
fn verified(output: &str, expected: &str) -> Option<Outcome> {
    let receipt: Value = serde_json::from_str(output).ok()?;
    let [file] = receipt["artifacts"].as_array()?.as_slice() else {
        return None;
    };
    if file["path"] != expected {
        return None;
    }
    let text = file["text"].as_str()?;
    Some(Outcome::Verified {
        id: receipt["id"].as_str()?.into(),
        path: expected.into(),
        text: text.into(),
    })
}
