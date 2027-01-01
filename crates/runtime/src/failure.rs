// SPDX-License-Identifier: AGPL-3.0-only
//! Required parts of one live run, including its child sessions.
use psys_session_journal::arrival::{REQUIRES, required_engine};
use psys_types::At;
use std::borrow::Cow;
use tokio::sync::watch;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Module {
    Icarus,
    Mnemosyne,
    Gateway,
    /// An engine the assembly requires, by the name it declared.
    Engine(Cow<'static, str>),
}

impl Module {
    pub const MOIRAI: Self = Self::Engine(Cow::Borrowed("Moirai"));
    pub const CRADLE: Self = Self::Engine(Cow::Borrowed("Cradle"));

    /// No plug diagnostic, provider body or connection string is public.
    pub fn cause(&self) -> Cow<'static, str> {
        match self {
            Self::Icarus => "Run stopped. Icarus is unavailable.".into(),
            Self::Mnemosyne => "Run stopped. Mnemosyne engine storage is unavailable.".into(),
            Self::Gateway => "Run stopped. The model gateway is unavailable.".into(),
            Self::Engine(name) => {
                // Journals keep the names these two engines had before Brand v1.1.
                let shown = match name.as_ref() {
                    "Moirai" => "Atropos",
                    "Cradle" => "Clotho",
                    name => name,
                };
                format!("Run stopped. {shown} is unavailable.").into()
            }
        }
    }

    /// The journal note that binds an unfinished run to this engine.
    pub(crate) fn marker(&self) -> Option<String> {
        match self {
            Self::Engine(name) => Some(format!("{REQUIRES}{name}")),
            _ => None,
        }
    }

    /// The engine a note binds its run to, whether or not it is assembled now.
    pub(crate) fn from_marker(note: &str) -> Option<Self> {
        required_engine(note).map(|name| Self::Engine(name.to_owned().into()))
    }

    /// Prefix of the notes that count this engine's failures in a row.
    /// Journals already hold the first two forms.
    pub(crate) fn failures(&self) -> Option<String> {
        match self {
            Self::Engine(name) if name == "Moirai" => Some("memory failures ".into()),
            Self::Engine(name) if name == "Cradle" => Some("world failures ".into()),
            Self::Engine(name) => Some(format!("engine {name} failures ")),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
struct Stop {
    cause: Module,
    exhausted: Option<Module>,
    gateway_diagnostic: Option<&'static str>,
    resumes: Option<At>,
}

/// Only the product decides which engines a run requires. A graph index is never one.
#[derive(Clone, Debug)]
pub struct RunHealth {
    active: Vec<Module>,
    workers: Vec<Module>,
    stopped: watch::Sender<Option<Stop>>,
}

impl RunHealth {
    pub fn new(engines: impl IntoIterator<Item = Module>) -> Self {
        let mut active = vec![Module::Icarus, Module::Mnemosyne, Module::Gateway];
        for engine in engines {
            if !active.contains(&engine) {
                active.push(engine);
            }
        }
        Self {
            active,
            workers: Vec::new(),
            stopped: watch::channel(None).0,
        }
    }

    /// The required engines whose background worker reports its progress.
    pub(crate) fn with_workers(mut self, workers: impl IntoIterator<Item = Module>) -> Self {
        for worker in workers {
            if self.active.contains(&worker) && !self.workers.contains(&worker) {
                self.workers.push(worker);
            }
        }
        self
    }

    pub(crate) fn fresh(&self) -> Self {
        Self {
            active: self.active.clone(),
            workers: self.workers.clone(),
            stopped: watch::channel(None).0,
        }
    }

    pub fn required(&self) -> &[Module] {
        &self.active
    }

    /// The engines the assembly requires, in the order it declared them.
    pub(crate) fn engines(&self) -> impl Iterator<Item = &Module> {
        self.active
            .iter()
            .filter(|part| matches!(part, Module::Engine(_)))
    }

    /// Only these can owe a probe. An inline engine has nothing to send one.
    pub(crate) fn workers(&self) -> impl Iterator<Item = &Module> {
        self.workers.iter()
    }

    /// The first cause wins. A new opening after repair gets a fresh signal.
    pub fn stop(&self, part: Module) {
        self.halt(part, None);
    }

    pub(crate) fn halt(&self, part: Module, exhausted: Option<Module>) {
        self.record_stop(Stop {
            cause: part,
            exhausted,
            gateway_diagnostic: None,
            resumes: None,
        });
    }

    /// `reason` is a fixed text that carries no provider reply or account.
    pub(crate) fn gateway_stopped(&self, reason: &'static str, resumes: Option<At>) {
        self.record_stop(Stop {
            cause: Module::Gateway,
            exhausted: None,
            gateway_diagnostic: Some(reason),
            resumes,
        });
    }

    fn record_stop(&self, stop: Stop) {
        if self.active.contains(&stop.cause) {
            self.stopped.send_if_modified(|cause| {
                if cause.is_some() {
                    return false;
                }
                *cause = Some(stop);
                true
            });
        }
    }

    pub fn cause(&self) -> Option<Module> {
        self.stopped
            .borrow()
            .as_ref()
            .map(|stop| stop.cause.clone())
    }

    /// Only a fixed, public diagnostic from the first terminal failure.
    pub fn gateway_diagnostic(&self) -> Option<&'static str> {
        self.stopped
            .borrow()
            .as_ref()
            .and_then(|stop| stop.gateway_diagnostic)
    }

    /// When the gateway expects to answer again, if it said so.
    pub fn gateway_resumes(&self) -> Option<At> {
        self.stopped.borrow().as_ref().and_then(|stop| stop.resumes)
    }

    pub(crate) fn exhausted(&self) -> Option<Module> {
        self.stopped
            .borrow()
            .as_ref()
            .and_then(|stop| stop.exhausted.clone())
    }

    /// Serialize the last synchronous handoff with a concurrent stop. Never
    /// hold the watch guard across preparation, journal I/O or worker execution.
    pub(crate) fn release<T>(&self, send: impl FnOnce() -> Option<T>) -> Option<T> {
        let state = self.stopped.borrow();
        if state.is_some() {
            return None;
        }
        send()
    }

    pub async fn stopped(&self) -> Module {
        let mut rx = self.stopped.subscribe();
        loop {
            if let Some(stop) = &*rx.borrow_and_update() {
                return stop.cause.clone();
            }
            rx.changed().await.expect("the run owns the sender");
        }
    }
}
