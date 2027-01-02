// SPDX-License-Identifier: AGPL-3.0-only
//! The live driver owns the writer. Only its public feed and visible history reach the pipe.
use crate::guides::Snapshot;
use crate::live::switch::{Switch, Via};
use crate::pieria::{persona::Behaving, questions, turns::Due};
use crate::program::{Connection, Failure};
use crate::protocol::{
    self, Event, Outcome, Request, Role, Speaker, Tally, VisibleMessage, WorkMode,
};
use crate::session::{Halt, Input};
use psys_kit::forget::user_source;
use psys_model::meter::{Meter, Totals};
use psys_outlets::budget::Task;
use psys_outlets::media::Attachment;
use psys_runtime::{Decision, Error, EventKind, Live, Module, RunHealth, Status, Stopped};
use psys_session_journal::{Entries, Sessions};
use psys_types::{
    At, Block, ChildStarted, Delivery, Entry, Item, MessageId, QuestionId, RunId, SessionKey,
};
use std::borrow::Cow;
use std::collections::HashMap;
use std::io;
use std::sync::mpsc::{SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use tokio::runtime::Runtime;
use tokio::task::JoinHandle;

fn module_cause(module: Module, health: &RunHealth) -> String {
    if module == Module::Gateway {
        return outage_text(health.gateway_diagnostic(), health.gateway_resumes());
    }
    module.cause().into()
}

/// Why the model did not answer, with the time it can again if that is known.
fn outage_text(reason: Option<&'static str>, resumes: Option<At>) -> String {
    let mut cause = Module::Gateway.cause().into_owned();
    if let Some(reason) = reason {
        cause = format!("{cause} {reason}");
        if let Some(time) = resumes.and_then(psys_session_journal::local_time) {
            cause = format!("{cause} First reset: {time}.");
        }
    }
    cause
}

/// The recall index to erase from after the seat confirms a withdrawal.
pub(crate) type Durable = (
    Arc<crate::recall::RecallIndex>,
    Arc<dyn psys_kit::seat::CoreSeat>,
);

/// A stop that the person asked for while the bridge still works on an earlier
/// request. The request itself keeps its place in the queue behind that one.
struct Halts {
    live: Live,
    /// The run that has to stop at once.
    raised: tokio::sync::watch::Sender<Option<String>>,
    /// The run whose stop has come through the queue. It needs no signal any more.
    handled: Mutex<Option<String>>,
}

impl Halts {
    /// `run` is absent where a person typed a stop without naming one.
    fn raise(&self, run: Option<&str>) {
        if let Some(now) = active(&self.live, u64::MAX)
            && run.is_none_or(|run| run == now)
        {
            self.raised.send_replace(Some(now));
        }
    }

    fn waits(&self, run: &str) -> bool {
        self.raised.borrow().as_deref() == Some(run)
            && self.handled.lock().expect("stopped run").as_deref() != Some(run)
    }

    fn handle(&self, run: &str) {
        *self.handled.lock().expect("stopped run") = Some(run.into());
    }

    /// Resolves once the work that goes on now has to stop.
    async fn raised(&self) {
        let mut raised = self.raised.subscribe();
        while !active(&self.live, u64::MAX).is_some_and(|run| self.waits(&run)) {
            // The sender lives as long as `self`.
            let _ = raised.changed().await;
        }
    }
}

/// Whether these words come from somebody other than the person the agent
/// belongs to, as a forwarded message does. They are there to be read and
/// change no rule, promise or setting.
fn relayed(speaker: Option<&Speaker>) -> bool {
    speaker.is_some_and(|by| !by.owner)
}

/// Owns the live writer and its event reader for one CLI invocation.
pub struct Bridge {
    meter: Arc<Meter>,
    forget: psys_kit::forget::Requests,
    /// Files of the command line that go with the first message of a chat.
    attachments: Mutex<Vec<Attachment>>,
    /// Withdrawals in progress, and the index if PostgreSQL holds engine records.
    requested: Option<(psys_kit::forget::Requested, Option<Durable>)>,
    pending_folder: Option<String>,
    exclusions: psys_kit::exclusions::Exclusions,
    background: psys_kit::background::Background,
    advisor: Arc<psys_kit::advisor::Advisor>,
    interrupted: Option<psys_types::Cancel>,
    halts: Arc<Halts>,
    live: Live,
    journal: Journal,
    pump: JoinHandle<()>,
    adaptation: Option<Arc<psys_behavior::habits::Habits>>,
    behaving: Option<Arc<Behaving>>,
    contacts: Option<Arc<crate::pieria::contacts::Contacts>>,
    questions: Option<Arc<questions::Questions>>,
    off: crate::pieria::Off,
    /// Absent where a client fixes the mode and tools itself.
    workflow: Option<crate::workflow::Workflow>,
    screens: crate::screens::Screens,
    windows: crate::windows::Windows,
    /// The connections of the conversation, and the note of the one in use.
    switch: Arc<Switch>,
    via: Via,
    events: SyncSender<Input>,
    tally: Arc<Mutex<Tally>>,
    watch: Arc<crate::debug::Watch>,
    /// Absent where nobody looks at a screen.
    titles: Option<crate::live::titles::Titles>,
    /// What goes on with the window closed.
    leaving: Option<crate::clotho::studio::Leaving>,
    spaces: crate::clotho::spaces::Spaces,
    /// Presents due reports and check-ins while the conversation is open.
    presenter: Option<JoinHandle<()>>,
    rt: Runtime,
}

/// What opening the session has already settled.
pub(crate) struct Opened {
    pub resumed: bool,
    pub first: bool,
    pub background: psys_kit::background::Background,
    pub advisor: Arc<psys_kit::advisor::Advisor>,
    pub noted: Arc<crate::live::noted::Noted>,
    pub pending_folder: Option<String>,
    pub meter: Arc<Meter>,
    pub exclusions: psys_kit::exclusions::Exclusions,
    /// The scope of an exclusion in the first message.
    pub notice: Option<String>,
    /// What the person should know before the first turn: that the folder stays in files,
    /// or the state of a withdrawal that an earlier process began.
    pub standing: Option<String>,
    pub adaptation: Option<Arc<psys_behavior::habits::Habits>>,
    pub behaving: Option<Arc<Behaving>>,
    pub contacts: Option<Arc<crate::pieria::contacts::Contacts>>,
    pub questions: Option<Arc<questions::Questions>>,
    pub off: crate::pieria::Off,
    pub workflow: Option<crate::workflow::Workflow>,
    pub screens: crate::screens::Screens,
    pub windows: crate::windows::Windows,
    pub switch: Arc<Switch>,
    pub via: Via,
    pub watch: Arc<crate::debug::Watch>,
    pub titles: Option<crate::live::titles::Titles>,
    pub leaving: Option<crate::clotho::studio::Leaving>,
    /// Every space of this conversation, once it is open.
    pub spaces: crate::clotho::spaces::Spaces,
}

#[derive(Clone)]
struct Journal {
    db: Sessions,
    key: SessionKey,
}

impl Journal {
    fn history(&self) -> Result<Vec<Item>, Error> {
        Ok(self.db.history(&self.key)?)
    }

    // Public history omits failed attempts. Only a fixed diagnostic from
    // the final attempt of this run may leave the trusted journal view.
    fn malformed_reason(&self, run: RunId, seq: u64) -> Option<&'static str> {
        let entries = self.db.current(&self.key).ok()?;
        let last = entries
            .items
            .iter()
            .rev()
            .filter(|i| i.run == run && i.seq < seq)
            .find(|i| match &i.event {
                Entry::Answer { .. } => true,
                Entry::Used(receipt) => !receipt.beside(),
                _ => false,
            })?;
        let Entry::Answer { answer, .. } = &last.event else {
            return None;
        };
        psys_model::recorded_diagnostic(answer.native_stop.as_deref()?)
    }

    /// Finished answers of a run that a later message followed, each with that
    /// message. Only a released run may ask.
    fn answered(&self, run: RunId) -> Result<Vec<(MessageId, String)>, Error> {
        let entries = self.db.entries(&self.key)?;
        let mut texts: HashMap<_, _> = self
            .history()?
            .into_iter()
            .filter(|item| item.run == run && !entries.withdrawn.contains(&item.seq))
            .filter(|item| matches!(item.event, Entry::Answer { .. }))
            .map(|item| (item.seq, item))
            .collect();
        let mut answered = Vec::new();
        let mut last = None;
        for item in entries.items.iter().filter(|item| item.run == run) {
            match item.event {
                Entry::Answer { .. } => {
                    last = texts.remove(&item.seq).and_then(visible).or(last);
                }
                Entry::Placed(id) => {
                    answered.extend(last.take().map(|m: VisibleMessage| (id, m.text)));
                }
                _ => (),
            }
        }
        Ok(answered)
    }

    /// The start of the child that served the `delegate` call of this event, and
    /// the conversation's model at the time. A later call of the run may reuse
    /// the ID for another child.
    fn child(&self, event: &psys_runtime::Event, call: &str) -> Option<(ChildStarted, String)> {
        let items = self.db.current(&self.key).ok()?.items;
        let (at, start) =
            items
                .iter()
                .enumerate()
                .rev()
                .find_map(|(at, item)| match &item.event {
                    Entry::ChildStarted(start)
                        if item.run == event.run
                            && Some(item.seq) <= event.seq
                            && start.call_id == call =>
                    {
                        Some((at, start.clone()))
                    }
                    _ => None,
                })?;
        Some((start, crate::live::recorded(&items[..at])?.model))
    }

    /// The model of a child that does not use the conversation's.
    fn child_model(&self, event: &psys_runtime::Event, call: &str) -> Option<String> {
        let (start, own) = self.child(event, call)?;
        let route = start.route?;
        (route.connection.is_some() || route.model != own).then_some(route.model)
    }

    /// The tool and arguments the model proposed.
    fn tool(&self, event: &psys_runtime::Event, call: &str) -> Result<(String, String), Error> {
        for item in self.history()?.into_iter().rev() {
            if item.run == event.run
                && Some(item.seq) < event.seq
                && let Entry::Answer { answer, .. } = item.event
            {
                for block in answer.blocks {
                    if let Block::Call { id, tool, args, .. } = block
                        && id == call
                    {
                        return Ok((tool, args.0));
                    }
                }
            }
        }
        Err(Error::Invalid("missing tool proposal"))
    }
}

/// The name of a worker and the start of its task, on one line each.
fn worker(tool: &str, arguments: &str) -> Option<(String, String)> {
    /// A screen shows one row of it. The whole task is in the journal.
    const SHOWN: usize = 160;
    if tool != "delegate" {
        return None;
    }
    let spec = psys_runtime::WorkerSpec::parse(arguments)?;
    let task = spec.task.split_whitespace().collect::<Vec<_>>().join(" ");
    let short = match task.char_indices().nth(SHOWN) {
        Some((end, _)) => format!("{}\u{2026}", &task[..end]),
        None => task,
    };
    Some((spec.name, short))
}

struct Projection {
    journal: Journal,
    questions: HashMap<(RunId, QuestionId), (u64, u64)>,
    /// Runs that read a message on the way.
    joined: std::collections::HashSet<RunId>,
    /// Why the model last could not answer or was asked no more, until that run ends, with
    /// the code of the error.
    outage: Option<(RunId, &'static str, String)>,
}

impl Projection {
    fn new(journal: Journal) -> Self {
        Self {
            journal,
            questions: HashMap::new(),
            joined: Default::default(),
            outage: None,
        }
    }

    /// The public events of one runtime event, in order.
    fn project(&mut self, event: psys_runtime::Event) -> Result<Vec<Event>, Error> {
        let run = event.run.0.to_string();
        let seq = event.seq.unwrap_or_default();
        match event.kind {
            EventKind::ToolStarted {
                ref call_id,
                ref call,
                ..
            } => {
                let child = worker(&call.tool, &call.args);
                let called = psys_kit::external::named(&call.tool, &call.args);
                let started = Event::ToolStarted {
                    called: (*called != *call.tool).then(|| called.clone().into_owned()),
                    seq,
                    run: run.clone(),
                    call: call_id.clone(),
                    about: psys_kit::glance::about(&call.tool, &call.args),
                    list: psys_kit::work_list::proposed(&call.tool, &call.args),
                    looks: call.act.kind == psys_types::Kind::Read
                        && crate::hands::classify(&call.tool) != psys_types::Kind::Read,
                    tool: call.tool.clone(),
                };
                let child = child.map(|(name, task)| Event::ChildStarted {
                    seq,
                    model: self.journal.child_model(&event, call_id),
                    run,
                    call: call_id.clone(),
                    name,
                    task,
                });
                Ok(std::iter::once(started).chain(child).collect())
            }
            EventKind::ToolEnded { ref call_id, how } => {
                let (tool, arguments) = self.journal.tool(&event, call_id)?;
                // A blocked call never had a worker.
                let child = worker(&tool, &arguments).filter(|_| how != Outcome::Blocked);
                let child = child.map(|(name, _)| Event::ChildEnded {
                    session: self
                        .journal
                        .child(&event, call_id)
                        .map(|(start, _)| start.child.name),
                    seq,
                    run: run.clone(),
                    call: call_id.clone(),
                    name,
                    outcome: how,
                });
                let ended = Event::ToolEnded {
                    seq,
                    run,
                    tool,
                    call: call_id.clone(),
                    outcome: how,
                };
                Ok(child.into_iter().chain([ended]).collect())
            }
            EventKind::Placed { .. } => {
                self.joined.insert(event.run);
                Ok(self.single(event)?.into_iter().collect())
            }
            // The feed shows the last answer only. The others are safe to show now.
            EventKind::Ended { ref why, .. }
                if why.as_str() == "Answer" && self.joined.remove(&event.run) =>
            {
                let mut events: Vec<_> = self
                    .journal
                    .answered(event.run)?
                    .into_iter()
                    .map(|(before, text)| Event::Answered {
                        run: run.clone(),
                        before: before.0.to_string(),
                        text,
                    })
                    .collect();
                events.extend(self.single(event)?);
                Ok(events)
            }
            _ => Ok(self.single(event)?.into_iter().collect()),
        }
    }

    fn single(&mut self, event: psys_runtime::Event) -> Result<Option<Event>, Error> {
        let outage = match &event.kind {
            EventKind::Ended { .. } => self.outage.take().filter(|(run, ..)| *run == event.run),
            _ => None,
        };
        let run = event.run.0.to_string();
        let seq = event.seq.unwrap_or_default();
        Ok(Some(match event.kind {
            EventKind::Text(text) => Event::Text { run, text },
            EventKind::Progress { text } => Event::Progress { seq, run, text },
            EventKind::Placed { id } => Event::Placed {
                seq,
                run,
                message: id.0.to_string(),
            },
            EventKind::ToolProgress {
                call_id,
                lines,
                quiet,
            } => Event::ToolProgress {
                run,
                call: call_id,
                lines,
                quiet,
            },
            EventKind::TaskStarted { id } => Event::TaskStarted { task: id },
            EventKind::TaskEnded { id, how } => Event::TaskEnded {
                task: id,
                outcome: how,
            },
            EventKind::ChildActivity { call_id, tool, .. } => Event::ChildActivity {
                run,
                call: call_id,
                tool,
            },
            EventKind::Question {
                id,
                call_id,
                call,
                proposed,
                reason,
            } => {
                let (act, revision) = (call.act.id, call.act.rev);
                let reversible = crate::hands::reversible(&call, reason);
                self.questions.insert((event.run, id), (act, revision));
                Event::Permission {
                    seq,
                    proposed,
                    run,
                    act,
                    revision,
                    permission: id.0.to_string(),
                    call: call_id,
                    tool: call.tool,
                    arguments: call.args,
                    reversible,
                    reason,
                }
            }
            EventKind::QuestionClosed { id, .. } => {
                let (act, revision) = self
                    .questions
                    .remove(&(event.run, id))
                    .ok_or(Error::Invalid("missing question"))?;
                Event::PermissionClosed {
                    seq,
                    run,
                    act,
                    revision,
                    permission: id.0.to_string(),
                }
            }
            EventKind::Retrying { after_ms, reason } => Event::Retrying {
                run,
                after_ms,
                reason,
            },
            EventKind::SummaryUnavailable => {
                eprintln!("psyche: Background summary unavailable.");
                return Ok(None);
            }
            EventKind::SummaryDeferred(reason) => {
                eprintln!("psyche: Summary put off ({reason:?}).");
                return Ok(None);
            }
            EventKind::ModelUnavailable { reason, resumes } => {
                let cause = outage_text(reason, resumes);
                self.outage = Some((event.run, "model_unavailable", cause));
                return Ok(None);
            }
            EventKind::ModelRefused(reason) => {
                self.outage = Some((event.run, "model_unavailable", reason.into()));
                return Ok(None);
            }
            EventKind::WaitingForStorage => {
                eprintln!("{}", crate::seat::WAITING);
                return Ok(None);
            }
            EventKind::Shortened { reason } => Event::Shortened { seq, reason },
            EventKind::ChildUsed {
                child,
                run,
                seq,
                receipt,
            } => {
                let mut event = protocol::usage(&Item {
                    seq,
                    run,
                    revision: 1,
                    at: At(0),
                    event: Entry::Used(receipt),
                });
                if let Some(Event::Usage { delegated, .. }) = &mut event {
                    *delegated = Some(Box::new(protocol::Delegated {
                        session: child.name,
                        parent: self.journal.key.name.clone(),
                    }));
                }
                return Ok(event);
            }
            EventKind::Used(receipt) => {
                return Ok(protocol::usage(&Item {
                    seq,
                    run: event.run,
                    revision: 1,
                    at: At(0),
                    event: Entry::Used(receipt),
                }));
            }
            EventKind::Ended { why, answer } => match why.as_str() {
                "Answer" => Event::Done {
                    seq,
                    run,
                    answer: answer.unwrap_or_default(),
                },
                "Stopped" => Event::Stopped { seq, run },
                "ModelFailed" if let Some((_, code, cause)) = outage => Event::Error {
                    id: None,
                    run: Some(run),
                    code: code.into(),
                    cause,
                },
                "LocalPolicyBlock" => Event::Error {
                    id: None,
                    run: Some(run),
                    code: "local_policy_block".into(),
                    cause: "Local policy blocked a protected model field or repeated unsafe tool arguments.".into(),
                },
                "MalformedStream" => {
                    let detail = self.journal.malformed_reason(event.run, seq);
                    Event::Error {
                        id: None,
                        run: Some(run),
                        code: "malformed_stream".into(),
                        cause: detail.unwrap_or("The provider returned a malformed model response.").into(),
                    }
                }
                _ => Event::Error {
                    id: None,
                    run: Some(run),
                    code: "runtime".into(),
                    cause: why,
                },
            },
            // Failure can precede a retry. Only Ended confirms a terminal outcome.
            EventKind::Failure(cause) => {
                if cause == psys_runtime::SPINS {
                    self.outage = Some((event.run, "endless_failures", cause));
                }
                return Ok(None);
            }
            EventKind::Unread { .. }
            | EventKind::ToolOutput { .. }
            | EventKind::ToolStarted { .. }
            | EventKind::ToolEnded { .. } => return Ok(None),
        }))
    }
}

// A replay is a snapshot. Never wait for another live event to complete it.
/// The run that still works on the last message, as of the line `through`. Every
/// message asks this, so it must not read the journal.
fn active(live: &Live, through: u64) -> Option<String> {
    let last = live.arrival()?;
    let ended = last.ended.is_some_and(|seq| seq <= through);
    (!ended).then(|| last.item.run.0.to_string())
}

fn snapshot(live: &Live) -> impl Iterator<Item = psys_runtime::Event> {
    let mut stream = live.events_after(0);
    std::iter::from_fn(move || {
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        match std::pin::pin!(stream.recv()).poll(&mut cx) {
            std::task::Poll::Ready(next) => next,
            std::task::Poll::Pending => None,
        }
    })
}

impl Bridge {
    /// Bind the host's dedicated probability provider to this session's
    /// background allowance. The writing route never supplies judgments.
    pub fn judgments(
        &self,
        provider: Arc<dyn psys_outlets::judgment::JudgmentProvider>,
        host: Arc<dyn psys_runtime::judgment::JudgmentHost>,
    ) -> psys_runtime::judgment::JudgmentRunner {
        psys_runtime::judgment::JudgmentRunner::new(Some(provider), host)
            .with_budget(self.meter.clone())
    }

    pub fn usage(&self, task: Task) -> Totals {
        self.meter.totals(task)
    }

    pub(crate) fn with_files(
        mut self,
        files: psys_kit::forget::Files,
        requested: psys_kit::forget::Requested,
        index: Option<Durable>,
        attachments: Vec<Attachment>,
    ) -> Self {
        self.forget.files = files;
        self.attachments = Mutex::new(attachments);
        self.requested = Some((requested, index));
        self
    }

    /// Announce the committed opening before starting the independent reader.
    ///
    /// # Errors
    /// Returns a failure if the opening cannot be read or delivered.
    pub(crate) fn new(
        rt: Runtime,
        live: Live,
        db: Sessions,
        key: SessionKey,
        events: SyncSender<Input>,
        opened: Opened,
        interrupted: Option<psys_types::Cancel>,
    ) -> Result<Self, Failure> {
        let Opened {
            resumed,
            first,
            background,
            advisor,
            noted,
            pending_folder,
            meter,
            exclusions,
            notice,
            standing,
            adaptation,
            behaving,
            contacts,
            questions,
            off,
            workflow,
            screens,
            windows,
            switch,
            via,
            watch,
            titles,
            leaving,
            spaces,
        } = opened;
        let journal = Journal { db, key };
        let announce = |event| {
            events
                .send(Input::live(event))
                .map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))
        };
        let opening = || -> io::Result<Option<RunId>> {
            announce(Event::Ready {
                version: 1,
                session: journal.key.name.clone(),
                resumed,
            })?;
            if let Some(title) = titles.as_ref().and_then(|titles| titles.now()) {
                announce(title)?;
            }
            if let Some(scope) = &standing {
                announce(Event::PrivacyNotice {
                    id: 0,
                    scope: scope.clone(),
                })?;
            }
            if first {
                let last = live.arrival().ok_or(io::ErrorKind::InvalidData)?;
                let (run, message) = (last.item.run, last.message);
                if let Some(scope) = &notice {
                    announce(Event::PrivacyNotice {
                        id: 1,
                        scope: scope.clone(),
                    })?;
                }
                announce(Event::Accepted {
                    id: 1,
                    run: run.0.to_string(),
                    message: message.0.to_string(),
                })?;
                return Ok(Some(run));
            }
            if let Some(mode) = workflow.as_ref().map(|w| w.mode())
                && mode == WorkMode::Plan
            {
                announce(Event::Mode { id: 0, mode })?;
            }
            if resumed && let Some(run) = active(&live, live.opened_at()) {
                announce(Event::Status {
                    id: 0,
                    run: Some(run),
                    model: None,
                    effort: None,
                    provider: None,
                    window: None,
                    tally: None,
                })?;
            }
            Ok(None)
        };
        let accepted = match opening() {
            Ok(run) => run,
            Err(error) => {
                rt.block_on(live.close()).map_err(io::Error::other)?;
                return Err(error.into());
            }
        };
        if first {
            rt.block_on(hear(behaving.as_deref(), &live, &journal.key));
        }
        let mut projection = Projection::new(journal.clone());
        let mut spent = Tally::default();
        // Recovery can close a question while finishing Stop. The live feed
        // starts at the old journal boundary, so only the close is ahead of
        // the cursor. Restore pending identities without asking again.
        if resumed && accepted.is_none() {
            for event in snapshot(&live)
                .take_while(|event| event.seq.is_some_and(|seq| seq <= live.opened_at()))
            {
                let run = event.run;
                match event.kind {
                    EventKind::Used(_) => {
                        for event in projection.project(event).unwrap_or_default() {
                            spent.add(&event);
                        }
                    }
                    EventKind::Question { id, call, .. } => {
                        projection
                            .questions
                            .insert((run, id), (call.act.id, call.act.rev));
                    }
                    EventKind::QuestionClosed { id, .. } => {
                        projection.questions.remove(&(run, id));
                    }
                    EventKind::Placed { .. } => {
                        projection.joined.insert(run);
                    }
                    EventKind::Ended { .. } => {
                        projection.joined.remove(&run);
                    }
                    _ => {}
                }
            }
        }
        // One command has no screen to present anything on afterwards.
        let presenter = contacts
            .clone()
            .filter(|_| !first)
            .map(|room| rt.spawn(room.run(events.clone(), background.cancel.clone())));
        if let Some(open) = questions.clone().filter(|_| !first) {
            let (room, events) = (contacts.clone(), events.clone());
            rt.spawn(async move { ask(&open, room.as_deref(), &events).await });
        }
        let mut stream = live.events();
        let wake = background.wake.clone();
        let cancel = background.cancel.clone();
        let stop_at_end = first && !background.wait;
        let health = live.health();
        let learner = behaving.clone();
        let keeper = contacts.clone();
        let tally = Arc::new(Mutex::new(spent));
        let (spent, turns) = (tally.clone(), watch.turns.clone());
        let feed = events.clone();
        let interactive = titles.is_some();
        let pump = rt.spawn(async move {
            loop {
                let inputs = if let Some(event) = stream.recv().await {
                    // Revival may also have settled a stop from a previous run.
                    if accepted.is_some_and(|run| run != event.run) {
                        continue;
                    }
                    if matches!(event.kind, EventKind::Ended { .. }) {
                        turns.ended();
                        if let Some(contacts) = &keeper
                            && contacts.postman.turn().ended(event.run)
                        {
                            contacts.room.rest();
                        }
                        if stop_at_end {
                            cancel.cancel();
                        } else {
                            let _ = wake.send(());
                            if let Some(rules) = &learner {
                                learn(rules, &cancel);
                            }
                        }
                    }
                    let advice = noted.before(event.run, &event.kind);
                    let projected = if matches!(event.kind, EventKind::Failure(_))
                        && let Some(module) = health.cause()
                    {
                        cancel.cancel();
                        Ok(vec![Event::Error {
                            id: None,
                            run: Some(event.run.0.to_string()),
                            code: "module_unavailable".into(),
                            cause: module_cause(module, &health),
                        }])
                    } else if matches!(
                        event.kind,
                        EventKind::ToolEnded { .. } | EventKind::Ended { .. }
                    ) {
                        tokio::task::block_in_place(|| projection.project(event))
                    } else {
                        projection.project(event)
                    };
                    match projected {
                        Ok(public) => {
                            if let Ok(mut spent) = spent.lock() {
                                public.iter().for_each(|event| spent.add(event));
                            }
                            let all = advice.into_iter().chain(public);
                            let all = all.map(|event| match interactive {
                                true => event,
                                false => event.without_cost(),
                            });
                            all.map(Input::live).collect()
                        }
                        Err(_) => vec![Input::Disconnected],
                    }
                } else {
                    vec![Input::Disconnected]
                };
                for mut input in inputs {
                    let last = matches!(input, Input::Disconnected);
                    // Keep backpressure cancellable even if the consumer stops reading.
                    loop {
                        match events.try_send(input) {
                            Ok(()) => break,
                            Err(TrySendError::Disconnected(_)) => return,
                            Err(TrySendError::Full(pending)) => input = pending,
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(1)).await;
                    }
                    if last {
                        return;
                    }
                }
            }
        });
        Ok(Self {
            meter,
            forget: Default::default(),
            attachments: Mutex::default(),
            requested: None,
            pending_folder,
            exclusions,
            background,
            advisor,
            interrupted,
            halts: Arc::new(Halts {
                live: live.clone(),
                raised: tokio::sync::watch::channel(None).0,
                handled: Mutex::default(),
            }),
            rt,
            live,
            journal,
            pump,
            adaptation,
            behaving,
            contacts,
            questions,
            off,
            workflow,
            screens,
            windows,
            switch,
            via,
            events: feed,
            tally,
            watch,
            titles,
            leaving,
            spaces,
            presenter,
        })
    }

    /// Answer a request, but never let a stop wait for it. The writer takes a
    /// message only between two steps, and the next step can be a model call.
    async fn attend(&self, request: Request) -> Result<Vec<Event>, Error> {
        if let Request::Stop { run, .. } = &request {
            self.halts.handle(run);
            return self.request(request).await;
        }
        let halted = async {
            tokio::select! {
                () = self.halts.raised() => (),
                () = self.leaving() => (),
            }
        };
        let work = self.request(request);
        tokio::pin!(work);
        tokio::select! {
            biased;
            done = &mut work => return done,
            () = halted => (),
        }
        // What the writer has accepted goes ahead of the stop in its own queue.
        // The request to stop follows and reports what may still be running.
        let (done, _) = tokio::join!(work, self.live.stop());
        done
    }

    /// Resolves once the person ended the program with a signal.
    async fn leaving(&self) {
        match &self.interrupted {
            Some(stop) => stop.cancelled().await,
            None => std::future::pending().await,
        }
    }

    /// Refuse a message that would start new work after the person's stop.
    fn goes_on(&self, run: Option<&str>) -> Result<(), Error> {
        if self.interrupted.as_ref().is_some_and(|s| s.is_cancelled()) {
            return Err(Error::Invalid("Psyche is stopping."));
        }
        match run {
            Some(run) if self.halts.waits(run) => Err(Error::Invalid("The run was stopped.")),
            _ => Ok(()),
        }
    }

    async fn request(&self, request: Request) -> Result<Vec<Event>, Error> {
        let id = request.id();
        Ok(vec![match request {
            Request::Prompt { text, speaker, .. } => {
                let how = (Delivery::Immediate, None);
                return self.say(id, text, how, speaker).await;
            }
            Request::Words {
                text,
                when,
                speaker,
                run,
                ..
            } => {
                let how = (when.into(), Some(run.as_str()));
                return self.say(id, text, how, speaker).await;
            }
            Request::TakeBack { message, .. } => {
                let number = message
                    .parse()
                    .map_err(|_| Error::Invalid("invalid message"))?;
                if self.live.take_back(MessageId(number)).await? == Status::Late {
                    return Err(Error::Invalid("message already sent"));
                }
                self.exclusions.take_back(Some(number));
                Event::TakenBack { id }
            }
            // Controller::check has matched the run, act and revision. The driver
            // checks the durable question again at the instant of the decision.
            Request::Decision {
                permission,
                allow,
                refusal_reason,
                ..
            } => {
                let number = permission
                    .parse()
                    .map_err(|_| Error::Invalid("invalid permission"))?;
                let decision = if allow { Decision::Yes } else { Decision::No };
                let taken = self.live.answer(QuestionId(number), decision).await? == Status::Taken;
                // A refusal is final even if privacy filtering cannot produce a receipt.
                let refusal_reason = refusal_reason
                    .filter(|words| taken && !allow && !words.trim().is_empty())
                    .and_then(|words| self.exclusions.receipt(words));
                Event::Decision {
                    id,
                    taken,
                    refusal_reason,
                }
            }
            Request::Stop { run, .. } => match self.live.stop().await? {
                Stopped::Stopped => {
                    self.exclusions.clear();
                    return Ok(Vec::new());
                }
                Stopped::StillRunning(acts) => {
                    let calls = snapshot(&self.live)
                        .filter_map(|event| match event.kind {
                            EventKind::ToolStarted { call, call_id, .. }
                                if event.run.0.to_string() == run && acts.contains(&call.act) =>
                            {
                                Some(call_id)
                            }
                            _ => None,
                        })
                        .collect();
                    Event::StillRunning { id, run, calls }
                }
            },
            Request::Status { .. } => {
                let now = self.settings()?;
                Event::Status {
                    id,
                    run: active(&self.live, u64::MAX),
                    window: self.windows.of(&now.model),
                    model: Some(now.model),
                    effort: chosen(now.effort),
                    provider: self.answering(),
                    tally: self.tally.lock().ok().map(|tally| tally.clone()),
                }
            }
            Request::Debug { .. } => self.watch.look(id).await,
            // A slow provider must not hold up a stop, so the answer follows.
            Request::Models { .. } => {
                let look = crate::catalog::Look {
                    switch: self.switch.clone(),
                    windows: self.windows.clone(),
                    now: self.settings()?,
                };
                let events = self.events.clone();
                self.rt.spawn(async move {
                    let models = Input::live(look.look(id).await);
                    crate::pieria::contacts::hand(&events, models).await;
                });
                return Ok(Vec::new());
            }
            Request::History { .. } => {
                // Entries includes private records. Use it only to exclude unavailable lines.
                let history = self.journal.history()?;
                let entries = self.journal.db.entries(&self.journal.key)?;
                Event::History {
                    id,
                    messages: visible_history(history, &entries, snapshot(&self.live)),
                    list: psys_kit::work_list::standing(&entries, &self.journal.key),
                }
            }
            Request::Forget { seq, .. } => {
                let key = &self.journal.key;
                let before = self.journal.db.entries(key)?;
                let source = user_source(key, &before, seq)?;
                let Some((requested, index)) = &self.requested else {
                    return Err(Error::Invalid("Withdrawal is not ready."));
                };
                let result = match requested.begin(seq) {
                    Ok(()) => self.live.forget(source).await,
                    Err(error) => Err(Error::Failure(error.to_string())),
                };
                let result = match (result, index) {
                    (Ok(()), Some((index, seat))) => {
                        index
                            .erase(&key.owner, seat.clone(), self.journal.db.clone())
                            .await
                    }
                    (result, _) => result,
                };
                if result.is_ok() {
                    self.exclusions.acted();
                }
                // Another client can withdraw what a screen has named.
                match &self.titles {
                    _ if result.is_err() => (),
                    Some(titles) => titles.forgotten(seq),
                    None => crate::live::titles::drop_for(&self.journal.db, key, seq, &before),
                }
                if result.is_ok() && requested.verified(seq).is_err() {
                    eprintln!("psyche: The removal is complete, but its progress note remains.");
                }
                crate::forget::receipt(id, seq, result, index.is_some())
            }
            Request::Shorten { words, .. } => {
                let words = self.exclusions.summary(words).map_err(Error::Invalid)?;
                self.live.shorten(words).await?;
                return Ok(Vec::new());
            }
            Request::Replay { after, .. } => {
                let mut projection = Projection::new(self.journal.clone());
                let mut events = Vec::new();
                for event in snapshot(&self.live) {
                    let Some(seq) = event.seq else { continue };
                    let earlier = matches!(
                        event.kind,
                        EventKind::Question { .. } | EventKind::Placed { .. }
                    );
                    if seq > after || earlier {
                        let public = projection.project(event)?;
                        events.extend(public.into_iter().filter(|_| seq > after));
                    }
                }
                events.push(Event::Replayed { id });
                return Ok(events);
            }
            Request::Compact { focus, .. } => {
                let focus = self.exclusions.summary(focus).map_err(Error::Invalid)?;
                self.live.compact_next(focus).await?;
                Event::CompactPlanned { id }
            }
            Request::ChangeModel {
                model,
                effort,
                provider,
                ..
            } => {
                let now = self.settings()?;
                let found = match model {
                    Some(model) => self.switch.find(model, provider.as_deref(), &now),
                    None => Ok((self.switch.now(), now.model.clone())),
                };
                let (route, model) = match found {
                    Ok(found) => found,
                    Err(why) => return Ok(vec![refused(id, why)]),
                };
                let calls = &route.calls;
                let format = route.format(&model, now.format);
                let (effort, thinking) = match effort {
                    // The provider knows its levels, and says so if it has no such one.
                    Some(level) if level != "default" => (level, None),
                    _ => calls.chat_thinking().unwrap_or_default(),
                };
                // A setting the connection cannot carry would also stop the
                // session from opening again.
                if let Err(why) =
                    calls.plan(format, &model, &effort, thinking.as_ref(), now.max_output)
                {
                    return Ok(vec![refused(id, why)]);
                }
                // The journal names the route, so that the session opens on it.
                // Requests follow only once the change is recorded.
                self.via.set(route.name());
                let before = self.switch.enter(route);
                let change =
                    self.live
                        .change_model(format, model.clone(), effort.clone(), thinking);
                if let Err(error) = change.await {
                    self.via.set(before.name());
                    self.switch.enter(before);
                    return Err(error);
                }
                Event::ModelChanged {
                    id,
                    window: self.windows.of(&model),
                    model,
                    effort: chosen(effort),
                    provider: self.answering(),
                }
            }
            Request::SetMode { mode, .. } => {
                self.workflow()?.set_mode(&self.live, mode).await?;
                Event::Mode { id, mode }
            }
            Request::Skills { .. } => {
                let (skills, left_out) = self.workflow()?.skills();
                Event::Skills {
                    id,
                    skills,
                    skipped: left_out.len() as u64,
                    left_out,
                }
            }
            // `send` has taken the message off. It goes in after the skill.
            Request::UseSkill { skill, .. } => {
                let added = self.workflow()?.use_skill(&self.live, &skill).await?;
                let mut events = vec![Event::SkillAdded {
                    id,
                    skill: added.name,
                    project: added.project,
                }];
                events.extend(added.mode.map(|mode| Event::Mode { id, mode }));
                return Ok(events);
            }
            Request::Map { action, .. } => {
                let (ok, text) = self.workflow()?.map(&self.live, action).await;
                Event::Map { id, ok, text }
            }
            Request::Goal { action, .. } => {
                let (ok, text) = self.workflow()?.goal(&self.live, *action).await;
                Event::Goal { id, ok, text }
            }
            Request::PersonInput { .. } => {
                self.screens.person();
                Event::PersonInput { id }
            }
            Request::Close { .. } => Event::Closed { id },
            Request::SetCase { .. }
            | Request::Correct { .. }
            | Request::DecideRule { .. }
            | Request::Rules { .. } => self.adapt(request).await?,
            Request::Contacts { .. }
            | Request::Promise { .. }
            | Request::CheckIn { .. }
            | Request::Offer { .. } => self.contact(request).await?,
            Request::Undecided { .. } | Request::Decide { .. } => self.undecided(request).await?,
            Request::Spaces { .. } => {
                const NONE: &str =
                    "No spaces here. They need Clotho, and an agent that may open them.";
                let desk = self.spaces.desk().ok_or(Error::Invalid(NONE))?;
                let spaces = desk.all.list().await;
                let spaces =
                    spaces.map_err(|_| Error::Invalid("The spaces cannot be read now."))?;
                Event::Spaces { id, spaces }
            }
            Request::Due { due } => return self.keep_promise(&due).await,
        }])
    }

    /// The subscription or optional service that answers now, if one does.
    fn answering(&self) -> Option<String> {
        let now = self.switch.now();
        (now.provider().is_some() || now.service().is_some()).then(|| now.name().into())
    }

    /// The settings of the next request, after every recorded change.
    fn settings(&self) -> Result<psys_types::Opening, Error> {
        let entries = self.journal.db.current(&self.journal.key)?;
        crate::live::recorded(&entries.items).ok_or(Error::Missing)
    }

    fn workflow(&self) -> Result<&crate::workflow::Workflow, Error> {
        self.workflow
            .as_ref()
            .ok_or(Error::Invalid("This client sets the mode and skills."))
    }

    async fn adapt(&self, request: Request) -> Result<Event, Error> {
        let rules = self
            .adaptation
            .as_ref()
            .ok_or(Error::Invalid(self.off.corrections))?;
        match request {
            Request::SetCase {
                id,
                task,
                case,
                recipient,
            } => rules
                .set_case(&task, &case, recipient.as_deref())
                .await
                .map(|list| listed(id, list)),
            Request::Correct {
                id,
                seq,
                kind,
                change,
                origin,
            } => {
                let key = &self.journal.key;
                let entries = self.journal.db.entries(key)?;
                let source = user_source(key, &entries, seq)?;
                let message = entries.items.iter().find_map(|item| match &item.event {
                    Entry::Words(m) if item.seq == seq => Some(m.text.as_str()),
                    _ => None,
                });
                let message = message.unwrap_or_default();
                let saved = rules
                    .correct((source, message), &change, kind, origin.into())
                    .await;
                if saved.is_ok() {
                    self.learn();
                }
                saved.map(|list| listed(id, list))
            }
            Request::DecideRule {
                id,
                rule,
                decision,
                recipient,
            } => {
                let decided = rules.decide(&rule, decision, recipient.as_deref()).await;
                if decided.is_ok() {
                    // Other proposals may have been compared with this one.
                    self.learn();
                }
                decided.map(|list| listed(id, list))
            }
            request => rules.list().await.map(|list| listed(request.id(), list)),
        }
        .map_err(Error::Invalid)
    }

    async fn contact(&self, request: Request) -> Result<Event, Error> {
        let room = self
            .contacts
            .as_ref()
            .ok_or(Error::Invalid(self.off.contacts))?;
        room.request(request).await.map_err(Error::Invalid)
    }

    fn learn(&self) {
        if let Some(behaving) = &self.behaving {
            learn(behaving, &self.background.cancel);
        }
    }

    async fn undecided(&self, request: Request) -> Result<Event, Error> {
        let open = self
            .questions
            .as_ref()
            .ok_or(Error::Invalid(self.off.decisions))?;
        match request {
            Request::Undecided {
                id,
                seq: Some(seq),
                text: Some(text),
            } => {
                let key = &self.journal.key;
                let source = user_source(key, &self.journal.db.entries(key)?, seq)?;
                open.note(source, &text)
                    .await
                    .map(|all| questions::listed(id, all))
            }
            Request::Decide {
                id,
                decision,
                choice,
            } => open
                .decide(&decision, choice)
                .await
                .map(|all| questions::listed(id, all)),
            request => {
                let all = open.list().await;
                all.map(|all| questions::listed(request.id(), all))
            }
        }
        .map_err(Error::Invalid)
    }

    /// Send a message with its files, or nothing of it.
    fn send_files(
        &mut self,
        id: u64,
        text: String,
        files: &[std::path::PathBuf],
        request: impl FnOnce(String) -> Request,
    ) -> io::Result<Vec<Event>> {
        let first = match crate::input::with_files(files, text, &self.forget.files) {
            Ok(first) => first,
            Err(cause) => {
                return Ok(vec![Event::Error {
                    id: Some(id),
                    run: None,
                    code: "invalid".into(),
                    cause,
                }]);
            }
        };
        *self.attachments.lock().expect("attached files") = first.files;
        let sent = self.send(request(first.text));
        // A refused message leaves nothing behind for the next one.
        self.attachments.lock().expect("attached files").clear();
        self.forget.files.discard_pending();
        sent
    }

    /// Start the turn that keeps a promise. The person wrote nothing, so nothing
    /// reads it for a correction or a cancellation, and it has the permissions of
    /// this conversation like any other turn.
    async fn keep_promise(&self, due: &Due) -> Result<Vec<Event>, Error> {
        let Some(contacts) = &self.contacts else {
            return Ok(vec![]);
        };
        let room = &contacts.room;
        // It can have been called off since it fell due.
        let promise = match active(&self.live, u64::MAX) {
            Some(_) => None,
            None => room.begin(&due.promise).await.unwrap_or_else(|cause| {
                eprintln!("psyche: cannot start promised work ({cause})");
                None
            }),
        };
        let Some(promise) = promise else {
            due.busy();
            return Ok(vec![]);
        };
        if let Some(workflow) = &self.workflow {
            workflow.follow_goals(&self.live).await;
        }
        // It may be in the journal. Nobody will say how it ended.
        let unknown = || {
            room.rest();
            let (_, end) = tokio::sync::oneshot::channel();
            due.started(end);
        };
        let said = self
            .live
            .say_with(&due.words, vec![], Delivery::Immediate, None);
        let message = match said.await {
            Ok(message) => message,
            Err(error) => {
                if !matches!(
                    error,
                    Error::Store(_) | Error::Unavailable(_) | Error::Closed
                ) {
                    room.rest();
                    due.busy();
                    return Ok(vec![]);
                }
                unknown();
                return Err(error);
            }
        };
        let arrival = self.live.arrival();
        let Some(arrival) = arrival.filter(|last| last.message == message) else {
            unknown();
            return Err(Error::Invalid("missing arrival"));
        };
        let run = arrival.item.run;
        due.started(contacts.postman.turn().watch(run));
        Ok(vec![
            Event::PromiseStarted {
                promise: promise.promise,
                agent: promise.agent,
                due_ms: promise.due_ms,
                text: promise.text,
            },
            Event::Accepted {
                id: 0,
                run: run.0.to_string(),
                message: message.0.to_string(),
            },
        ])
    }

    async fn say(
        &self,
        id: u64,
        text: String,
        (delivery, run): (Delivery, Option<&str>),
        speaker: Option<Box<Speaker>>,
    ) -> Result<Vec<Event>, Error> {
        self.goes_on(run)?;
        let relayed = relayed(speaker.as_deref());
        let instructions = self.forget.files.attachment_instructions();
        let joins = active(&self.live, u64::MAX).is_some();
        let (text, notice) = match relayed {
            // Nobody else's words instruct Core, beside a file or alone.
            true => self.exclusions.relayed(text, joins),
            false => self.exclusions.input(text, instructions, joins),
        }
        .map_err(Error::Invalid)?;
        // Cancel waiting check-ins before the message goes anywhere.
        let mut closed = None;
        if let Some(room) = self.contacts.as_ref().filter(|_| !relayed) {
            // The review of the last turn may still be about to book the very
            // promise that these words call off.
            if let Some(behaving) = &self.behaving
                && psys_behavior::promise::cancels(&text).is_some()
            {
                let booked = tokio::select! {
                    biased;
                    booked = behaving.keep_word() => booked,
                    () = self.halts.raised(), if run.is_some() => Ok(()),
                    () = self.leaving() => Ok(()),
                };
                if let Err(cause) = booked {
                    eprintln!("psyche: cannot book what the last answer promised ({cause})");
                }
                self.goes_on(run)
                    .inspect_err(|_| self.exclusions.take_back(None))?;
            }
            let result = match room.room.heard(&text).await {
                // Without check-ins there is nothing that this could cancel.
                Ok(closed) if closed && room.room.policy().check_ins() => {
                    room.view(id).await.map(Some)
                }
                Ok(_) => Ok(None),
                Err(cause) => Err(cause),
            };
            closed = result
                .inspect_err(|_| self.exclusions.take_back(None))
                .map_err(Error::Invalid)?;
        }
        // Another conversation may have gone on with a goal or closed it. Words
        // in an active run go on with what that run knows.
        if let Some(workflow) = &self.workflow
            && active(&self.live, u64::MAX).is_none()
        {
            workflow.follow_goals(&self.live).await;
        }
        self.goes_on(run)
            .inspect_err(|_| self.exclusions.take_back(None))?;
        let files = std::mem::take(&mut *self.attachments.lock().expect("attached files"));
        let message = self
            .live
            .say_with(text, files, delivery, speaker.map(|by| (*by).into()))
            .await
            .inspect_err(|error| {
                self.exclusions.take_back(None);
                if matches!(error, Error::Files(_)) {
                    self.forget.files.discard_pending();
                }
            })?;
        self.exclusions.sent(message.0);
        let arrival = self
            .live
            .arrival()
            .filter(|last| last.message == message)
            .ok_or(Error::Invalid("missing arrival"))?;
        let run = arrival.item.run;
        let mut events = Vec::new();
        if let Some(scope) = notice {
            events.push(Event::PrivacyNotice {
                id,
                scope: scope.into(),
            });
        }
        events.push(Event::Accepted {
            id,
            run: run.0.to_string(),
            message: message.0.to_string(),
        });
        events.extend(closed);
        if let (Some(titles), Entry::Words(words)) = (&self.titles, &arrival.item.event) {
            titles.heard(arrival.item.seq, &words.text);
        }
        // The message itself steers this answer. The record steers later ones.
        if hear(self.behaving.as_deref(), &self.live, &self.journal.key).await
            && let Some(rules) = &self.adaptation
        {
            if let Ok(list) = rules.list().await {
                events.push(listed(id, list));
            }
            // The answer may have ended before this was recorded.
            self.learn();
        }
        Ok(events)
    }
}

/// Learn from the corrections in the background. No turn waits for it, and
/// what it finds is used from the next message on.
fn learn(rules: &Arc<Behaving>, cancel: &psys_types::Cancel) {
    let (rules, cancel) = (rules.clone(), cancel.clone());
    tokio::spawn(async move {
        if let Err(cause) = rules.after_turn(&cancel).await {
            eprintln!("psyche: cannot review the last turn ({cause})");
        }
    });
}

fn listed(id: u64, list: psys_behavior::habits::Listing) -> Event {
    Event::Rules {
        id,
        task: list.task,
        case: list.case,
        recipient: list.recipient,
        rules: list.rules,
    }
}

/// Keep a lasting correction from the latest message. The message is already
/// accepted, so a failure here is reported and costs only the record.
async fn hear(behaving: Option<&Behaving>, live: &Live, key: &SessionKey) -> bool {
    let (Some(rules), Some(last)) = (behaving, live.arrival()) else {
        return false;
    };
    let Entry::Words(message) = &last.item.event else {
        return false;
    };
    if message.speaker.as_ref().is_some_and(|by| !by.owner) {
        return false;
    }
    // It was just said here, so it comes from no fork.
    let source = psys_kit::evidence::source(key, &last.item, &[]);
    match rules.engine.heard(&source, &message.text).await {
        Ok(kept) => kept,
        Err(cause) => {
            eprintln!("psyche: a correction in the message was not kept ({cause})");
            false
        }
    }
}

/// Ask about one decision that is due, unless the person wants quiet.
async fn ask(
    open: &questions::Questions,
    room: Option<&crate::pieria::contacts::Contacts>,
    events: &SyncSender<Input>,
) {
    let result = async {
        if let Some(room) = room
            && !room.room.welcomes().await?
        {
            return Ok(());
        }
        let Some(due) = open.due().await? else {
            return Ok(());
        };
        let decision = due.decision.clone();
        // Waiting in the queue is no delivery. The session can end first.
        let (done, shown) = tokio::sync::oneshot::channel();
        let input = Input::Shown(Box::new(questions::asked(due)), done);
        if crate::pieria::contacts::hand(events, input).await && shown.await.is_ok() {
            open.delivered(&decision).await?;
        }
        Ok::<(), &str>(())
    };
    if let Err(cause) = result.await {
        eprintln!("psyche: cannot check the open decisions ({cause})");
    }
}

fn visible_history(
    history: Vec<Item>,
    entries: &Entries,
    events: impl Iterator<Item = psys_runtime::Event>,
) -> Vec<VisibleMessage> {
    // A durable end can still be waiting for a worker. Only the public feed
    // confirms release. Continue to take text from the withdrawal-filtered view.
    let released: std::collections::HashSet<_> = events
        .filter_map(|event| match event.kind {
            EventKind::Ended {
                answer: Some(text), ..
            } if !text.is_empty() => Some(event.run),
            _ => None,
        })
        .collect();
    history
        .into_iter()
        .filter(|item| !entries.withdrawn.contains(&item.seq))
        .filter(|item| !matches!(item.event, Entry::Answer { .. }) || released.contains(&item.run))
        .filter_map(visible)
        .collect()
}

fn visible(item: Item) -> Option<VisibleMessage> {
    let (seq, role, text) = match item.event {
        Entry::Words(message) => (Some(item.seq), Role::User, message.shown().into_owned()),
        Entry::Note(_, note) => (None, Role::User, note.text),
        Entry::Answer { answer, .. } if answer.end == Some(psys_types::Stop::Done) => {
            let text = answer
                .blocks
                .into_iter()
                .filter_map(|block| match block {
                    Block::Text(text) => Some(text),
                    _ => None,
                })
                .collect::<String>();
            if text.is_empty() {
                return None;
            }
            (None, Role::Assistant, text)
        }
        _ => return None,
    };
    Some(VisibleMessage { seq, role, text })
}

/// An empty effort leaves the choice to the model.
fn chosen(effort: String) -> Option<String> {
    Some(effort).filter(|effort| !effort.is_empty())
}

fn refused(id: u64, cause: String) -> Event {
    Event::Error {
        id: Some(id),
        run: None,
        code: "invalid".into(),
        cause,
    }
}

fn request_cause(error: Error) -> Cow<'static, str> {
    const REJECTED: &str = "Runtime rejected the request.";
    match error {
        Error::Busy => "A run is in progress.".into(),
        Error::Invalid(reason) => reason.into(),
        Error::Files(reason) => reason.into(),
        Error::Store(e) if psys_session_journal_pg::away(&e) => {
            "The database of the conversations did not answer. Try again.".into()
        }
        Error::Store(e) => psys_session_journal::FileStore::path_message(&e)
            .unwrap_or(REJECTED)
            .into(),
        _ => REJECTED.into(),
    }
}

impl Connection for Bridge {
    fn opened_at(&self) -> u64 {
        self.live.opened_at()
    }

    fn halt(&self) -> Option<Halt> {
        let halts = self.halts.clone();
        Some(Arc::new(move |run| halts.raise(run)))
    }

    fn send(&mut self, request: Request) -> io::Result<Vec<Event>> {
        use psys_kit::forget::Resolution;
        // The message that comes with a skill passes the same checks as any
        // other, and only once the model has the skill.
        let request = match request {
            Request::UseSkill {
                id,
                skill,
                text: Some(text),
                speaker,
            } => {
                let mut events = self.send(Request::UseSkill {
                    id,
                    skill,
                    text: None,
                    speaker: None,
                })?;
                if !events.iter().any(|e| matches!(e, Event::Error { .. })) {
                    events.extend(self.send(Request::Prompt {
                        id,
                        text,
                        files: Vec::new(),
                        speaker,
                    })?);
                }
                return Ok(events);
            }
            Request::Prompt {
                id,
                text,
                files,
                speaker,
            } if !files.is_empty() => {
                return self.send_files(id, text, &files, |text| Request::Prompt {
                    id,
                    text,
                    files: Vec::new(),
                    speaker,
                });
            }
            Request::Words {
                id,
                run,
                when,
                text,
                files,
                speaker,
            } if !files.is_empty() => {
                return self.send_files(id, text, &files, |text| Request::Words {
                    id,
                    run,
                    when,
                    text,
                    files: Vec::new(),
                    speaker,
                });
            }
            request => request,
        };
        let id = request.id();
        let key = &self.journal.key;
        // Somebody else's words neither ask to forget nor answer a question.
        let owners = match &request {
            Request::Prompt { speaker, .. } | Request::Words { speaker, .. } => {
                !relayed(speaker.as_deref())
            }
            _ => true,
        };
        let resolution = match &request {
            _ if !owners => Ok(Resolution::Ordinary),
            Request::Prompt { text, .. } | Request::Words { text, .. }
                if !self.forget.files.pending() =>
            {
                self.forget
                    .resolve(text, key, || Ok(self.journal.db.entries(key)?))
            }
            // A screen asks for these by itself. The question on it still stands.
            Request::Status { .. }
            | Request::Debug { .. }
            | Request::Spaces { .. }
            | Request::Models { .. }
            | Request::Due { .. } => Ok(Resolution::Ordinary),
            _ => {
                self.forget.clear();
                Ok(Resolution::Ordinary)
            }
        };
        let request = match resolution {
            Ok(Resolution::Ordinary) => request,
            Ok(Resolution::Ask { matches, proposed }) => {
                return Ok(vec![Event::ForgetQuestion {
                    id,
                    matches,
                    proposed,
                }]);
            }
            Ok(Resolution::Cancel) => return Ok(vec![Event::ForgetCancelled { id }]),
            Ok(Resolution::Withdraw(seq)) => Request::Forget { id, seq },
            Err(error) => {
                return Ok(vec![Event::Error {
                    id: Some(id),
                    run: None,
                    code: "invalid".into(),
                    cause: request_cause(error).into(),
                }]);
            }
        };
        // What Core did about an earlier message before this one goes on.
        let mut ahead = None;
        // "Don't keep it" can arrive after the message it means, even while
        // the answer to that message is still being written.
        if let Request::Prompt { text, .. } | Request::Words { text, .. } = &request
            && owners
            && !self.forget.files.pending()
            && psys_kit::exclusions::Exclusions::looks_back(text)
        {
            let late = self
                .journal
                .db
                .entries(&self.journal.key)
                .map_err(Error::from)
                .and_then(|entries| {
                    let Some(late) = self
                        .exclusions
                        .late(text, &entries)
                        .map_err(Error::Invalid)?
                    else {
                        return Ok(None);
                    };
                    // Only Words can address a running answer. Use the normal
                    // stop path, including any still-running tool receipts.
                    let mut events = Vec::new();
                    if !late.can_conceal
                        && let Request::Words { run, .. } = &request
                    {
                        events = self.rt.block_on(self.request(Request::Stop {
                            id,
                            run: run.clone(),
                        }))?;
                    }
                    // The rest of the message is for the model. Its rule is set.
                    if late.deliver {
                        ahead = Some(Event::PrivacyNotice {
                            id,
                            scope: late.scope.into(),
                        });
                        return Ok(None);
                    }
                    let proposed = late.matches.last().copied();
                    if let Some(seq) = proposed {
                        self.forget.propose(&self.journal.key, &entries, seq)?;
                    }
                    events.push(Event::PrivacyNotice {
                        id,
                        scope: late.scope.into(),
                    });
                    events.push(Event::ForgetQuestion {
                        id,
                        proposed,
                        matches: late.matches,
                    });
                    Ok(Some(events))
                });
            match late {
                Ok(None) => {}
                Ok(Some(events)) => return Ok(events),
                Err(error) => {
                    return Ok(vec![Event::Error {
                        id: Some(id),
                        run: None,
                        code: "invalid".into(),
                        cause: request_cause(error).into(),
                    }]);
                }
            }
        }
        if matches!(request, Request::Prompt { .. } | Request::Due { .. })
            && let Some(note) = self.pending_folder.take()
        {
            self.rt
                .block_on(
                    self.live
                        .add_note("folder".into(), crate::input::guide_note(note)),
                )
                .map_err(io::Error::other)?;
        }

        match self.rt.block_on(self.attend(request)) {
            Ok(events) if self.titles.is_some() => Ok(ahead.into_iter().chain(events).collect()),
            Ok(events) => Ok(ahead
                .into_iter()
                .chain(events)
                .map(Event::without_cost)
                .collect()),
            Err(error @ (Error::Unavailable(_) | Error::Store(_))) => {
                let module = match error {
                    Error::Unavailable(part) => part,
                    _ => Module::Mnemosyne,
                };
                Ok(vec![Event::Error {
                    id: Some(id),
                    run: None,
                    code: "module_unavailable".into(),
                    cause: module_cause(module, &self.live.health()),
                }])
            }
            Err(Error::Closed) => Err(io::ErrorKind::BrokenPipe.into()),
            Err(error) => Ok(vec![Event::Error {
                id: Some(id),
                run: None,
                code: "invalid".into(),
                cause: request_cause(error).into(),
            }]),
        }
    }

    fn add_note(&mut self, _note: String, guides: &Snapshot) -> io::Result<()> {
        self.pending_folder = None;
        let note = crate::guides::replacement(guides);
        self.rt
            .block_on(
                self.live
                    .add_note("folder".into(), crate::input::guide_note(note)),
            )
            .map_err(io::Error::other)
    }

    fn close(self) -> io::Result<()> {
        self.pump.abort();
        if let Some(presenter) = &self.presenter {
            presenter.abort();
        }
        let interrupted = self.interrupted.is_some_and(|stop| stop.is_cancelled());
        if interrupted {
            self.background.cancel.cancel();
            self.rt
                .block_on(crate::signals::confirm(|| self.live.stop()))?;
        }
        if let Err(error) = self.rt.block_on(self.pump)
            && !error.is_cancelled()
        {
            return Err(io::Error::other(error));
        }
        if !interrupted {
            self.rt.block_on(self.advisor.settle());
        }
        // Keep the writer available until draining workers have recorded their
        // last failure or recovery. The event pump no longer holds a wake sender.
        self.rt.block_on(self.background.finish(interrupted));
        if let Some(leaving) = &self.leaving {
            self.rt.block_on(leaving.start());
        }
        self.rt.block_on(self.live.close()).map_err(|error| {
            // Losing the journal is worse than whatever stopped a module before it.
            io::Error::other(match (error, self.live.health().cause()) {
                (error @ Error::Store(_), _) | (error, None) => error,
                (_, Some(part)) => Error::Unavailable(part),
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use psys_types::{Message, Owner};

    #[test]
    fn history_waits_for_release_and_never_publishes_a_stopped_answer() {
        let saved = Item {
            seq: 1,
            revision: 1,
            at: At(100),
            run: RunId(1),
            event: Entry::Answer {
                request: 1,
                attempt: 1,
                answer: psys_types::Answer {
                    blocks: vec![Block::Text("held".into())],
                    end: Some(psys_types::Stop::Done),
                    native_stop: None,
                },
            },
        };
        let mut entries = Entries {
            items: vec![saved.clone()],
            utc_offsets: vec![],
            origins: vec![],
            withdrawn: Default::default(),
            launches: vec![],
        };
        entries.items.push(Item {
            seq: 2,
            event: Entry::Ended {
                why: "Answer".into(),
                answer: Some("held".into()),
            },
            ..saved.clone()
        });
        let show = |entries: &Entries, event: Option<psys_runtime::Event>| {
            visible_history(vec![saved.clone()], entries, event.into_iter())
        };
        let end = |why: &str, answer| {
            Some(psys_runtime::Event {
                run: saved.run,
                seq: Some(3),
                kind: EventKind::Ended {
                    why: why.into(),
                    answer,
                },
            })
        };
        assert!(show(&entries, None).is_empty());
        assert!(show(&entries, end("Stopped", None)).is_empty());
        let released = end("Answer", Some("held".into()));
        assert_eq!(show(&entries, released.clone())[0].text, "held");
        entries.withdrawn.insert(saved.seq);
        assert!(show(&entries, released).is_empty());
    }

    /// Settings come from the environment, so the conversation runs in a child
    /// process. There each message meets a journal that cannot be read.
    #[test]
    fn a_message_reads_the_journal_only_if_it_means_an_earlier_one() {
        use crate::{cli::Options, guides::Snapshot, live::App, program, protocol::When};
        use program::Backend as _;
        const ROOT: &str = "PSYCHE_TEST_BRIDGE_ROOT";
        let Some(root) = std::env::var_os(ROOT) else {
            let root = tempfile::tempdir().unwrap();
            let answer = serde_json::json!({"type":"response.completed","response":{"output":[
                {"type":"message","role":"assistant",
                 "content":[{"type":"output_text","text":"Noted."}]}]}});
            let model = psys_mock_gateway::MockGateway::answering(move |_| {
                psys_mock_gateway::Reply::Raw(format!("data: {answer}\n\n"))
            });
            let name = "bridge::tests::a_message_reads_the_journal_only_if_it_means_an_earlier_one";
            // A conversation opens only beside a worker. None of these messages uses it.
            let (program, worker) = (root.path().join("host"), root.path().join("psyche-worker"));
            let built = std::env::current_exe().unwrap();
            std::fs::hard_link(&built, &program)
                .or_else(|_| std::fs::copy(&built, &program).map(drop))
                .unwrap();
            std::fs::copy("/bin/sh", worker).unwrap();
            let output = std::process::Command::new(program)
                .args([name, "--exact", "--nocapture"])
                .env_clear()
                .env(ROOT, root.path())
                .env("PSYCHE_HOME", root.path())
                .env("PSYCHE_ENGINES", "pieria")
                .env("PSYCHE_FORMAT", "openai-responses")
                .env("ICARUS_BASE_URL", model.base_url())
                .env("ICARUS_API_KEY", "local")
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            return;
        };
        let root = std::path::PathBuf::from(root);
        let options = Options {
            model: Some("fixture".into()),
            session: Some("long".into()),
            ..Options::default()
        };
        let folder = program::Folder::at(&root, Snapshot::default(), &options);
        let (sender, events) = std::sync::mpsc::sync_channel(512);
        let bridge = App::default().open(
            &root.join("sessions"),
            options,
            program::Start::Either,
            folder.ok().unwrap(),
            sender,
        );
        let mut bridge = match bridge {
            Ok(bridge) => bridge,
            Err(program::Failure(_, cause)) => panic!("{cause}"),
        };
        let real = bridge.journal.db.clone();
        let gone = Sessions::at(root.join("nowhere"));
        assert!(gone.entries(&bridge.journal.key).is_err());
        let rest = |live: &Live| {
            let start = std::time::Instant::now();
            while active(live, u64::MAX).is_some() {
                assert!(start.elapsed() < std::time::Duration::from_secs(20));
                while events.try_recv().is_ok() {}
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };
        let prompt = |id, text: &str| Request::Prompt {
            id,
            text: text.into(),
            files: vec![],
            speaker: None,
        };
        let refusal = |sent: &[Event]| sent.iter().any(|e| matches!(e, Event::Error { .. }));

        bridge.journal.db = gone.clone();
        for (id, text) in [
            (1, "My room number is 4417."),
            (2, "From now on, answer in one sentence."),
            (3, "Please count the plum jars."),
        ] {
            let sent = bridge.send(prompt(id, text)).unwrap();
            let run = sent.iter().find_map(|event| match event {
                Event::Accepted { run, .. } => Some(run.clone()),
                _ => None,
            });
            let run = run.unwrap_or_else(|| panic!("{sent:?}"));
            // So do words that join the run, whether it still works or not.
            let sent = bridge.send(Request::Words {
                id: id + 10,
                run,
                when: When::Interrupt,
                text: "Also the pears.".into(),
                files: vec![],
                speaker: None,
            });
            assert!(!refusal(&sent.unwrap()));
            rest(&bridge.live);
        }

        // Only this one means an earlier message, and then the journal is read
        // as it is now.
        let late = "Don't keep my room number.";
        assert!(refusal(&bridge.send(prompt(4, late)).unwrap()));
        bridge.journal.db = real.clone();
        let sent = bridge.send(prompt(5, late)).unwrap();
        let asked = sent.iter().find_map(|event| match event {
            Event::ForgetQuestion { matches, .. } => Some(matches.len()),
            _ => None,
        });
        assert_eq!(asked, Some(1), "{sent:?}");

        // The new rule holds for the very next message, again without a scan.
        bridge.journal.db = gone;
        let sent = bridge.send(prompt(6, "My room number is 5521.")).unwrap();
        assert!(!refusal(&sent), "{sent:?}");
        assert!(matches!(sent[0], Event::PrivacyNotice { .. }), "{sent:?}");
        let told = format!("{:?}", real.entries(&bridge.journal.key).unwrap().items);
        assert!(told.contains("plum jars") && !told.contains("5521"));
        bridge.close().unwrap();
    }

    #[test]
    fn journal_path_errors_reach_the_caller_without_arbitrary_details() {
        let cause = |s: &str| {
            request_cause(Error::Store(psys_outlets::store::StoreError::Unsure(
                s.into(),
            )))
        };
        for message in [
            "Session file was deleted or moved. Saving stopped.",
            "Session file was replaced. Saving stopped.",
        ] {
            assert_eq!(cause(message), message);
        }
        assert_eq!(
            cause("Session file was replaced. Saving stopped. /private/data"),
            "Runtime rejected the request."
        );
    }

    #[test]
    fn forget_selects_available_user_arrivals_by_seq_in_the_original_session() {
        let key = |name: &str| SessionKey {
            owner: Owner::new("p", "u", "a").unwrap(),
            name: name.into(),
        };
        let words = Item {
            seq: 17,
            revision: 3,
            at: At(100),
            run: RunId(1),
            event: Entry::Words(Message {
                id: MessageId(5),
                delivery: Delivery::Immediate,
                text: "hello".into(),
                files: vec![],
                speaker: None,
            }),
        };
        let private = Item {
            seq: 18,
            event: Entry::Pending { id: "x".into() },
            ..words.clone()
        };
        let mut entries = Entries {
            utc_offsets: vec![],
            items: vec![words.clone(), private.clone()],
            origins: vec![(17, key("parent"))],
            withdrawn: Default::default(),
            launches: vec![],
        };
        let fork = key("fork");
        assert_eq!(
            user_source(&fork, &entries, 17).unwrap(),
            psys_kit::evidence::source(&key("parent"), &words, &[])
        );
        assert!(visible(private).is_none());
        let mut out = Vec::new();
        crate::lines::display(
            &Event::History {
                id: 1,
                messages: vec![visible(words).unwrap()],
                list: vec![],
            },
            &mut out,
        )
        .unwrap();
        assert_eq!(out, b"History (1 messages)\n[17] User: hello\n");

        entries.withdrawn.insert(17);
        for seq in [5, 17, 18] {
            assert!(matches!(
                user_source(&fork, &entries, seq),
                Err(Error::Invalid("User message unavailable."))
            ));
        }
    }
}
