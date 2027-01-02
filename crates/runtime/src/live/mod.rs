// SPDX-License-Identifier: AGPL-3.0-only
//! Concurrent handles to a single journal writer per session.
mod actions;
mod child;
mod collection;
mod commands;
mod delegation;
pub use delegation::{ChildBrief, ChildCarry, ChildHands};
mod compact;
pub use compact::estimate as estimate_tokens;
mod driver;
mod events;
mod forget;
mod guards;
pub use guards::{SPINS, WorkGuards};
mod journal;
pub(crate) mod media;
pub use forget::{SessionSeat, forget_message};
use journal::Journal;
mod model;
mod opening;
pub use opening::current as current_opening;
mod outline;
pub use outline::{Earlier, Outline, Printed, Shown};
mod progress;
mod publication;
use psys_session_journal::publication::Publication;
mod replay;
mod rest;
mod risk;
mod script;
mod store;
mod stream;
mod tasks;
pub(crate) use stream::{now_ms, said, visible};
pub use tasks::{
    OUTPUT as TASK_OUTPUT, STOP as TASK_STOP, TaskEnds, detached as task_detached, task_started,
    task_tools,
};
mod workers;
use crate::host::{dispatch::Dispatcher, private::PrivateHost};
use crate::{Module, RunHealth};
pub(crate) use events::child_outcome;
pub use events::{Event, EventKind, Reason};
use psys_outlets::{
    BoxFuture, Store,
    commit::{Commit, RecordReader},
    media::Attachment,
    model::Model,
    store::{Opened, StoreError, Writer},
};
use psys_permission::Gate;
use psys_session_journal::tools::Tools;
use psys_types::{
    Act, Delivery, Format, Json, Kind, MessageId, Note, Opening, QuestionId, RunId, SessionKey,
    Speaker,
};
use std::{
    collections::{BTreeSet, VecDeque},
    sync::{Arc, Mutex},
};
use tokio::sync::{mpsc, oneshot, watch};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum How {
    Create,
    Resume,
    Either,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Yes,
    No,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Taken,
    Late,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stopped {
    Stopped,
    StillRunning(Vec<Act>),
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Exists,
    Missing,
    Setting(&'static str),
    Store(StoreError),
    Unavailable(Module),
    Closed,
    Busy,
    Invalid(&'static str),
    Failure(String),
    /// Attached files cannot go along. Nothing was recorded, and the text says
    /// why to the person who attached them.
    Files(String),
}
impl From<StoreError> for Error {
    fn from(e: StoreError) -> Self {
        Self::Store(e)
    }
}
impl From<crate::host::session::Error> for Error {
    fn from(e: crate::host::session::Error) -> Self {
        use crate::host::session::Error as Host;
        match e {
            Host::Unavailable(part) => Self::Unavailable(part),
            Host::Record(error) => Self::Store(error),
            Host::Cancelled => Self::Failure("The session operation was cancelled.".into()),
            Host::Sequence => Self::Failure("The session entries are out of order.".into()),
            Host::Instructions(failures) => {
                let reasons = failures
                    .iter()
                    .map(|f| format!("{} ({:?})", f.plug, f.reason))
                    .collect::<Vec<_>>()
                    .join(", ");
                Self::Failure(format!("Required instructions failed for {reasons}."))
            }
        }
    }
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable(part) => f.write_str(&part.cause()),
            Self::Exists => f.write_str("The session already exists."),
            Self::Missing => f.write_str("The session does not exist."),
            Self::Setting(name) => write!(f, "The saved session has a different value for {name}."),
            Self::Closed => f.write_str("The session is closed."),
            Self::Busy => f.write_str("The session is still working."),
            Self::Invalid(reason) => write!(f, "The session cannot continue because of {reason}."),
            Self::Failure(text) | Self::Files(text) => f.write_str(text),
            Self::Store(StoreError::Taken) => f.write_str("Another writer holds the session."),
            Self::Store(StoreError::Damaged { seq }) => {
                write!(f, "The session journal is damaged at entry {seq}.")
            }
            Self::Store(StoreError::Newer { version }) => {
                write!(f, "The session requires newer journal version {version}.")
            }
            Self::Store(StoreError::Unsure(reason)) => write!(
                f,
                "The session store could not confirm the operation ({reason})."
            ),
        }
    }
}
impl std::error::Error for Error {}

/// How the host wants conversations shortened.
#[derive(Clone)]
pub struct SummaryModel {
    pub profile: psys_types::CallProfile,
    pub model: Arc<dyn Model>,
    /// Set for a connection other than the chat's. Its receipts use this
    /// format, and provider-bound chat items stay with their own provider.
    pub separate: Option<Format>,
    /// Total context tokens of this model on its connection. `None` leaves
    /// its output limit alone. `Parts::context_window` still wins.
    pub window: Option<u64>,
}
impl SummaryModel {
    /// Low effort and the session's output limit, on the chat's connection.
    pub fn new(name: String, model: Arc<dyn Model>) -> Self {
        Self {
            profile: psys_types::CallProfile::new(name, "low"),
            model,
            separate: None,
            window: None,
        }
    }
}

/// Chooses the connection of each request, for a host that can move a session
/// to another provider between runs. A child session can stay on another
/// connection than its parent, so every question names the session.
pub trait Routes: Send + Sync {
    /// The connection that answers this session.
    fn model(&self, session: &SessionKey) -> Arc<dyn Model>;
    /// The route for summaries of this session.
    fn summary(&self, session: &SessionKey) -> SummaryModel;
    /// Total context tokens of a model on this session's connection.
    fn window(&self, session: &SessionKey, model: &str) -> Option<u64>;
}

/// The kind of a call by its tool and arguments.
pub type ClassifyCall = dyn Fn(&str, &str) -> Kind + Send + Sync;

type KnownWindow = dyn Fn(&str) -> Option<u64> + Send + Sync;
type Sessions = dyn Fn(&SessionKey) -> Result<Journal, StoreError> + Send + Sync;
pub struct Parts {
    /// Work that is still open. A finished answer continues the run at most
    /// twice while some with `hold` remains, and a shortened conversation keeps it beside
    /// the summary. Asked on the session writer, so answer from memory.
    pub unfinished: Option<Arc<crate::advice::Outstanding>>,
    pub turn_observer: Option<Arc<dyn crate::advice::TurnObserver>>,
    pub advisor: Option<Arc<dyn crate::advice::Advisor>>,
    /// Chooses which offered notes follow each message. None keeps them all.
    /// History is shortened after placement, so a policy that finds it too
    /// long still returns the notes that must stand. Refusing ends the run.
    pub selector: Option<Arc<dyn psys_outlets::outlets::SelectNotes + Send>>,
    pub model: Arc<dyn Model>,
    /// A core-selected, separately metered route for both kinds of summary.
    pub summary_model: Option<SummaryModel>,
    /// Asked before every request. It takes the place of `model`,
    /// `summary_model` and `known_window`.
    pub routes: Option<Arc<dyn Routes>>,
    /// Direct private checks use the core's background route when provided.
    pub private_model: Option<Arc<dyn Model>>,
    /// Background work of the core that stops while a run of this app goes on.
    pub line: crate::host::line::Line,
    /// Total context tokens, whatever the model. None asks `known_window`.
    pub context_window: Option<u64>,
    /// Total context tokens of a model by name, asked again after a change of
    /// model. None waits for a length refusal. A `summary_model` has its own.
    pub known_window: Option<Arc<KnownWindow>>,
    /// Prepare the next summary beside the conversation once it nears the
    /// limit, so that nobody waits for it there (default true). Without it, or
    /// if none is ready in time, the conversation waits for the summary.
    pub early_summary: bool,
    /// Exact words to keep beside each summary, within an eighth of the window
    /// that all such notes share. None keeps none.
    pub excerpts: Option<Arc<crate::compact::Excerpts>>,
    /// Scores earlier turns while a summary of them is written. The best stay
    /// beside it word for word, in the same room as `excerpts` and each with its
    /// sources. None, or a scorer without an answer, leaves the summary alone.
    pub relevance: Option<Arc<dyn psys_outlets::Relevance>>,
    /// Chooses what the model sees of a finished tool's output. None shows all
    /// that fits.
    pub outline: Option<Arc<dyn Outline>>,
    pub gate: Gate,
    pub hands: Option<Arc<dyn Tools>>,
    /// Create a fresh adapter bound to this child's key and restricted root.
    pub child_hands: Option<Arc<ChildHands>>,
    /// Tools a child may be given at all. The runtime still removes delegate
    /// and narrows by the parent's grant and the call.
    pub child_tools: fn(&str) -> bool,
    /// Tools that only a program of the [`code_tool`](crate::code_tool) gets
    /// besides `child_tools`. The gate judges each of its calls by
    /// `Rules::may_program`.
    pub program_tools: fn(&str) -> bool,
    /// Bind the tools of a program, in place of `child_hands`.
    pub program_hands: Option<Arc<ChildHands>>,
    /// Resolves the model and effort a delegation hints at. None ignores hints.
    pub child_model: Option<Arc<crate::children::ChildModel>>,
    /// Opens the other connections that `child_model` names.
    pub child_connection: Option<Arc<crate::children::ChildConnections>>,
    /// A separately assembled worker opening, never the parent's transcript.
    pub worker: Option<crate::children::worker::Worker>,
    /// Openings that a delegation can choose with `kit`, in place of `worker`.
    /// Supply a tool list for each. A call can narrow it further.
    pub kit_workers: std::collections::BTreeMap<String, crate::children::worker::Worker>,
    /// Asked once a delegation is approved. The answer is recorded with the child and comes back unread in
    /// `ChildIn::carry`.
    pub child_carry: Option<Arc<ChildCarry>>,
    /// Asked about every new child, never about a program or a continued child. The answer is recorded with
    /// the child, so a restart tells it the same.
    pub child_brief: Option<Arc<ChildBrief>>,
    /// Runs the programs of the [`code_tool`](crate::code_tool). None refuses
    /// them. Each program gets the tools that `child_tools` allows.
    pub scripts: Option<Arc<dyn psys_outlets::script::Scripts>>,
    pub plugs: Dispatcher,
    /// A scheduled world may have no resident in the conversation.
    pub world: bool,
    pub seat: Option<Arc<dyn SessionSeat>>,
    /// Ends a wait for `seat` while a session opens. The opening still
    /// succeeds. Call `Live::stop` on the result to finish the stop.
    pub opening_stop: psys_types::Cancel,
    /// Resume unfinished conversations on open (default true). Set to false
    /// and open without words to inspect history before Live::resume or Live::stop.
    pub auto_resume: bool,
    /// A model that cannot answer ends the run and leaves the session open for
    /// the next message, for a person who can change the model or the account.
    /// Otherwise (the default) the session parks and `Live::health` names the
    /// gateway, so that opening it again repeats the request.
    pub outlive_outage: bool,
    /// Show an answer while it is written even if an engine or `seat` could
    /// still fail (default false). Set it only for a person at a screen that
    /// marks what was never finished. What is recorded, and when the finished
    /// answer is released, stays the same.
    pub interactive_preview: bool,
    /// Called when an opening waits for `seat`, before `Live::events` exists.
    pub opening_waits: Option<Arc<dyn Fn() + Send + Sync>>,
    pub classify: fn(&str) -> Kind,
    /// The kind of one call, for a tool whose arguments decide whether it only
    /// reads. Without it, `classify` judges by the name alone.
    pub classify_call: Option<Arc<ClassifyCall>>,
    /// Reminders for repeated failures and unchecked work. The default only
    /// suggests another approach after three failures. None turns both off.
    pub guards: Option<WorkGuards>,
    /// Accepted for existing products. These values have no effect.
    pub hidden: Vec<String>,
    pub(crate) external_tool: Option<String>,
    sessions: Box<Sessions>,
}
impl Parts {
    pub fn new<S: Store + 'static>(
        model: Arc<dyn Model>,
        gate: Gate,
        sessions: impl Fn(&SessionKey) -> Result<S, StoreError> + Send + Sync + 'static,
    ) -> Self {
        Self {
            model,
            summary_model: None,
            routes: None,
            private_model: None,
            line: Default::default(),
            unfinished: None,
            turn_observer: None,
            advisor: None,
            selector: None,
            context_window: None,
            known_window: None,
            early_summary: true,
            excerpts: None,
            relevance: None,
            outline: None,
            gate,
            hands: None,
            child_hands: None,
            child_tools: |_| true,
            program_tools: |_| false,
            program_hands: None,
            child_model: None,
            child_connection: None,
            worker: None,
            kit_workers: Default::default(),
            child_carry: None,
            child_brief: None,
            scripts: None,
            plugs: Dispatcher::new(Default::default()).expect("empty assembly"),
            seat: None,
            opening_stop: Default::default(),
            auto_resume: true,
            outlive_outage: false,
            interactive_preview: false,
            opening_waits: None,
            world: false,
            classify: |_| Kind::Outward,
            classify_call: None,
            guards: Some(WorkGuards::default()),
            hidden: vec![],
            external_tool: None,
            sessions: Box::new(move |key| sessions(key).map(Journal::new)),
        }
    }
    fn kind(&self, tool: &str, args: &str) -> Kind {
        self.classify_call
            .as_ref()
            .map_or_else(|| (self.classify)(tool), |kind| kind(tool, args))
    }
    fn model_for(&self, session: &SessionKey) -> Arc<dyn Model> {
        self.routes
            .as_ref()
            .map_or_else(|| self.model.clone(), |routes| routes.model(session))
    }
    fn summary_for(&self, session: &SessionKey) -> Option<SummaryModel> {
        self.routes.as_ref().map_or_else(
            || self.summary_model.clone(),
            |routes| Some(routes.summary(session)),
        )
    }
    /// Whether summaries have a route of their own.
    fn summarizes(&self) -> bool {
        self.routes.is_some() || self.summary_model.is_some()
    }
    fn window(&self, session: &SessionKey, model: &str) -> Option<u64> {
        self.context_window
            .or_else(|| match &self.routes {
                Some(routes) => routes.window(session, model),
                None => self.known_window.as_ref()?(model),
            })
            .filter(|n| *n > 0)
    }
}
/// Output tokens for a direct private check without its own limit, thinking
/// included.
const PRIVATE_OUTPUT: u32 = 32_768;

#[derive(Clone)]
pub struct Icarus {
    parts: Arc<Parts>,
    health: RunHealth,
    private: Arc<PrivateHost>,
    child: bool,
    /// A child whose instructions are a worker's and not its parent's.
    dedicated: bool,
    /// The program that this child session runs in place of a model.
    script: Option<Arc<str>>,
    /// What programs keep for later ones, shared by a session and its programs.
    shelf: Arc<Mutex<store::Shelf>>,
    /// What the program of this child session was made from.
    origin: store::Origin,
    /// Sources of each task that a child received, in the order of its runs.
    /// The last one is the task it now works on.
    task_sources: Vec<Vec<psys_types::SourceRef>>,
    hands: Option<Arc<dyn Tools>>,
    /// What may be left of the commands of a child's parent.
    above: Option<workers::Left>,
    /// A child's own connection, in place of the parent's.
    link: Option<Link>,
}

#[derive(Clone)]
struct Link {
    name: String,
    connection: crate::children::ChildConnection,
    /// What the parent's connection speaks. A summary may still go there.
    home: Format,
}

impl Icarus {
    pub fn new(parts: Parts) -> Self {
        let private = Arc::new(PrivateHost::new(
            parts
                .private_model
                .clone()
                .unwrap_or_else(|| parts.model.clone()),
            PRIVATE_OUTPUT,
        ));
        let world = parts.world.then_some(Module::CRADLE);
        let health = RunHealth::new(parts.plugs.engines().chain(world.clone()))
            .with_workers(parts.plugs.workers().chain(world));
        Self {
            health,
            child: false,
            dedicated: false,
            above: None,
            script: None,
            shelf: Arc::default(),
            origin: Default::default(),
            task_sources: Vec::new(),
            hands: parts.hands.clone(),
            link: None,
            parts: Arc::new(parts),
            private,
        }
    }
    /// What to record beside the person's words. A child has neither a world
    /// nor a resident of its own.
    fn arrival(&self) -> psys_outlets::store::Arrival {
        let person = !self.child;
        psys_outlets::store::Arrival {
            world_required: Some(person && self.health.required().contains(&Module::CRADLE)),
            world_exchange: person
                && self
                    .parts
                    .plugs
                    .engines()
                    .any(|part| part == Module::CRADLE),
        }
    }
    pub fn private_host(&self) -> &PrivateHost {
        &self.private
    }
    /// The connection that answers this session.
    fn model(&self, session: &SessionKey) -> Arc<dyn Model> {
        match &self.link {
            Some(link) => link.connection.model.clone(),
            None => self.parts.model_for(session),
        }
    }
    fn window(&self, session: &SessionKey, model: &str) -> Option<u64> {
        match &self.link {
            Some(link) => self
                .parts
                .context_window
                .or(link.connection.window)
                .filter(|n| *n > 0),
            None => self.parts.window(session, model),
        }
    }
    pub async fn open(
        &self,
        key: SessionKey,
        opening: Opening,
        how: How,
        first: Option<(String, Delivery)>,
    ) -> Result<Live, Error> {
        self.open_with_health(key, opening, how, first, |_| {})
            .await
    }

    /// Bind required provider failures to this run before any plug can start.
    pub async fn open_with_health(
        &self,
        key: SessionKey,
        opening: Opening,
        how: How,
        first: Option<(String, Delivery)>,
        bind: impl FnOnce(RunHealth),
    ) -> Result<Live, Error> {
        let (tx, rx) = mpsc::unbounded_channel();
        let feed = Feed::new();
        let health = self.health.fresh();
        bind(health.clone());
        let app = Self {
            health: health.clone(),
            shelf: Arc::default(),
            ..self.clone()
        };
        let mut driver = driver::Driver::open(
            app,
            key,
            opening,
            how,
            first,
            feed.clone(),
            Default::default(),
        )
        .await?;
        let workers = driver
            .worker_counts()
            .map(|(module, n)| (module, std::sync::atomic::AtomicU32::new(n)))
            .collect();
        let opened = driver.opened;
        let stop = Arc::new(Mutex::new(driver.stop.clone()));
        let start = driver.publish_open()?;
        let (done, closed) = watch::channel(None);
        tokio::spawn(async move {
            let result = driver.run(rx).await;
            let result = result.and(driver.children.park().await);
            if let Err(err) = &result {
                driver.failure(
                    driver
                        .app
                        .health
                        .cause()
                        .map_or_else(|| err.to_string(), |part| part.cause().into_owned()),
                );
            }
            drop(driver);
            done.send_replace(Some(result));
        });
        Ok(Live {
            workers,
            health,
            tx,
            slots: Arc::new(tokio::sync::Semaphore::new(64)),
            stop,
            feed,
            opened,
            start,
            closed,
        })
    }
}

/// Unread previews kept for a slow or absent reader before the oldest go.
const PREVIEWS: usize = 1024;

/// Entries share one increasing ID. Readers merge the two lists by that ID,
/// so removing a preview never moves a kept event.
#[derive(Default)]
struct Log {
    next: u64,
    /// Everything except previews. Positions are stable.
    kept: Vec<(u64, Event)>,
    previews: VecDeque<(u64, Event)>,
    readers_made: u64,
    /// The next ID each active reader needs, lowest first.
    cursors: BTreeSet<(u64, u64)>,
}
impl Log {
    fn push(&mut self, event: Event) {
        let id = self.next;
        self.next += 1;
        let passing = matches!(
            event.kind,
            EventKind::Text(_)
                | EventKind::ToolProgress { .. }
                | EventKind::ChildActivity { .. }
                | EventKind::TaskStarted { .. }
                | EventKind::TaskEnded { .. }
        );
        if event.seq.is_none() && passing {
            if self.previews.len() == PREVIEWS {
                self.previews.pop_front();
            }
            self.previews.push_back((id, event));
            return;
        }
        // Keep the run that just ended for a caller about to subscribe.
        if self.cursors.is_empty() && matches!(event.kind, EventKind::Ended { .. }) {
            while self
                .previews
                .front()
                .is_some_and(|(_, e)| e.run != event.run)
            {
                self.previews.pop_front();
            }
        }
        self.kept.push((id, event));
    }
    fn release_read(&mut self) {
        // With no reader left, unread previews wait for a reconnect.
        let Some(&(oldest, _)) = self.cursors.first() else {
            return;
        };
        while self.previews.front().is_some_and(|(id, _)| *id < oldest) {
            self.previews.pop_front();
        }
    }
}

/// The last message of a session and how far its run is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Arrival {
    /// The message as it was recorded. Its event is [`Entry::Words`].
    ///
    /// [`Entry::Words`]: psys_types::Entry::Words
    pub item: psys_types::Item,
    pub message: MessageId,
    /// The `seq` of the event that ended the run, once readers can see it.
    pub ended: Option<u64>,
}

/// What a host asks before every message. It follows the journal line by line,
/// so that no answer depends on the length of the conversation.
#[derive(Default)]
struct Latest {
    /// Journal items already read.
    items: usize,
    arrival: Option<Arrival>,
    /// The last note of each name that stands on no other line.
    notes: std::collections::HashMap<String, String>,
}

impl Latest {
    fn follow(&mut self, items: &[psys_types::Item]) {
        use psys_types::Entry;
        for item in items.get(self.items..).unwrap_or_default() {
            match &item.event {
                Entry::Words(message) => {
                    let same = |last: &Arrival| last.item.run == item.run;
                    self.arrival = Some(Arrival {
                        item: item.clone(),
                        message: message.id,
                        ended: self.arrival.take().filter(same).and_then(|last| last.ended),
                    });
                }
                Entry::Note(name, note) if note.from.is_empty() => {
                    self.notes.insert(name.clone(), note.text.clone());
                }
                _ => {}
            }
        }
        self.items = items.len();
    }

    fn see(&mut self, event: &Event) {
        if matches!(event.kind, EventKind::Ended { .. })
            && let Some(last) = &mut self.arrival
            && last.item.run == event.run
        {
            last.ended = last.ended.or(event.seq);
        }
    }
}

#[derive(Clone)]
struct Feed {
    latest: Arc<Mutex<Latest>>,
    log: Arc<Mutex<Log>>,
    changed: watch::Sender<()>,
    parent: Option<Arc<Parent>>,
}
/// Where a child reports its model calls and the names of its tools. The
/// parent's readers see nothing else of it.
struct Parent {
    feed: Feed,
    /// The parent's run that waits for this child.
    run: RunId,
    /// The parent's call that started this child.
    call_id: String,
    child: SessionKey,
}
impl Feed {
    fn new() -> Self {
        Self {
            latest: Arc::default(),
            log: Arc::default(),
            changed: watch::channel(()).0,
            parent: None,
        }
    }
    /// For a child session, whose own events nobody can subscribe to.
    fn child(&self, run: RunId, call_id: String, child: SessionKey) -> Self {
        Self {
            parent: Some(Arc::new(Parent {
                feed: self.clone(),
                run,
                call_id,
                child,
            })),
            ..Self::new()
        }
    }
    fn push(&self, e: Event) {
        if self.parent.is_some() {
            return;
        }
        self.latest.lock().expect("latest lines").see(&e);
        self.log.lock().expect("event log").push(e);
        self.changed.send_replace(());
    }
    /// Read the lines that came since the last call.
    fn follow(&self, items: &[psys_types::Item]) {
        if self.parent.is_none() {
            self.latest.lock().expect("latest lines").follow(items);
        }
    }
    fn transient(&self, run: RunId, kind: EventKind) {
        self.push(Event {
            run,
            seq: None,
            kind,
        })
    }
}
pub struct Events {
    log: Arc<Mutex<Log>>,
    reader: u64,
    /// The next entry ID to read, also registered in the log's cursors.
    cursor: u64,
    /// The next position to read among the kept events.
    index: usize,
    skip: std::ops::Range<usize>,
    changed: watch::Receiver<()>,
    closed: watch::Receiver<Option<Result<(), Error>>>,
}
impl Events {
    fn take(&mut self) -> Option<Event> {
        if self.skip.contains(&self.index) {
            self.index = self.skip.end;
        }
        let mut log = self.log.lock().expect("event log");
        let kept = log.kept.get(self.index);
        let unread = log.previews.partition_point(|(id, _)| *id < self.cursor);
        let preview = log.previews.get(unread);
        let (id, event) = match (kept, preview) {
            (Some(kept), Some(preview)) if preview.0 < kept.0 => preview,
            (Some(kept), _) => {
                self.index += 1;
                kept
            }
            (None, preview) => preview?,
        };
        let (next, event) = (id + 1, event.clone());
        log.cursors.remove(&(self.cursor, self.reader));
        log.cursors.insert((next, self.reader));
        self.cursor = next;
        log.release_read();
        Some(event)
    }
    pub async fn recv(&mut self) -> Option<Event> {
        loop {
            self.changed.borrow_and_update();
            // Read this first. The writer's last events precede its close.
            let closed = self.closed.borrow().is_some();
            if let Some(event) = self.take() {
                return Some(event);
            }
            if closed {
                return None;
            }
            tokio::select! {_ = self.changed.changed()=>{}, result=self.closed.changed()=>{if result.is_err(){return None}}}
        }
    }
}
impl Drop for Events {
    fn drop(&mut self) {
        // Panicking here during an unwind would abort the process.
        if let Ok(mut log) = self.log.lock() {
            log.cursors.remove(&(self.cursor, self.reader));
            log.release_read();
        }
    }
}

type Reply<T> = oneshot::Sender<Result<T, Error>>;
// Keep normal requests bounded even if their callers drop the reply.
// Stops share the same FIFO but never wait for a free request slot.
type Queued = (Command, Option<tokio::sync::OwnedSemaphorePermit>);

#[derive(Default)]
struct StopSignal {
    token: psys_types::Cancel,
    children: Mutex<Vec<std::sync::Weak<Self>>>,
}

impl StopSignal {
    // Each child can stop independently. A parent's stop must reach all
    // open workers before the writer can block on its first stop append.
    fn child(&self) -> Arc<Self> {
        let child = Arc::new(Self::default());
        let mut children = self.children.lock().expect("child signals");
        if self.token.is_cancelled() {
            child.token.cancel();
        } else {
            children.retain(|signal| signal.strong_count() > 0);
            children.push(Arc::downgrade(&child));
        }
        child
    }

    fn cancel(&self) {
        self.token.cancel();
        let children = std::mem::take(&mut *self.children.lock().expect("child signals"));
        for child in children.into_iter().filter_map(|signal| signal.upgrade()) {
            child.token.cancel();
        }
    }
}

enum Command {
    Resume(Reply<Status>),
    Worker(Module, bool, Reply<u32>),
    Say(
        String,
        Vec<Attachment>,
        Delivery,
        Option<Speaker>,
        Reply<MessageId>,
    ),
    Answer(QuestionId, Decision, Reply<Status>),
    Stop(Arc<StopSignal>, Reply<Stopped>),
    StopChild(String, Reply<Status>),
    Close,
    TakeBack(MessageId, Reply<Status>),
    Forget(psys_types::SourceRef, Reply<()>),
    Note(String, Note, Reply<()>),
    Shorten(String, Reply<()>),
    Compact(String, Reply<()>),
    Model(Format, String, String, Option<Json>, Reply<()>),
}
#[derive(Clone)]
pub struct Live {
    workers: Arc<[(Module, std::sync::atomic::AtomicU32)]>,
    health: RunHealth,
    tx: mpsc::UnboundedSender<Queued>,
    slots: Arc<tokio::sync::Semaphore>,
    stop: Arc<Mutex<Arc<StopSignal>>>,
    feed: Feed,
    opened: u64,
    start: usize,
    closed: watch::Receiver<Option<Result<(), Error>>>,
}
impl Live {
    pub const WORKER_FAILURE_LIMIT: u32 = 3;

    pub fn pending_repair(&self, module: Module) -> bool {
        self.workers.iter().any(|(part, n)| {
            *part == module
                && n.load(std::sync::atomic::Ordering::Acquire) >= Self::WORKER_FAILURE_LIMIT
        })
    }

    pub fn health(&self) -> RunHealth {
        self.health.clone()
    }

    /// An engine declared with a worker has one that reports here. On exhaustion close the
    /// release gate immediately, even when the writer is preparing an action.
    /// The writer then records the terminal count before it parks.
    pub async fn worker_progress(
        &self,
        module: Module,
        outcome: Result<(), Module>,
    ) -> Result<u32, Error> {
        use std::sync::atomic::Ordering;
        let (_, count) = self
            .workers
            .iter()
            .find(|(part, _)| *part == module)
            .ok_or(Error::Invalid("inactive background worker"))?;
        let success = outcome.is_ok();
        if let Err(cause) = outcome
            && count.load(Ordering::Acquire) >= Self::WORKER_FAILURE_LIMIT - 1
        {
            count.store(Self::WORKER_FAILURE_LIMIT, Ordering::Release);
            let cause = if self.health.required().contains(&cause) {
                cause
            } else {
                module.clone()
            };
            self.health.halt(cause, Some(module));
            return Ok(Self::WORKER_FAILURE_LIMIT);
        }
        let n = self
            .request(|reply| Command::Worker(module, success, reply))
            .await?;
        count.store(n, Ordering::Release);
        Ok(n)
    }

    pub fn opened_at(&self) -> u64 {
        self.opened
    }

    /// The last message of this session. This reads no journal, and a message
    /// that [`Self::say`] returned is in it.
    pub fn arrival(&self) -> Option<Arrival> {
        let latest = self.feed.latest.lock().expect("latest lines");
        latest.arrival.clone()
    }

    /// The last note of this name that names no source, as it was recorded.
    /// This reads no journal either.
    pub fn last_note(&self, name: &str) -> Option<String> {
        let latest = self.feed.latest.lock().expect("latest lines");
        latest.notes.get(name).cloned()
    }
    /// Register under the caller's lock so no preview is released between
    /// choosing the cursor and holding it.
    fn subscribe(
        &self,
        log: &mut Log,
        cursor: u64,
        index: usize,
        skip: std::ops::Range<usize>,
    ) -> Events {
        let reader = log.readers_made;
        log.readers_made += 1;
        log.cursors.insert((cursor, reader));
        Events {
            log: self.feed.log.clone(),
            reader,
            cursor,
            index,
            skip,
            changed: self.feed.changed.subscribe(),
            closed: self.closed.clone(),
        }
    }
    pub fn events(&self) -> Events {
        let mut log = self.feed.log.lock().expect("event log");
        self.subscribe(&mut log, 0, self.start, 0..0)
    }
    pub fn events_after(&self, seq: u64) -> Events {
        let mut log = self.feed.log.lock().expect("event log");
        // publish_open appends outstanding questions after the history for
        // events(). Their original journal positions already cover replay.
        let mut reminders = log
            .kept
            .iter()
            .enumerate()
            .skip(self.start)
            .filter(|(_, (_, e))| e.seq.is_some_and(|n| n <= self.opened))
            .map(|(i, _)| i);
        let skip = match reminders.next() {
            Some(first) => first..reminders.next_back().unwrap_or(first) + 1,
            None => 0..0,
        };
        let last = log
            .kept
            .iter()
            .enumerate()
            .rposition(|(i, (_, e))| !skip.contains(&i) && e.seq.is_some_and(|n| n <= seq));
        let (cursor, index) = last.map_or((0, 0), |i| (log.kept[i].0 + 1, i + 1));
        self.subscribe(&mut log, cursor, index, skip)
    }
    async fn request<T>(&self, build: impl FnOnce(Reply<T>) -> Command) -> Result<T, Error> {
        let (send, recv) = oneshot::channel();
        let slot = self
            .slots
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| Error::Closed)?;
        self.tx
            .send((build(send), Some(slot)))
            .map_err(|_| Error::Closed)?;
        recv.await.map_err(|_| Error::Closed)?
    }
    /// Release deferred recovery once. Returns Late if there is no deferred run.
    /// Taken acknowledges the decision. Observe events for the outcome.
    pub async fn resume(&self) -> Result<Status, Error> {
        self.request(Command::Resume).await
    }
    pub async fn say(
        &self,
        text: impl Into<String>,
        delivery: Delivery,
    ) -> Result<MessageId, Error> {
        self.say_with(text, vec![], delivery, None).await
    }
    /// Say something about files. If the current model cannot read one of
    /// them, or a request could not hold them, nothing is saved or recorded
    /// and `Error::Files` names the reason for the person. `speaker` names
    /// who wrote it in a chat that several people share.
    ///
    /// # Errors
    /// Also fails as [`Self::say`] does.
    pub async fn say_with(
        &self,
        text: impl Into<String>,
        files: Vec<Attachment>,
        delivery: Delivery,
        speaker: Option<Speaker>,
    ) -> Result<MessageId, Error> {
        self.request(|reply| Command::Say(text.into(), files, delivery, speaker, reply))
            .await
    }
    pub async fn answer(&self, id: QuestionId, decision: Decision) -> Result<Status, Error> {
        self.request(|reply| Command::Answer(id, decision, reply))
            .await
    }
    /// Withdraw at the seat first, then record the source revision in this session.
    /// Repeat on reopen if completion was uncertain.
    pub async fn forget(&self, source: psys_types::SourceRef) -> Result<(), Error> {
        // Like a stop, a withdrawal must reach a waiting model call even
        // when ordinary commands are using every slot.
        let (send, recv) = oneshot::channel();
        self.tx
            .send((Command::Forget(source, send), None))
            .map_err(|_| Error::Closed)?;
        recv.await.map_err(|_| Error::Closed)?
    }
    pub async fn take_back(&self, id: MessageId) -> Result<Status, Error> {
        self.request(|reply| Command::TakeBack(id, reply)).await
    }
    pub async fn stop(&self) -> Result<Stopped, Error> {
        // No await between signalling the whole tree and enqueueing its stop.
        // Dropping the reply cannot strand the writer on a cancelled signal.
        let (send, recv) = oneshot::channel();
        {
            let mut signal = self.stop.lock().expect("stop signal");
            std::mem::take(&mut *signal).cancel();
            self.tx
                .send((Command::Stop(signal.clone(), send), None))
                .map_err(|_| Error::Closed)?;
        }
        recv.await.map_err(|_| Error::Closed)?
    }
    /// Stop one worker by its session name and leave the parent running. The
    /// parent receives the worker's end as cut once its processes are gone.
    /// `Late` means no such worker is running.
    pub async fn stop_child(&self, session: impl Into<String>) -> Result<Status, Error> {
        self.request(|reply| Command::StopChild(session.into(), reply))
            .await
    }
    pub async fn add_note(&self, plug: String, note: Note) -> Result<(), Error> {
        self.request(|reply| Command::Note(plug, note, reply)).await
    }
    pub async fn shorten(&self, words: String) -> Result<(), Error> {
        self.request(|reply| Command::Shorten(words, reply)).await
    }
    /// Have the model summarize the earlier exchanges before it answers the next
    /// message, whatever the size of the conversation. `focus` says what the
    /// summary must keep. A request that finds nothing to shorten goes out whole.
    pub async fn compact_next(&self, focus: String) -> Result<(), Error> {
        self.request(|reply| Command::Compact(focus, reply)).await
    }
    pub async fn change_model(
        &self,
        format: Format,
        model: String,
        effort: String,
        thinking: Option<Json>,
    ) -> Result<(), Error> {
        self.request(|reply| Command::Model(format, model, effort, thinking, reply))
            .await
    }
    pub async fn close(&self) -> Result<(), Error> {
        let mut closed = self.closed.clone();
        let _ = self.tx.send((Command::Close, None));
        let end = closed
            .wait_for(Option::is_some)
            .await
            .map_err(|_| Error::Closed)?;
        end.clone().unwrap_or(Err(Error::Closed))
    }
}
