// SPDX-License-Identifier: MIT
//! Required parts of one live run, including its child sessions.
use psyche_types::At;
use tokio::sync::watch;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Module {
    Icarus,
    Moirai,
    Cradle,
    Mnemosyne,
    Gateway,
}

impl Module {
    /// No plug diagnostic, provider body or connection string is public.
    pub fn cause(self) -> &'static str {
        match self {
            Self::Icarus => "Run stopped. Icarus is unavailable.",
            Self::Moirai => "Run stopped. Moirai memory is unavailable.",
            Self::Cradle => "Run stopped. Cradle is unavailable.",
            Self::Mnemosyne => "Run stopped. Mnemosyne engine storage is unavailable.",
            Self::Gateway => "Run stopped. The model gateway is unavailable.",
        }
    }

    pub(crate) fn contribution(name: &str) -> Option<Self> {
        match name {
            "moirai.opening" | "moirai.heard" => Some(Self::Moirai),
            "cradle.today" | "cradle.heard" => Some(Self::Cradle),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Stop {
    cause: Module,
    exhausted: Option<Module>,
    gateway_diagnostic: Option<&'static str>,
    resumes: Option<At>,
}

/// Only the product enables memory and world. A graph index is never required.
#[derive(Clone, Debug)]
pub struct RunHealth {
    active: Vec<Module>,
    stopped: watch::Sender<Option<Stop>>,
}

impl RunHealth {
    pub fn new(memory: bool, world: bool) -> Self {
        let mut active = vec![Module::Icarus, Module::Mnemosyne, Module::Gateway];
        active.extend(memory.then_some(Module::Moirai));
        active.extend(world.then_some(Module::Cradle));
        Self {
            active,
            stopped: watch::channel(None).0,
        }
    }

    pub(crate) fn fresh(&self) -> Self {
        Self {
            active: self.active.clone(),
            stopped: watch::channel(None).0,
        }
    }

    pub fn required(&self) -> &[Module] {
        &self.active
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
        self.stopped.borrow().map(|stop| stop.cause)
    }

    /// Only a fixed, public diagnostic from the first terminal failure.
    pub fn gateway_diagnostic(&self) -> Option<&'static str> {
        self.stopped
            .borrow()
            .and_then(|stop| stop.gateway_diagnostic)
    }

    /// When the gateway expects to answer again, if it said so.
    pub fn gateway_resumes(&self) -> Option<At> {
        self.stopped.borrow().and_then(|stop| stop.resumes)
    }

    pub(crate) fn exhausted(&self) -> Option<Module> {
        self.stopped.borrow().and_then(|stop| stop.exhausted)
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
            if let Some(cause) = *rx.borrow_and_update() {
                return cause.cause;
            }
            rx.changed().await.expect("the run owns the sender");
        }
    }
}
