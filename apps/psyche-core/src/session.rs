// SPDX-License-Identifier: AGPL-3.0-only
//! Program-side event pump. Only the runtime adapter can commit or execute.
use crate::cli::Exit;
use crate::controller::Controller;
use crate::lines;
use crate::protocol::{self, Event, Outcome, QuestionReason, Request};
use std::collections::{HashSet, VecDeque};
use std::io::{self, BufRead, Write};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError};

pub enum Input {
    Signal(Exit),
    Command(Request),
    Line(String),
    Live(Box<Event>),
    /// Tell the sender once this was written out to the person.
    Shown(Box<Event>, tokio::sync::oneshot::Sender<()>),
    Rejected(Box<Event>),
    /// Start the turn that keeps a promise, unless the agent works already.
    Due(crate::pieria::turns::Due),
    Eof,
    Disconnected,
}

impl Input {
    pub fn live(event: Event) -> Self {
        Self::Live(Box::new(event))
    }
}

/// Stops a run while an earlier request is still being worked on. Without a
/// name it stops whichever run is active.
pub type Halt = std::sync::Arc<dyn Fn(Option<&str>) + Send + Sync>;

/// The run that this input stops, if it is a stop.
fn stops(input: &Input) -> Option<Option<String>> {
    match input {
        Input::Command(Request::Stop { run, .. }) => Some(Some(run.clone())),
        Input::Line(line) if line.trim() == "/stop" => Some(None),
        _ => None,
    }
}

/// Queue a stop behind the earlier input and also say at once that it is there.
/// Queued first, it is answered before the end of the run that it causes.
fn hand(input: Input, tx: &SyncSender<Input>, halt: Option<&Halt>) -> bool {
    let Some((run, halt)) = stops(&input).zip(halt) else {
        return tx.send(input).is_ok();
    };
    match tx.try_send(input) {
        Ok(()) => {
            halt(run.as_deref());
            true
        }
        // The one who empties the queue may be what has to stop.
        Err(TrySendError::Full(input)) => {
            halt(run.as_deref());
            tx.send(input).is_ok()
        }
        Err(TrySendError::Disconnected(_)) => false,
    }
}

/// One producer reads the caller. The runtime sends events independently.
pub fn read_commands(
    mut reader: impl BufRead,
    rpc: bool,
    tx: SyncSender<Input>,
    halt: Option<Halt>,
) {
    loop {
        let item = if rpc {
            match protocol::receive(&mut reader) {
                Ok(Some(Ok(request))) => Input::Command(request),
                Ok(Some(Err(error))) => Input::Rejected(error),
                Ok(None) => Input::Eof,
                Err(_) => Input::Disconnected,
            }
        } else {
            let mut text = String::new();
            match reader.read_line(&mut text) {
                Ok(0) => Input::Eof,
                Ok(_) => Input::Line(text),
                Err(_) => Input::Disconnected,
            }
        };
        let last = matches!(item, Input::Eof | Input::Disconnected);
        if !hand(item, &tx, halt.as_ref()) || last {
            break;
        }
    }
}

#[derive(PartialEq, Eq)]
pub enum Mode {
    Chat,
    Rpc,
    Run { jsonl: bool, allow: Vec<String> },
}

impl Mode {
    pub(crate) fn emit(
        &self,
        event: &Event,
        out: &mut impl Write,
        err: &mut impl Write,
    ) -> io::Result<()> {
        match self {
            Mode::Rpc | Mode::Run { jsonl: true, .. } => event.send(out),
            Mode::Chat => lines::display(event, out),
            Mode::Run { jsonl: false, .. } => match event {
                Event::Forgotten { .. } | Event::ForgetQuestion { .. } => {
                    lines::display(event, out)
                }
                Event::Done { answer, .. } => {
                    lines::write_answer(out, answer)?;
                    writeln!(out)?;
                    out.flush()
                }
                Event::Ready { .. }
                | Event::Error { .. }
                | Event::Stopped { .. }
                | Event::Advice { .. }
                | Event::PrivacyNotice { .. } => lines::display(event, err),
                _ => Ok(()),
            },
        }
    }
}

/// Shows one event of a chat. A streamed answer ends without a line break, and
/// whatever follows it has to start on a line of its own. `open` says whether
/// the last line still waits for its end.
fn chat(event: &Event, open: &mut bool, out: &mut impl Write) -> io::Result<()> {
    let mut shown = Vec::new();
    lines::display(event, &mut shown)?;
    let Some(last) = shown.last().copied() else {
        return Ok(());
    };
    if *open && !matches!(event, Event::Text { .. }) && shown[0] != b'\n' {
        writeln!(out)?;
    }
    out.write_all(&shown)?;
    *open = last != b'\n';
    out.flush()
}

fn reject(id: Option<u64>, reason: &'static str) -> Event {
    Event::Error {
        id,
        run: None,
        code: "invalid".into(),
        cause: reason.into(),
    }
}

/// `send` returns immediate responses only. Later work arrives via `events`.
/// On return the owner must park the live handle, including on a broken pipe.
pub fn drive(
    mode: Mode,
    opened_at: u64,
    events: Receiver<Input>,
    mut send: impl FnMut(Request) -> io::Result<Vec<Event>>,
    out: &mut impl Write,
    err: &mut impl Write,
) -> io::Result<Exit> {
    drive_with_diagnostics(
        mode,
        opened_at,
        events,
        |request, _| send(request),
        out,
        err,
    )
}

pub(crate) fn drive_with_diagnostics<W: Write>(
    mode: Mode,
    opened_at: u64,
    events: Receiver<Input>,
    mut send: impl FnMut(Request, &mut W) -> io::Result<Vec<Event>>,
    out: &mut impl Write,
    err: &mut W,
) -> io::Result<Exit> {
    let mut state = Controller::default();
    let once = matches!(mode, Mode::Run { .. });
    let mut ids = HashSet::new();
    // The dispatcher has already assigned ID 1 to the one-shot prompt.
    let mut line_id = u64::from(once);
    let mut eof = false;
    let mut open = false;
    // The person asked to leave while a run was still ending.
    let mut leaving = false;
    let mut exit = Exit::Success;
    let mut refused = HashSet::new();
    let mut started = None;
    let mut answered = HashSet::new();
    let mut unknown = HashSet::new();
    for input in events {
        let mut replay = false;
        let mut shown = None;
        let responses = match input {
            Input::Signal(exit) => return Ok(exit),
            Input::Eof => {
                eof = true;
                vec![]
            }
            Input::Disconnected => return Err(io::ErrorKind::BrokenPipe.into()),
            Input::Line(line) if mode == Mode::Chat && line.trim() == "/help" => {
                if std::mem::take(&mut open) {
                    writeln!(out)?;
                }
                write!(out, "{}", lines::HELP)?;
                out.flush()?;
                continue;
            }
            // An answer is on the screen before its run has ended. Refusing to
            // leave in between would wait for a line that nobody types again.
            Input::Line(line)
                if mode == Mode::Chat
                    && state.active().is_some()
                    && !state.waiting()
                    && matches!(lines::command(&line, 1, None), Ok(Request::Close { .. })) =>
            {
                leaving = true;
                if std::mem::take(&mut open) {
                    writeln!(out)?;
                }
                writeln!(out, "Leaving when this work ends. /stop ends it now.")?;
                out.flush()?;
                continue;
            }
            Input::Live(event) | Input::Rejected(event) => vec![*event],
            Input::Shown(event, done) => {
                shown = Some(done);
                vec![*event]
            }
            // Dropped, it says that nobody here takes a turn.
            Input::Due(_) if once => continue,
            Input::Due(due) if state.active().is_some() => {
                due.busy();
                continue;
            }
            Input::Due(due) => send(due.into(), err)?,
            command => {
                let request = match command {
                    Input::Command(request) => Ok(request),
                    Input::Line(line) => {
                        line_id += 1;
                        while ids.contains(&line_id) {
                            line_id += 1;
                        }
                        match line.trim() {
                            "/yes" => state.decision(line_id, true),
                            "/no" => state.decision(line_id, false),
                            _ => lines::command(&line, line_id, state.active()),
                        }
                    }
                    _ => unreachable!(),
                };
                match request.map(|request| state.joined(request)) {
                    Err(reason) => vec![reject(None, reason)],
                    Ok(request) if !ids.insert(request.id()) => {
                        vec![reject(Some(request.id()), "Duplicate request ID.")]
                    }
                    Ok(request) => match state.check(&request) {
                        Err(reason) => vec![reject(Some(request.id()), reason)],
                        Ok(()) => {
                            replay = matches!(request, Request::Replay { .. });
                            send(request, err)?
                        }
                    },
                }
            }
        };
        let mut queue = VecDeque::from(responses);
        loop {
            let Some(event) = queue.pop_front() else {
                if !leaving || state.active().is_some() {
                    break;
                }
                leaving = false;
                line_id += 1;
                while !ids.insert(line_id) {
                    line_id += 1;
                }
                queue.extend(send(Request::Close { id: line_id }, err)?);
                continue;
            };
            match mode {
                Mode::Chat => chat(&event, &mut open, out)?,
                _ => mode.emit(&event, out, err)?,
            }
            if let Some(done) = shown.take() {
                // The sender may have ended meanwhile.
                let _ = done.send(());
            }
            if replay {
                continue;
            }
            state.observe(&event);
            if let Mode::Run { allow, .. } = &mode {
                let denied = match &event {
                    Event::Accepted { run, .. } => {
                        started = Some(run.clone());
                        None
                    }
                    Event::Permission {
                        run,
                        act,
                        revision,
                        permission,
                        proposed,
                        reason,
                        tool,
                        arguments,
                        ..
                    } => {
                        if !answered.insert((run.clone(), *act, *revision, permission.clone())) {
                            continue;
                        }
                        // A revision does not change the original proposal sequence.
                        let uncertain = *reason != QuestionReason::Permission;
                        let granted = !uncertain
                            && *proposed > opened_at
                            && started.as_ref() == Some(run)
                            // A one-time command has nobody to ask about a sign-in or an
                            // agreement.
                            && tool != psys_kit::provider_auth::TOOL
                            && !psys_kit::hands::agreement(tool, arguments)
                            && allow.iter().any(|name| {
                                name == "all"
                                    || name == tool
                                    || *name == psys_kit::external::named(tool, arguments)
                            });
                        line_id += 1;
                        while !ids.insert(line_id) {
                            line_id += 1;
                        }
                        queue.extend(send(
                            Request::Decision {
                                id: line_id,
                                run: run.clone(),
                                act: *act,
                                revision: *revision,
                                permission: permission.clone(),
                                allow: granted,
                                refusal_reason: None,
                            },
                            err,
                        )?);
                        if uncertain && unknown.insert(tool.clone()) {
                            writeln!(err, "Unknown outcome for tool: {}", tool.escape_debug())?;
                        }
                        (!uncertain && !granted).then_some(tool)
                    }
                    Event::ToolEnded {
                        tool,
                        outcome: Outcome::Blocked,
                        ..
                    } => Some(tool),
                    Event::ToolEnded {
                        tool,
                        outcome: Outcome::Unknown,
                        ..
                    } => {
                        if unknown.insert(tool.clone()) {
                            writeln!(err, "Unknown outcome for tool: {}", tool.escape_debug())?;
                        }
                        None
                    }
                    _ => None,
                };
                if let Some(tool) = denied
                    && refused.insert(tool.clone())
                {
                    writeln!(err, "Refused tool: {}", tool.escape_debug())?;
                }
            }
            let completed = if !unknown.is_empty() {
                Exit::Unknown
            } else if !refused.is_empty() {
                Exit::Refused
            } else {
                Exit::Success
            };
            match event {
                Event::Forgotten { .. } if once => return Ok(completed),
                Event::ForgetQuestion { .. } if once => return Ok(Exit::NeedsAnswer),
                Event::Closed { .. } => return Ok(completed),
                Event::Error {
                    ref run, ref code, ..
                } if once || run.is_some() || code == "module_unavailable" => {
                    exit = Exit::Failed;
                    if once || code == "module_unavailable" {
                        if matches!(mode, Mode::Run { jsonl: true, .. }) {
                            lines::display(&event, err)?;
                        }
                        return Ok(exit);
                    }
                }
                Event::Done { .. } => {
                    exit = Exit::Success;
                    if once {
                        return Ok(completed);
                    }
                }
                Event::Stopped { .. } => {
                    exit = Exit::Stopped;
                    if once {
                        return Ok(exit);
                    }
                }
                _ => {}
            }
        }
        if eof && !once && state.waiting() {
            return Ok(Exit::NeedsAnswer);
        }
        if eof && state.active().is_none() {
            return Ok(exit);
        }
    }
    Err(io::ErrorKind::UnexpectedEof.into())
}
