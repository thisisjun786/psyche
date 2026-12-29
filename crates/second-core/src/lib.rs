// SPDX-License-Identifier: MIT
#![forbid(unsafe_code)]
#![doc = include_str!("../README.md")]

pub mod notebook;
pub mod tide;

mod step;

use notebook::Notebook;
use psyche_kit::{
    Report, assembly,
    background::Background,
    engines::{Engine, Engines, Kinds},
    exclusions::Exclusions,
    forget, hands,
    seat::CoreSeat,
};
use psyche_outlets::{
    model::{Instructions, Model},
    outlets::{Plugs, Required},
    store::StoreError,
};
use psyche_record::{Entries, Sessions};
use psyche_runtime::{
    EventKind, How, Icarus, Live, Module, Parts,
    drive::seat::FileSeat,
    host::{dispatch::Dispatcher, private::PrivateHost},
};
use psyche_types::{
    ChildGrant, Delivery, Entry, Format, Lane, Limits, MessageId, Opening, Owner, RunId, SessionKey,
};
use std::{path::Path, sync::Arc};
use tide::Tide;

/// What this product says to the person when something goes wrong.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure(pub String);

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Failure {}

fn failure(cause: impl std::fmt::Display) -> Failure {
    Failure(cause.to_string())
}

/// The model answers of one turn, and what the core did not keep of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reply {
    pub answer: String,
    pub notice: Option<String>,
}

/// Settings a caller chooses. Everything else is this product's own policy.
pub struct Settings {
    pub model: String,
    /// Credentials that must never reach the journal or an error text.
    pub hidden: Vec<String>,
    /// When the harbour turns, in Unix milliseconds.
    pub turns: Vec<u64>,
    pub report: Report,
}

/// Which engine may write what, and which part of a run stops with it.
///
/// # Panics
/// Never. The two names differ.
#[must_use]
pub fn engines() -> Engines {
    let engine = |name, module: &'static str, kinds| Engine {
        name,
        module: Module::Engine(module.into()),
        kinds,
    };
    Engines::new(vec![
        engine(
            notebook::NAME,
            "Notebook",
            &[Kinds::Exact(notebook::FACT)] as &[_],
        ),
        engine(tide::NAME, "Tide", &[Kinds::Exact(tide::TURN)]),
    ])
    .expect("two different engines")
}

/// One open conversation with a required memory and a required world.
pub struct Core {
    rt: tokio::runtime::Runtime,
    live: Live,
    events: psyche_runtime::Events,
    background: Background,
    exclusions: Exclusions,
    sessions: Sessions,
    notebook: Notebook,
    key: SessionKey,
}

impl Core {
    /// Open or resume `name` below `dir`.
    ///
    /// # Errors
    /// Fails if storage, the privacy rules or a required engine is unavailable.
    pub fn open(
        dir: &Path,
        name: &str,
        model: Arc<dyn Model>,
        settings: Settings,
    ) -> Result<Self, Failure> {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(failure)?;
        let owner =
            Owner::new("harbour", "keeper", "log").ok_or(Failure("invalid owner".into()))?;
        let key = SessionKey {
            owner: owner.clone(),
            name: name.into(),
        };
        let sessions = Sessions::at(dir.join("sessions")).with_hidden(settings.hidden.clone());
        let engines = engines();
        let rights = engines.clone();
        let seat: Arc<dyn CoreSeat> = Arc::new(
            FileSeat::open(dir.join("seat"))
                .map_err(|e| Failure(e.0))?
                .with_kind_policy(move |engine, owner, kind| rights.allows(engine, owner, kind)),
        );
        let exclusions = Exclusions::open(dir, &owner, &settings.hidden).map_err(failure)?;
        let recorded = match sessions.entries(&key) {
            Ok(entries) if !entries.items.is_empty() => Some(entries),
            _ => None,
        };
        if let Some(entries) = &recorded {
            exclusions.recall(entries);
        }

        let notebook = Notebook::new(
            seat.clone(),
            Arc::new(sessions.clone()),
            settings.model.clone(),
        );
        let tide = Tide::new(seat.clone(), settings.turns, settings.model.clone());
        let guarded = exclusions.wrap(
            key.clone(),
            sessions.clone(),
            key.clone(),
            Shared(model.clone()),
        );
        let files = sessions.clone();
        let mut parts = Parts::new(Arc::new(guarded), hands::gate(), move |key| {
            match files.resume(key) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => files.create(key),
                other => other,
            }
            .map_err(|e| StoreError::Unsure(e.to_string()))
        });
        // The engines ask through a host of their own, beside the conversation.
        let host = Arc::new(PrivateHost::new(model, 1024).with_hidden(settings.hidden.clone()));
        parts.hidden = settings.hidden;
        parts.seat = Some(seat.clone());
        parts.plugs = Dispatcher::new(plugs(&notebook, &tide))
            .map_err(|_| Failure("invalid plug registration".into()))?;

        let app = Icarus::new(parts);
        let how = if recorded.is_some() {
            How::Resume
        } else {
            How::Create
        };
        let opening = opening(&key, dir, settings.model);
        let live = rt
            .block_on(app.open(key.clone(), opening, how, None))
            .map_err(failure)?;
        let mut background = Background::new(true, engines, settings.report);
        background.live = Some(live.clone());
        background.start(
            &rt,
            host.clone(),
            seat.clone(),
            owner.clone(),
            notebook.clone(),
        );
        background.start(&rt, host, seat, owner, tide);
        Ok(Self {
            events: live.events(),
            rt,
            live,
            background,
            exclusions,
            sessions,
            notebook,
            key,
        })
    }

    /// Say one thing and wait for the answer.
    ///
    /// # Errors
    /// Fails without an answer if a rule, the model or a required engine stops the turn.
    pub fn say(&mut self, text: &str) -> Result<Reply, Failure> {
        let entries = self.entries()?;
        let late = self.exclusions.late(text, &entries).map_err(failure)?;
        if let Some(late) = &late
            && !late.can_conceal
        {
            return Err(Failure(format!(
                "{} Messages {:?} may hold the detail.",
                late.scope, late.matches
            )));
        }
        let (stored, notice) = self
            .exclusions
            .input(text.into(), None, false)
            .map_err(failure)?;
        let result = self.rt.block_on(self.live.say(stored, Delivery::Immediate));
        let message = result.map_err(|error| {
            self.exclusions.clear();
            self.stopped(error)
        })?;
        let answer = self.answer(message)?;
        let notice = late.map(|late| late.scope).or(notice).map(str::to_owned);
        Ok(Reply { answer, notice })
    }

    fn answer(&mut self, message: MessageId) -> Result<String, Failure> {
        let run = self.run_of(message)?;
        while let Some(event) = self.rt.block_on(self.events.recv()) {
            if event.run != run {
                continue;
            }
            match event.kind {
                EventKind::Ended { why, answer } => {
                    // An ended run is what the notebook reads next.
                    let _ = self.background.wake.send(());
                    return answer.ok_or(Failure(why));
                }
                EventKind::Failure(cause) => return Err(self.stopped(cause)),
                _ => {}
            }
        }
        Err(self.stopped("The session ended before the answer."))
    }

    fn run_of(&self, message: MessageId) -> Result<RunId, Failure> {
        let entries = self.entries()?;
        let found = entries.items.iter().rev().find_map(|item| {
            matches!(&item.event, Entry::Words(words) if words.id == message).then_some(item.run)
        });
        found.ok_or(Failure("The message was not recorded.".into()))
    }

    /// Name the engine that stopped the run, if one did.
    fn stopped(&self, cause: impl std::fmt::Display) -> Failure {
        match self.live.health().cause() {
            Some(module) => failure(module.cause()),
            None => failure(cause),
        }
    }

    fn entries(&self) -> Result<Entries, Failure> {
        self.sessions.entries(&self.key).map_err(|error| {
            Failure(format!(
                "Cannot read the session ({}).",
                psyche_runtime::Error::Store(error)
            ))
        })
    }

    /// The person's standing messages in this session, with their numbers.
    ///
    /// # Errors
    /// Fails if the journal cannot be read.
    pub fn messages(&self) -> Result<Vec<(u64, String)>, Failure> {
        let entries = self.entries()?;
        let said = entries.items.into_iter().filter_map(|item| {
            let Entry::Words(words) = item.event else {
                return None;
            };
            (!entries.withdrawn.contains(&item.seq)).then_some((item.seq, words.text))
        });
        Ok(said.collect())
    }

    /// Every fact the notebook holds now, whichever session it came from.
    ///
    /// # Errors
    /// Fails if the seat cannot be read.
    pub fn facts(&self) -> Result<Vec<String>, Failure> {
        let facts = self.rt.block_on(self.notebook.facts(&self.key.owner));
        let facts = facts.map_err(|e| Failure(e.0))?;
        Ok(facts.into_iter().map(|(_, text)| text).collect())
    }

    /// Withdraw one message and everything an engine made from it.
    ///
    /// # Errors
    /// Fails unless the removal is confirmed.
    pub fn forget(&self, seq: u64) -> Result<(), Failure> {
        let source = forget::user_source(&self.key, &self.entries()?, seq).map_err(failure)?;
        self.rt
            .block_on(self.live.forget(source))
            .map_err(|error| self.stopped(error))
    }

    /// Let the engines finish what is due, then release the session.
    ///
    /// # Errors
    /// Fails if the journal or a required engine did not end well.
    pub fn close(self) -> Result<(), Failure> {
        drop(self.events);
        self.rt.block_on(self.background.finish(false));
        let closed = self.rt.block_on(self.live.close());
        closed.map_err(|error| match self.live.health().cause() {
            Some(module) => failure(module.cause()),
            None => failure(error),
        })
    }
}

fn plugs(notebook: &Notebook, tide: &Tide) -> Plugs {
    let mut plugs = Plugs::default();
    plugs.heard.push(Box::new(tide.clone()));
    plugs.heard.push(Box::new(notebook.clone()));
    plugs.require(tide::NEWS, Required::engine("Tide").with_worker());
    plugs.require(
        notebook::RECALL,
        Required::engine("Notebook").order(1).with_worker(),
    );
    let instructions = Instructions {
        fixed: "You keep the harbour log. Answer briefly.".into(),
        session: String::new(),
    };
    assembly::assemble(plugs, instructions, Vec::new())
}

fn opening(key: &SessionKey, dir: &Path, model: String) -> Opening {
    Opening {
        affinity: key.clone(),
        format: Format::Messages,
        model,
        effort: "low".into(),
        thinking: None,
        max_output: 1024,
        lane: Lane("chat".into()),
        fixed: String::new(),
        tail: String::new(),
        tools: vec![],
        shape: None,
        grant: ChildGrant {
            folder: dir.display().to_string(),
            tools: vec![],
            limits: Limits {
                turns: 1,
                retries: 1,
                deaths: 1,
                all_deaths: 1,
                ms: 60_000,
            },
        },
        parent: None,
    }
}

/// The conversation and the engines use one connection.
struct Shared(Arc<dyn Model>);

impl Model for Shared {
    fn wire(
        &self,
        request: &psyche_types::Request,
    ) -> Result<psyche_types::Wire, psyche_types::ModelError> {
        self.0.wire(request)
    }

    fn send<'a>(
        &'a self,
        wire: &'a psyche_types::Wire,
        cancel: &'a psyche_types::Cancel,
    ) -> psyche_outlets::BoxFuture<
        'a,
        Result<Box<dyn psyche_outlets::model::Answering + 'a>, psyche_types::ModelError>,
    > {
        self.0.send(wire, cancel)
    }
}
