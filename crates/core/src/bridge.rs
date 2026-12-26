// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The live driver owns the writer. Only its public feed and visible history reach the pipe.
use crate::guides::Snapshot;
use crate::program::{Connection, Failure};
use crate::protocol::{self, Event, QuestionReason, Request, Role, VisibleMessage};
use crate::session::Input;
use psyche_record::Sessions;
use psyche_runtime::{Decision, Error, EventKind, Live, Reason, Status, Stopped};
use psyche_types::{At, Block, Delivery, Entry, Item, MessageId, QuestionId, RunId, SessionKey};
use std::collections::HashMap;
use std::io;
use std::sync::mpsc::{SyncSender, TrySendError};
use tokio::runtime::Runtime;
use tokio::task::JoinHandle;

/// Owns the live writer and its event reader for one CLI invocation.
pub struct Bridge {
    interrupted: Option<crate::signals::Interrupted>,
    live: Live,
    journal: Journal,
    pump: JoinHandle<()>,
    rt: Runtime,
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

    fn latest(&self) -> Result<Option<(RunId, MessageId)>, Error> {
        Ok(self
            .history()?
            .into_iter()
            .rev()
            .find_map(|item| match item.event {
                Entry::Words(m) => Some((item.run, m.id)),
                _ => None,
            }))
    }

    fn active(&self, live: &Live, through: u64) -> Result<Option<String>, Error> {
        let Some((run, _)) = self.latest()? else {
            return Ok(None);
        };
        let ended = snapshot(live).any(|e| {
            e.run == run
                && e.seq.is_some_and(|n| n <= through)
                && matches!(e.kind, EventKind::Ended { .. })
        });
        Ok((!ended).then(|| run.0.to_string()))
    }

    fn tool(&self, event: &psyche_runtime::Event, call: &str) -> Result<String, Error> {
        for item in self.history()?.into_iter().rev() {
            if item.run == event.run
                && Some(item.seq) < event.seq
                && let Entry::Answer { answer, .. } = item.event
            {
                for block in answer.blocks {
                    if let Block::Call { id, tool, .. } = block
                        && id == call
                    {
                        return Ok(tool);
                    }
                }
            }
        }
        Err(Error::Invalid("missing tool proposal"))
    }
}

struct Projection {
    journal: Journal,
    questions: HashMap<(RunId, QuestionId), (u64, u64)>,
}

impl Projection {
    fn project(&mut self, event: psyche_runtime::Event) -> Result<Option<Event>, Error> {
        let run = event.run.0.to_string();
        let seq = event.seq.unwrap_or_default();
        Ok(Some(match event.kind {
            EventKind::Text(text) => Event::Text { run, text },
            EventKind::ToolStarted { call_id, call, .. } => Event::ToolStarted {
                seq,
                run,
                call: call_id,
                tool: call.tool,
            },
            EventKind::ToolEnded { ref call_id, how } => Event::ToolEnded {
                seq,
                run,
                tool: self.journal.tool(&event, call_id)?,
                call: call_id.clone(),
                outcome: how,
            },
            EventKind::Question {
                id,
                call_id,
                call,
                proposed,
                reason,
            } => {
                let (act, revision) = (call.act.id, call.act.rev);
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
                    reason: match reason {
                        Reason::Unknown => QuestionReason::Unknown,
                        Reason::Permission => QuestionReason::Permission,
                    },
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
            EventKind::Shortened { reason } => Event::Shortened { seq, reason },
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
                _ => Event::Error {
                    id: None,
                    run: Some(run),
                    code: "runtime".into(),
                    cause: why,
                },
            },
            // Failure can precede a retry. Only Ended confirms a terminal outcome.
            EventKind::Failure(_) | EventKind::Unread { .. } | EventKind::ToolOutput { .. } => {
                return Ok(None);
            }
        }))
    }
}

// A replay is a snapshot. Never wait for another live event to complete it.
fn snapshot(live: &Live) -> impl Iterator<Item = psyche_runtime::Event> {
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
    /// Announce the committed opening before starting the independent reader.
    ///
    /// # Errors
    /// Returns a failure if the opening cannot be read or delivered.
    pub fn new(
        rt: Runtime,
        live: Live,
        db: Sessions,
        key: SessionKey,
        events: SyncSender<Input>,
        (resumed, first): (bool, bool),
        interrupted: Option<crate::signals::Interrupted>,
    ) -> Result<Self, Failure> {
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
            if first {
                let (run, message) = journal
                    .latest()
                    .map_err(io::Error::other)?
                    .ok_or(io::ErrorKind::InvalidData)?;
                announce(Event::Accepted {
                    id: 1,
                    run: run.0.to_string(),
                    message: message.0.to_string(),
                })?;
                return Ok(Some(run));
            } else if resumed
                && let Some(run) = journal
                    .active(&live, live.opened_at())
                    .map_err(io::Error::other)?
            {
                announce(Event::Status {
                    id: 0,
                    run: Some(run),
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
        let mut projection = Projection {
            journal: journal.clone(),
            questions: HashMap::new(),
        };
        let mut stream = live.events();
        let pump = rt.spawn(async move {
            loop {
                let mut input = if let Some(event) = stream.recv().await {
                    // Revival may also have settled a stop from a previous run.
                    if accepted.is_some_and(|run| run != event.run) {
                        continue;
                    }
                    let projected = if matches!(event.kind, EventKind::ToolEnded { .. }) {
                        tokio::task::block_in_place(|| projection.project(event))
                    } else {
                        projection.project(event)
                    };
                    match projected {
                        Ok(Some(event)) => Input::live(event),
                        Ok(None) => continue,
                        Err(_) => Input::Disconnected,
                    }
                } else {
                    Input::Disconnected
                };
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
        });
        Ok(Self {
            interrupted,
            rt,
            live,
            journal,
            pump,
        })
    }

    async fn request(&self, request: Request) -> Result<Vec<Event>, Error> {
        let id = request.id();
        Ok(vec![match request {
            Request::Prompt { text, .. } => self.say(id, text, Delivery::Immediate).await?,
            Request::Words { text, when, .. } => self.say(id, text, when.into()).await?,
            Request::TakeBack { message, .. } => {
                let number = message
                    .parse()
                    .map_err(|_| Error::Invalid("invalid message"))?;
                if self.live.take_back(MessageId(number)).await? == Status::Late {
                    return Err(Error::Invalid("message already sent"));
                }
                Event::TakenBack { id }
            }
            // Controller::check has matched the run, act and revision. The driver
            // checks the durable question again at the instant of the decision.
            Request::Decision {
                permission, allow, ..
            } => {
                let number = permission
                    .parse()
                    .map_err(|_| Error::Invalid("invalid permission"))?;
                let decision = if allow { Decision::Yes } else { Decision::No };
                let taken = self.live.answer(QuestionId(number), decision).await? == Status::Taken;
                Event::Decision { id, taken }
            }
            Request::Stop { run, .. } => match self.live.stop().await? {
                Stopped::Stopped => return Ok(Vec::new()),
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
            Request::Status { .. } => Event::Status {
                id,
                run: self.journal.active(&self.live, u64::MAX)?,
            },
            Request::History { .. } => Event::History {
                id,
                messages: self
                    .journal
                    .history()?
                    .into_iter()
                    .filter_map(visible)
                    .collect(),
            },
            Request::Shorten { words, .. } => {
                self.live.shorten(words).await?;
                return Ok(Vec::new());
            }
            Request::Replay { after, .. } => {
                let mut projection = Projection {
                    journal: self.journal.clone(),
                    questions: HashMap::new(),
                };
                let mut events = Vec::new();
                for event in snapshot(&self.live) {
                    let Some(seq) = event.seq else { continue };
                    if (seq > after || matches!(event.kind, EventKind::Question { .. }))
                        && let Some(public) = projection.project(event)?
                        && seq > after
                    {
                        events.push(public);
                    }
                }
                events.push(Event::Replayed { id });
                return Ok(events);
            }
            Request::ChangeModel { model, .. } => {
                let config = crate::config::model(Some(&model)).map_err(Error::Invalid)?;
                self.live
                    .change_model(config.format, model, String::new(), None)
                    .await?;
                Event::ModelChanged { id }
            }
            Request::Close { .. } => Event::Closed { id },
        }])
    }

    async fn say(&self, id: u64, text: String, delivery: Delivery) -> Result<Event, Error> {
        let message = self.live.say(text, delivery).await?;
        let (run, _) = self
            .journal
            .latest()?
            .filter(|(_, m)| *m == message)
            .ok_or(Error::Invalid("missing arrival"))?;
        Ok(Event::Accepted {
            id,
            run: run.0.to_string(),
            message: message.0.to_string(),
        })
    }
}

fn visible(item: Item) -> Option<VisibleMessage> {
    let (role, text) = match item.event {
        Entry::Words(message) => (Role::User, message.text),
        Entry::Note(_, note) => (Role::User, note.text),
        Entry::Answer { answer, .. } => {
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
            (Role::Assistant, text)
        }
        _ => return None,
    };
    Some(VisibleMessage { role, text })
}

impl Connection for Bridge {
    fn opened_at(&self) -> u64 {
        self.live.opened_at()
    }

    fn send(&mut self, request: Request) -> io::Result<Vec<Event>> {
        let id = request.id();
        match self.rt.block_on(self.request(request)) {
            Ok(events) => Ok(events),
            Err(Error::Closed) => Err(io::ErrorKind::BrokenPipe.into()),
            Err(error) => Ok(vec![Event::Error {
                id: Some(id),
                run: None,
                code: "invalid".into(),
                cause: match error {
                    Error::Busy => "A run is in progress.",
                    Error::Invalid(reason) => reason,
                    _ => "Runtime rejected the request.",
                }
                .into(),
            }]),
        }
    }

    fn add_note(&mut self, note: String, _guides: &Snapshot) -> io::Result<()> {
        self.rt
            .block_on(
                self.live
                    .add_note("folder".into(), crate::input::guide_note(note)),
            )
            .map_err(io::Error::other)
    }

    fn close(self) -> io::Result<()> {
        self.pump.abort();
        if self
            .interrupted
            .is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Acquire))
        {
            self.rt
                .block_on(crate::signals::confirm(|| self.live.stop()))?;
        }
        let result = self.rt.block_on(self.live.close());
        if let Err(error) = self.rt.block_on(self.pump)
            && !error.is_cancelled()
        {
            return Err(io::Error::other(error));
        }
        result.map_err(io::Error::other)
    }
}
