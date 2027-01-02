// SPDX-License-Identifier: AGPL-3.0-only
//! Dispatch CLI operations without giving read-only commands a live runtime.
use crate::cli::{self, Command, Exit, Options};
use crate::guides::{self, Snapshot};
use crate::listing::{self, Row};
use crate::protocol::{Event, Request};
use crate::session::{self, Input, Mode};
use crate::{config, input};
use psys_outlets::{media::Attachment, store::StoreError};
use std::borrow::Cow;
use std::io::{self, BufRead, Write};
use std::path::Path;
use std::sync::mpsc::{self, SyncSender};

/// The program adapter projects only public messages from the live handle.
pub trait Connection {
    /// Last journal sequence before the opening recorded any incoming words.
    fn opened_at(&self) -> u64;
    fn send(&mut self, request: Request) -> io::Result<Vec<Event>>;
    /// A way to stop a run from another thread while [`send`](Self::send)
    /// still works on an earlier request.
    fn halt(&self) -> Option<session::Halt> {
        None
    }
    /// Record the suffix and its source snapshot before the next user message.
    fn add_note(&mut self, note: String, guides: &Snapshot) -> io::Result<()>;
    fn close(self) -> io::Result<()>;
}

#[derive(Debug)]
pub struct Failure(pub Exit, pub String);

impl Failure {
    pub fn new(exit: Exit, cause: impl Into<String>) -> Self {
        Self(exit, cause.into())
    }
}

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        // The live driver returns its terminal error through Connection::close.
        // Only expose these fixed diagnostics, never arbitrary I/O details.
        use psys_runtime::Error;
        let inner = error.get_ref().and_then(|e| e.downcast_ref::<Error>());
        let cause = match inner {
            Some(Error::Unavailable(part)) => part.cause(),
            Some(Error::Store(error)) => lost_journal(error),
            _ => "I/O failed".into(),
        };
        Self::new(Exit::Failed, cause)
    }
}

/// Why the conversation could not be saved. The module that noticed first may
/// have said less, or nothing.
fn lost_journal(error: &StoreError) -> Cow<'static, str> {
    if let Some(text) = psys_session_journal::FileStore::path_message(error) {
        return text.into();
    }
    match error {
        // The text of the operating system can name paths.
        StoreError::Unsure(_) if !psys_session_journal_pg::away(error) => {
            "The session store could not confirm the operation.".into()
        }
        _ => psys_runtime::Error::Store(error.clone()).to_string().into(),
    }
}

/// Only direct, standalone words that name a message can authorize offline withdrawal.
pub fn local_forget(parts: &[cli::Input]) -> Option<&str> {
    match parts {
        [cli::Input::Text(text)] if psys_kit::forget::parse(text).is_some() => Some(text),
        _ => None,
    }
}

pub enum Start {
    Either,
    Resume,
    /// Under the session lock, validate settings and record this text before
    /// revival. An unfinished run consumes it at the next safe boundary.
    Run(String),
}

/// Use the same resolved directory for the tools and the instruction tail.
/// Resuming a session keeps its recorded opening.
pub struct Folder {
    pub path: String,
    pub guides: Snapshot,
    pub instructions: psys_types::Instructions,
    /// Only this invocation's unattended permissions. Never written to an opening.
    pub child_allow: Vec<String>,
    /// Run tools as the host account, without confinement. Also per invocation.
    pub unconfined: bool,
    pub(crate) files: psys_kit::forget::Files,
    /// Documents, pictures and recordings of the first message.
    pub attachments: Vec<Attachment>,
}

impl Folder {
    pub fn at(cwd: &Path, guides: Snapshot, options: &Options) -> Result<Self, Failure> {
        let path = cwd
            .canonicalize()?
            .into_os_string()
            .into_string()
            .map_err(|_| Failure::new(Exit::Config, "working directory must be UTF-8"))?;
        let instructions = input::instructions(options, "", &path);
        Ok(Self {
            path,
            guides,
            instructions,
            child_allow: Vec::new(),
            unconfined: options.unconfined,
            files: Default::default(),
            attachments: Vec::new(),
        })
    }
}

/// The adapter owns all record access, including opening and resuming atomically.
pub trait Backend {
    type Live: Connection;
    fn list(&self, dir: &Path) -> Result<Vec<Row>, Failure>;
    fn receipts(&self, dir: &Path, session: &str) -> Result<Vec<listing::CacheReceipt>, Failure>;
    fn child_receipts(
        &self,
        _dir: &Path,
        _selected: Option<&str>,
    ) -> Result<Vec<listing::ChildUsage>, Failure> {
        Ok(Vec::new())
    }
    /// Backends without private workers have no additional usage.
    fn engine_receipts(
        &self,
        _dir: &Path,
    ) -> Result<psys_runtime::drive::receipts::Report, Failure> {
        Ok(Default::default())
    }
    /// Sends to embedding and scoring services, if the backend uses any.
    fn lane_receipts(
        &self,
        _dir: &Path,
    ) -> Result<psys_runtime::drive::receipts::LaneReport, Failure> {
        Ok(Default::default())
    }
    /// What shortening tool results spared, if the backend keeps account of it.
    fn saving_receipts(
        &self,
        _dir: &Path,
    ) -> Result<psys_runtime::drive::receipts::SavingReport, Failure> {
        Ok(Default::default())
    }
    fn fork(&self, dir: &Path, from: &str, to: &str) -> Result<(), Failure>;
    /// One-shot withdrawal must not restart pending work to resolve its target.
    /// `None` if the words are a message for the model after all.
    fn forget(
        &self,
        _dir: &Path,
        _name: Option<&str>,
        _text: &str,
    ) -> Result<Option<Event>, Failure> {
        Err(Failure::new(
            Exit::Session,
            "Local withdrawal is unavailable.",
        ))
    }
    /// Queue Ready, then Accepted (ID 1) for Run after settling survivors.
    fn open(
        &self,
        dir: &Path,
        options: Options,
        start: Start,
        folder: Folder,
        events: SyncSender<Input>,
    ) -> Result<Self::Live, Failure>;
}

fn scan_guides(cwd: &Path, err: &mut impl Write) -> io::Result<Snapshot> {
    let mut warnings = Vec::new();
    let result = guides::snapshot_with_warnings(cwd, |warning| warnings.push(warning));
    for warning in warnings {
        writeln!(err, "psyche: {}", warning.escape_debug())?;
    }
    result
}

pub fn execute(
    backend: &impl Backend,
    command: Command,
    cwd: &Path,
    mut stdin: impl BufRead + Send + 'static,
    out: &mut impl Write,
    err: &mut impl Write,
) -> Result<Exit, Failure> {
    let folder = |value: Option<std::path::PathBuf>| match value {
        Some(dir) => Ok(dir),
        None => config::home()
            .map(|dir| dir.join("sessions"))
            .map_err(|e| Failure::new(Exit::Config, e)),
    };
    let (mode, mut options, parts, resume_only) = match command {
        Command::T3(protocol) => return crate::t3::serve(protocol, cwd, stdin, out),
        Command::Help => {
            write!(out, "{}", cli::HELP)?;
            return Ok(Exit::Success);
        }
        Command::Version => {
            write!(out, "{}", cli::VERSION)?;
            return Ok(Exit::Success);
        }
        Command::Sessions { sessions, jsonl } => {
            let rows = backend.list(&folder(sessions)?)?;
            if jsonl {
                listing::sessions_jsonl(out, &rows)?;
            } else {
                listing::sessions(out, &rows)?;
            }
            return Ok(Exit::Success);
        }
        Command::Cache {
            sessions,
            session,
            jsonl,
        } => {
            let dir = folder(sessions)?;
            let all = session.is_empty();
            let children = backend.child_receipts(&dir, (!all).then_some(session.as_str()))?;
            let names = if all {
                let mut names: Vec<_> = backend.list(&dir)?.into_iter().map(|row| row.id).collect();
                names.sort_unstable();
                names
            } else {
                vec![session]
            };
            let mut summary = listing::Summary::default();
            if all && !jsonl {
                listing::table_header(out, true)?;
            }
            for name in names {
                let receipts = backend.receipts(&dir, &name)?;
                if jsonl {
                    listing::conversation(out, &name, &receipts)?;
                } else {
                    if !all {
                        listing::table_header(out, false)?;
                    }
                    for (_, receipt) in &receipts {
                        if all {
                            write!(out, "{}\t", name.escape_debug())?;
                        }
                        summary.row(out, receipt)?;
                    }
                }
            }
            if !jsonl {
                summary.write(out, "conversation")?;
            }
            listing::children(out, &children, jsonl, &mut summary)?;
            if all {
                let report = backend.engine_receipts(&dir)?;
                if report.damaged != 0 {
                    writeln!(
                        err,
                        "psyche: skipped {} damaged engine receipts",
                        report.damaged
                    )?;
                }
                listing::engines(out, &report.attempts, jsonl, &mut summary)?;
                let report = backend.lane_receipts(&dir)?;
                if report.damaged != 0 {
                    writeln!(
                        err,
                        "psyche: skipped {} damaged service receipts",
                        report.damaged
                    )?;
                }
                listing::lanes(out, &report.sends, jsonl)?;
                let report = backend.saving_receipts(&dir)?;
                if report.damaged != 0 {
                    writeln!(
                        err,
                        "psyche: skipped {} damaged saving receipts",
                        report.damaged
                    )?;
                }
                listing::savings(out, &report.savings, jsonl)?;
            }
            if !jsonl && !children.is_empty() {
                summary.write(out, "total")?;
            }
            out.flush()?;
            return Ok(Exit::Success);
        }
        Command::Fork {
            sessions,
            session,
            new_id,
        } => {
            if new_id.len() > 111 {
                return Err(Failure::new(Exit::Usage, "session name exceeds 111 bytes"));
            }
            let dir = folder(sessions)?;
            let rows = backend
                .list(&dir)
                .map_err(|Failure(_, cause)| Failure(Exit::Session, cause))?;
            let from = listing::resolve(&rows, Some(&session))
                .map_err(|e| Failure::new(Exit::Session, e))?;
            backend.fork(&dir, from, &new_id)?;
            writeln!(out, "{new_id}")?;
            return Ok(Exit::Success);
        }
        Command::Resume { sessions, selector } => {
            let dir = folder(sessions)?;
            let rows = backend.list(&dir)?;
            let id = listing::resolve(&rows, selector.as_deref())
                .map_err(|e| Failure::new(Exit::Session, e))?;
            let options = Options {
                session: Some(id.into()),
                sessions: Some(dir),
                ..Options::default()
            };
            (Mode::Chat, options, vec![], true)
        }
        Command::Chat { options, input } => (Mode::Chat, options, input, false),
        Command::Rpc { options } => (Mode::Rpc, options, vec![], false),
        Command::Run {
            options,
            input,
            jsonl,
            allow,
        } => (Mode::Run { jsonl, allow }, options, input, false),
    };
    let dir = folder(options.sessions.take())?;
    let (mut first, attachments) = match input::first_message(&parts, cwd, &mut stdin) {
        Ok(Some(first)) => (Some(first.text), first.files),
        Ok(None) => (None, Vec::new()),
        Err(error) => {
            writeln!(err, "psyche: {error}")?;
            return Err(Failure::new(Exit::Usage, "cannot read first message"));
        }
    };
    if matches!(mode, Mode::Run { .. })
        && let Some(text) = local_forget(&parts)
        && let Some(event) = backend.forget(&dir, options.session.as_deref(), text)?
    {
        mode.emit(&event, out, err)?;
        return Ok(match event {
            Event::Forgotten { .. } => Exit::Success,
            Event::ForgetQuestion { .. } => Exit::NeedsAnswer,
            _ => Exit::Failed,
        });
    }
    let mut guides = match scan_guides(cwd, err) {
        Ok(snapshot) => snapshot,
        Err(error) => {
            writeln!(err, "psyche: {error}")?;
            return Err(Failure::new(
                Exit::Config,
                "cannot read folder instructions",
            ));
        }
    };
    let (tx, rx) = mpsc::sync_channel(64);
    let start = if matches!(mode, Mode::Run { .. }) {
        Start::Run(
            first
                .take()
                .ok_or_else(|| Failure::new(Exit::Usage, "missing instruction"))?,
        )
    } else if resume_only {
        Start::Resume
    } else {
        Start::Either
    };
    let mut folder = Folder::at(cwd, guides.clone(), &options)?;
    folder.files = input::files(&parts);
    folder.attachments = attachments;
    if let Mode::Run { allow, .. } = &mode {
        folder.child_allow.clone_from(allow);
        folder.unconfined |= allow.iter().any(|name| name == "all");
    }
    let mut live = backend.open(&dir, options, start, folder, tx.clone())?;
    let drive = || -> Result<Exit, Failure> {
        if let Some(text) = first {
            tx.send(Input::Command(Request::Prompt {
                id: 1,
                text,
                files: Vec::new(),
                speaker: None,
            }))
            .map_err(|_| Failure::new(Exit::Session, "session disconnected"))?;
        }
        if !matches!(mode, Mode::Run { .. }) {
            let rpc = mode == Mode::Rpc;
            let halt = live.halt();
            std::thread::Builder::new()
                .name("input".into())
                .spawn(move || session::read_commands(stdin, rpc, tx, halt))?;
        }
        Ok(session::drive_with_diagnostics(
            mode,
            live.opened_at(),
            rx,
            |request, err| {
                // Words belong to the active run, where the runtime rejects
                // note edits. Compare the last recorded snapshot at idle.
                if matches!(request, Request::Prompt { .. } | Request::Due { .. }) {
                    match scan_guides(cwd, err) {
                        Ok(current) => {
                            if let Some(note) = guides::change_note(&guides, &current) {
                                live.add_note(note, &current)?;
                                guides = current;
                            }
                        }
                        Err(error) => {
                            writeln!(err, "psyche: keeping previous folder instructions: {error}")?
                        }
                    }
                }
                live.send(request)
            },
            out,
            err,
        )?)
    };
    let result = drive();
    if let Err(error) = live.close() {
        // The turn ended before the drain, and its answer is recorded. Work that
        // only runs beside it stays pending and does not turn the turn into a failure.
        if !matches!(result, Err(_) | Ok(Exit::Failed))
            && let Some(beside) = beside_the_turn(&error)
        {
            writeln!(
                err,
                "psyche: the answer is complete. Background work stopped because {beside}. It continues when Psyche opens again."
            )?;
            return result;
        }
        // The event loop already displayed a terminal module error. A
        // failure discovered only while draining still needs a diagnostic.
        if !matches!(result, Ok(Exit::Failed))
            || !matches!(
                error
                    .get_ref()
                    .and_then(|e| e.downcast_ref::<psys_runtime::Error>()),
                Some(psys_runtime::Error::Unavailable(_))
            )
        {
            return Err(error.into());
        }
    }
    result
}

/// A failure that can only come from an engine working beside the conversation,
/// once the turn is over. Losing the journal or the runtime is never one of them.
fn beside_the_turn(error: &io::Error) -> Option<String> {
    use psys_runtime::{Error, Module};
    match error.get_ref()?.downcast_ref::<Error>()? {
        Error::Unavailable(Module::Gateway) => Some("the model gateway is unavailable".into()),
        Error::Unavailable(Module::Engine(name)) => Some(format!("{name} is unavailable")),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lost_journal_is_named_without_the_details_of_the_system() {
        let shown = |cause| {
            let error = io::Error::other(psys_runtime::Error::Store(cause));
            Failure::from(error).1
        };
        let unsure = |why: &str| shown(StoreError::Unsure(why.into()));
        let away = unsure("session storage did not answer (connection)");
        assert!(away.contains("session storage did not answer"), "{away}");
        let moved = "Session file was deleted or moved. Saving stopped.";
        assert_eq!(unsure(moved), moved);
        let other = unsure("/srv/plum/journal: denied");
        assert!(other.contains("session store") && !other.contains("plum"));
        assert!(shown(StoreError::Damaged { seq: 7 }).contains("entry 7"));
        assert_eq!(Failure::from(io::Error::other("plum")).1, "I/O failed");
    }
}
