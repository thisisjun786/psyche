// SPDX-License-Identifier: MIT
//! Concurrent handles to a single journal writer per session.
mod actions;
mod child;
mod collection;
mod commands;
mod delegation;
pub use delegation::{ChildCarry, ChildHands, delegate_tool};
mod compact;
mod driver;
mod events;
mod forget;
mod journal;
pub use forget::SessionSeat;
use journal::Journal;
mod model;
mod opening;
mod replay;
mod risk;
mod stream;
pub(crate) use stream::visible;
mod workers;
use crate::host::{dispatch::Dispatcher, private::PrivateHost};
pub use events::{Event, EventKind, Reason};
use psyche_outlets::{
    BoxFuture, Store,
    commit::Commit,
    model::Model,
    store::{Opened, StoreError, Writer},
};
use psyche_permission::Gate;
use psyche_record::tools::Tools;
use psyche_types::{
    Act, Delivery, Format, Json, Kind, MessageId, Note, Opening, QuestionId, RunId, SessionKey,
};
use std::sync::{Arc, Mutex};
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
    Closed,
    Busy,
    Invalid(&'static str),
    Failure(String),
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
            Host::Record(error) => Self::Store(error),
            Host::AmbiguousNoteNames => Self::Failure("AmbiguousNoteNames".into()),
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
impl Error {
    /// The next request cannot be sent until its sources can be checked.
    pub const SOURCE_CHECK_FAILED: &str = "cannot check sources in engine storage";

    // The session factory can fail before a Session exists. Use the journal's
    // text policy here too, before an error leaves the runtime.
    fn masked(mut self, hidden: &[String]) -> Self {
        use psyche_types::{Answer, Block};
        if let Self::Failure(text) | Self::Store(StoreError::Unsure(text)) = &mut self {
            let answer = Answer {
                blocks: vec![Block::Text(std::mem::take(text))],
                end: None,
                native_stop: None,
            };
            *text = match psyche_record::mask_answer(&answer, hidden)
                .and_then(|(mut answer, _)| answer.blocks.pop())
            {
                Some(Block::Text(safe)) => safe,
                _ => "The error details contained private data.".into(),
            };
        }
        self
    }
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Exists => f.write_str("The session already exists."),
            Self::Missing => f.write_str("The session does not exist."),
            Self::Setting(name) => write!(f, "The saved session has a different value for {name}."),
            Self::Closed => f.write_str("The session is closed."),
            Self::Busy => f.write_str("The session is still working."),
            Self::Invalid(reason) => write!(f, "The session cannot continue because of {reason}."),
            Self::Failure(text) if text == "AmbiguousNoteNames" => {
                f.write_str("Two note sources have the same name after masking.")
            }
            Self::Failure(text) => f.write_str(text),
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

type Sessions = dyn Fn(&SessionKey) -> Result<Journal, StoreError> + Send + Sync;
pub struct Parts {
    pub model: Arc<dyn Model>,
    /// Total context tokens for the assembled model. None waits for a length refusal.
    pub context_window: Option<u64>,
    pub gate: Gate,
    pub hands: Option<Arc<dyn Tools>>,
    /// Create a fresh adapter bound to this child's key and restricted root.
    pub child_hands: Option<Arc<ChildHands>>,
    /// Tools a child may be given at all. The runtime still removes delegate
    /// and narrows by the parent's grant and the call.
    pub child_tools: fn(&str) -> bool,
    /// Asked once a delegation is approved. The answer is recorded with the child and comes back unread in
    /// `ChildIn::carry`. A delegation whose answer holds a hidden value is blocked, since it could not be kept whole.
    pub child_carry: Option<Arc<ChildCarry>>,
    pub plugs: Dispatcher,
    pub seat: Option<Arc<dyn SessionSeat>>,
    pub classify: fn(&str) -> Kind,
    pub hidden: Vec<String>,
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
            context_window: None,
            gate,
            hands: None,
            child_hands: None,
            child_tools: |_| true,
            child_carry: None,
            plugs: Dispatcher::new(Default::default()).expect("empty assembly"),
            seat: None,
            classify: |_| Kind::Outward,
            hidden: vec![],
            sessions: Box::new(move |key| sessions(key).map(Journal::new)),
        }
    }
}
#[derive(Clone)]
pub struct Icarus {
    parts: Arc<Parts>,
    private: Arc<PrivateHost>,
    child: bool,
    task_sources: Vec<psyche_types::SourceRef>,
    hands: Option<Arc<dyn Tools>>,
}
impl Icarus {
    pub fn new(parts: Parts) -> Self {
        let private = Arc::new(PrivateHost::new(parts.model.clone(), 4096));
        Self {
            child: false,
            task_sources: Vec::new(),
            hands: parts.hands.clone(),
            parts: Arc::new(parts),
            private,
        }
    }
    pub fn private_host(&self) -> &PrivateHost {
        &self.private
    }
    pub async fn open(
        &self,
        key: SessionKey,
        opening: Opening,
        how: How,
        first: Option<(String, Delivery)>,
    ) -> Result<Live, Error> {
        let (tx, rx) = mpsc::channel(64);
        let feed = Feed::new();
        let mut driver = driver::Driver::open(self.clone(), key, opening, how, first, feed.clone())
            .await
            .map_err(|e| e.masked(&self.parts.hidden))?;
        let opened = driver.opened;
        let start = driver
            .publish_open()
            .map_err(|e| e.masked(&self.parts.hidden))?;
        let (done, closed) = watch::channel(None);
        tokio::spawn(async move {
            let result = driver.run(rx).await;
            let result = result
                .and(driver.children.park().await)
                .map_err(|e| e.masked(&driver.app.parts.hidden));
            if let Err(err) = &result {
                driver.failure(err.to_string());
            }
            drop(driver);
            done.send_replace(Some(result));
        });
        Ok(Live {
            hidden: self.parts.hidden.clone().into(),
            tx,
            feed,
            opened,
            start,
            closed,
        })
    }
}

#[derive(Clone)]
struct Feed {
    entries: Arc<Mutex<Vec<Event>>>,
    version: watch::Sender<usize>,
}
impl Feed {
    fn new() -> Self {
        Self {
            entries: Arc::default(),
            version: watch::channel(0).0,
        }
    }
    fn push(&self, e: Event) {
        let mut log = self.entries.lock().expect("event log");
        log.push(e);
        self.version.send_replace(log.len());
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
    entries: Arc<Mutex<Vec<Event>>>,
    index: usize,
    skip: std::ops::Range<usize>,
    version: watch::Receiver<usize>,
    closed: watch::Receiver<Option<Result<(), Error>>>,
}
impl Events {
    pub async fn recv(&mut self) -> Option<Event> {
        loop {
            self.version.borrow_and_update();
            if self.skip.contains(&self.index) {
                self.index = self.skip.end;
            }
            if let Some(e) = self
                .entries
                .lock()
                .expect("event log")
                .get(self.index)
                .cloned()
            {
                self.index += 1;
                return Some(e);
            }
            if self.closed.borrow().is_some() {
                return None;
            }
            tokio::select! {_ = self.version.changed()=>{}, result=self.closed.changed()=>{if result.is_err(){return None}}}
        }
    }
}

type Reply<T> = oneshot::Sender<Result<T, Error>>;
enum Command {
    Say(String, Delivery, Reply<MessageId>),
    Answer(QuestionId, Decision, Reply<Status>),
    Stop(Reply<Stopped>),
    Close,
    TakeBack(MessageId, Reply<Status>),
    Forget(psyche_types::SourceRef, Reply<()>),
    Note(String, Note, Reply<()>),
    Shorten(String, Reply<()>),
    Model(Format, String, String, Option<Json>, Reply<()>),
}
#[derive(Clone)]
pub struct Live {
    hidden: Arc<[String]>,
    tx: mpsc::Sender<Command>,
    feed: Feed,
    opened: u64,
    start: usize,
    closed: watch::Receiver<Option<Result<(), Error>>>,
}
impl Live {
    pub fn opened_at(&self) -> u64 {
        self.opened
    }
    fn subscribe(&self, index: usize) -> Events {
        Events {
            entries: self.feed.entries.clone(),
            index,
            skip: 0..0,
            version: self.feed.version.subscribe(),
            closed: self.closed.clone(),
        }
    }
    pub fn events(&self) -> Events {
        self.subscribe(self.start)
    }
    pub fn events_after(&self, seq: u64) -> Events {
        let log = self.feed.entries.lock().expect("event log");
        // publish_open appends outstanding questions after the history for
        // events(). Their original journal positions already cover replay.
        let mut reminders = log
            .iter()
            .enumerate()
            .skip(self.start)
            .filter(|(_, e)| e.seq.is_some_and(|n| n <= self.opened))
            .map(|(i, _)| i);
        let skip = match reminders.next() {
            Some(first) => first..reminders.next_back().unwrap_or(first) + 1,
            None => 0..0,
        };
        let index = log
            .iter()
            .enumerate()
            .rposition(|(i, e)| !skip.contains(&i) && e.seq.is_some_and(|n| n <= seq))
            .map_or(0, |i| i + 1);
        let mut events = self.subscribe(index);
        events.skip = skip;
        events
    }
    async fn request<T>(&self, build: impl FnOnce(Reply<T>) -> Command) -> Result<T, Error> {
        let (send, recv) = oneshot::channel();
        self.tx.send(build(send)).await.map_err(|_| Error::Closed)?;
        recv.await
            .map_err(|_| Error::Closed)?
            .map_err(|e| e.masked(&self.hidden))
    }
    pub async fn say(
        &self,
        text: impl Into<String>,
        delivery: Delivery,
    ) -> Result<MessageId, Error> {
        self.request(|reply| Command::Say(text.into(), delivery, reply))
            .await
    }
    pub async fn answer(&self, id: QuestionId, decision: Decision) -> Result<Status, Error> {
        self.request(|reply| Command::Answer(id, decision, reply))
            .await
    }
    /// Withdraw at the seat first, then record the source revision in this session.
    /// Repeat on reopen if completion was uncertain.
    pub async fn forget(&self, source: psyche_types::SourceRef) -> Result<(), Error> {
        self.request(|r| Command::Forget(source, r)).await
    }
    pub async fn take_back(&self, id: MessageId) -> Result<Status, Error> {
        self.request(|reply| Command::TakeBack(id, reply)).await
    }
    pub async fn stop(&self) -> Result<Stopped, Error> {
        self.request(Command::Stop).await
    }
    pub async fn add_note(&self, plug: String, note: Note) -> Result<(), Error> {
        self.request(|reply| Command::Note(plug, note, reply)).await
    }
    pub async fn shorten(&self, words: String) -> Result<(), Error> {
        self.request(|reply| Command::Shorten(words, reply)).await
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
        let _ = self.tx.send(Command::Close).await;
        let end = closed
            .wait_for(Option::is_some)
            .await
            .map_err(|_| Error::Closed)?;
        end.clone().unwrap_or(Err(Error::Closed))
    }
}
