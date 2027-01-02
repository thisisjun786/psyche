// SPDX-License-Identifier: AGPL-3.0-only
#![forbid(unsafe_code)]
#![doc = include_str!("../README.md")]

pub mod notebook;
pub mod tide;

mod step;

use notebook::Notebook;
use psys_kit::{
    Report, assembly,
    background::Background,
    engines::{Engine, Engines, Kinds},
    exclusions::Exclusions,
    external, forget, guide, hands, look_back,
    seat::CoreSeat,
};
use psys_outlets::{
    model::{Instructions, Model},
    outlets::{Plugs, Required},
    store::StoreError,
};
use psys_runtime::{
    Decision, EventKind, How, Icarus, Live, Module, Parts,
    drive::seat::FileSeat,
    host::{dispatch::Dispatcher, private::PrivateHost},
};
use psys_session_journal::{Entries, Sessions};
use psys_types::{
    Call, ChildGrant, Delivery, Entry, Format, Lane, Limits, MessageId, Opening, Owner, RunId,
    SessionKey,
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
    /// Passed to the engines for source compatibility. It has no effect.
    pub hidden: Vec<String>,
    /// When the harbour turns, in Unix milliseconds.
    pub turns: Vec<u64>,
    pub report: Report,
    /// Tool servers of the harbour office. Without one the model gets no such tool.
    #[cfg(feature = "tools")]
    pub servers: Vec<psys_kit::external::Server>,
    /// Ask the keeper about one call. Nothing outward runs without a yes.
    pub approve: Arc<dyn Fn(&Call) -> bool + Send + Sync>,
    /// Files the keeper can work with.
    #[cfg(feature = "tools")]
    pub desk: Option<Desk>,
}

/// The harbour's files, which the model reaches one call or one program at a time.
#[cfg(feature = "tools")]
#[derive(Clone)]
pub struct Desk {
    /// Runs `read` and `write` once they are allowed.
    pub hands: Arc<dyn psys_session_journal::tools::Tools>,
    /// This product's own program that runs what the model writes, unless the
    /// person turned that off.
    pub worker: std::path::PathBuf,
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
    events: psys_runtime::Events,
    background: Background,
    exclusions: Exclusions,
    sessions: Sessions,
    notebook: Notebook,
    key: SessionKey,
    approve: Arc<dyn Fn(&Call) -> bool + Send + Sync>,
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
        let guarded = exclusions.wrap(key.clone(), sessions.clone(), key.clone(), model.clone());
        let files = sessions.clone();
        #[cfg(feature = "tools")]
        let external = external::External::new(settings.servers, dir).map_err(Failure)?;
        #[cfg(feature = "tools")]
        let read_only = external.read_only();
        #[cfg(not(feature = "tools"))]
        let read_only = external::ReadOnly::default();
        let gate = hands::external_gate(
            key.clone(),
            Vec::new(),
            hands::PlanMode::default(),
            None,
            None,
            read_only.clone(),
        );
        let mut parts = Parts::new(Arc::new(guarded), gate, move |key| {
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

        // A grant names the real folder, and macOS reaches its temporary one through a link.
        let folder = dir.canonicalize().map_err(failure)?;
        let mut opening = opening(&key, &folder, settings.model);
        guide::offer(&mut opening, &manual());
        let items = recorded.as_ref().map_or(&[][..], |saved| &saved.items);
        let saved = match items.first().map(|item| &item.event) {
            Some(Entry::Opened(saved)) => Some(saved),
            _ => None,
        };
        #[cfg(feature = "tools")]
        {
            if let Some(desk) = &settings.desk {
                offer(&mut parts, &mut opening, desk);
            }
            external.serve_programs(&mut parts);
            for absent in rt.block_on(external.offer(&mut opening, items)) {
                (settings.report)(&absent);
            }
            if let Some(desk) = settings.desk {
                use psys_kit::code_mode;
                let programs = code_mode::wanted(true).map_err(Failure)?;
                if programs && saved.is_none_or(|saved| code_mode::offered(saved)) {
                    // A program may also use what the harbour's servers offer.
                    code_mode::offer(&mut opening, |tool| usable(tool) || external::is(tool));
                    code_mode::enable(&mut parts, &desk.worker)
                        .map_err(|cause| Failure(format!("{cause:?}")))?;
                }
            }
        }
        // A saved conversation keeps the tools it opened with.
        if let Some(saved) = saved {
            opening.tools.clone_from(&saved.tools);
            opening.grant.tools.clone_from(&saved.grant.tools);
            opening.grant.limits.clone_from(&saved.grant.limits);
        }
        let hands = match parts.hands.take() {
            Some(hands) => look_back::wrap(hands, sessions.clone(), key.clone()),
            None => look_back::alone(sessions.clone(), key.clone()),
        };
        let hands = look_back::delete::wrap(hands, sessions.clone(), key.clone(), None);
        let hands = guide::wrap(hands, manual());
        #[cfg(feature = "tools")]
        let hands = external.wrap(hands, key.clone());
        parts.hands = Some(hands);
        parts.classify = hands::classify;
        parts.classify_call = Some(Arc::new(move |tool, args| read_only.kind(tool, args)));

        let app = Icarus::new(parts);
        let how = if recorded.is_some() {
            How::Resume
        } else {
            How::Create
        };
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
            approve: settings.approve,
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
            stopped(&self.live, error)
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
                EventKind::Question { id, call, .. } => {
                    let yes = (self.approve)(&call);
                    let decision = if yes { Decision::Yes } else { Decision::No };
                    let answered = self.rt.block_on(self.live.answer(id, decision));
                    answered.map_err(|error| stopped(&self.live, error))?;
                }
                EventKind::Failure(cause) => return Err(stopped(&self.live, cause)),
                _ => {}
            }
        }
        Err(stopped(&self.live, "The session ended before the answer."))
    }

    fn run_of(&self, message: MessageId) -> Result<RunId, Failure> {
        let entries = self.entries()?;
        let found = entries.items.iter().rev().find_map(|item| {
            matches!(&item.event, Entry::Words(words) if words.id == message).then_some(item.run)
        });
        found.ok_or(Failure("The message was not recorded.".into()))
    }

    fn entries(&self) -> Result<Entries, Failure> {
        self.sessions.entries(&self.key).map_err(|error| {
            Failure(format!(
                "Cannot read the session ({}).",
                psys_runtime::Error::Store(error)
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

    /// Go on from `words` in place of everything said so far. The model can
    /// still look up what was said. The words last, so what the person excluded
    /// is left out of them.
    ///
    /// # Errors
    /// Fails if the exclusions cannot be read or the journal cannot take the
    /// handoff.
    pub fn hand_over(&self, words: &str) -> Result<(), Failure> {
        let words = self.exclusions.summary(words.into()).map_err(failure)?;
        self.rt
            .block_on(self.live.shorten(words))
            .map_err(|error| stopped(&self.live, error))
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
            .map_err(|error| stopped(&self.live, error))
    }

    /// Let the engines finish what is due, then release the session.
    ///
    /// # Errors
    /// Fails if the journal or a required engine did not end well.
    pub fn close(self) -> Result<(), Failure> {
        drop(self.events);
        self.rt.block_on(self.background.finish(false));
        let closed = self.rt.block_on(self.live.close());
        closed.map_err(|error| stopped(&self.live, error))
    }
}

/// Name the part that stopped the run, with the model's own safe explanation.
fn stopped(live: &Live, cause: impl std::fmt::Display) -> Failure {
    let health = live.health();
    match (health.cause(), health.gateway_diagnostic()) {
        (Some(Module::Gateway), Some(why)) => Failure(format!("{} {why}", Module::Gateway.cause())),
        (Some(module), _) => failure(module.cause()),
        (None, _) => failure(cause),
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

/// How the harbour log works, for the keeper who asks it.
fn manual() -> Arc<guide::Manual> {
    let manual = guide::Manual::new("Harbour log", env!("CARGO_PKG_VERSION"));
    Arc::new(manual.with("facts", "my memory", include_str!("../MANUAL.md").into()))
}

#[cfg(feature = "tools")]
fn usable(tool: &str) -> bool {
    matches!(tool, "read" | "write")
}

#[cfg(feature = "tools")]
/// Give the session its files.
fn offer(parts: &mut Parts, opening: &mut Opening, desk: &Desk) {
    let files = hands::tools(hands::access(false));
    let files = files.into_iter().filter(|tool| usable(&tool.name));
    opening.tools.extend(files);
    opening.grant.tools = opening.tools.iter().map(|t| t.name.clone()).collect();
    let children = desk.hands.clone();
    parts.hands = Some(desk.hands.clone());
    parts.child_hands = Some(Arc::new(move |_, _| Ok(children.clone())));
    parts.child_tools = usable;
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
        tools: vec![look_back::tool(), look_back::delete::tool()],
        shape: None,
        grant: ChildGrant {
            folder: dir.display().to_string(),
            tools: vec![
                look_back::LOOK_BACK.into(),
                look_back::delete::DELETE_MESSAGES.into(),
            ],
            limits: Limits {
                turns: 8,
                retries: 1,
                deaths: 1,
                all_deaths: 1,
                ms: 60_000,
            },
        },
        parent: None,
    }
}
