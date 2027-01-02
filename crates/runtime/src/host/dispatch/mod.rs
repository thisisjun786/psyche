// SPDX-License-Identifier: AGPL-3.0-only
//! One assembly per runtime. Keep it across requests so quarantine lasts until restart.
//! Persist each failure as a separate record before using the returned value.

mod call;
pub mod plug_test;
mod required;

use call::Slot;
pub use call::{Clock, SystemClock};
use psys_outlets::{At, Cancel, Store, model::Instructions, outlets::*};
use psys_session_journal::Session;
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssemblyError {
    InvalidName {
        outlet: &'static str,
    },
    DuplicateName {
        outlet: &'static str,
        name: String,
    },
    /// A plug stands in an outlet on trial that `Plugs::trials` does not name.
    OnTrial {
        outlet: &'static str,
    },
    NameLookup {
        outlet: &'static str,
        reason: Reason,
    },
    /// Names no opening or heard plug, repeats one, or gives an engine a name a journal cannot hold.
    Declaration {
        plug: String,
    },
}

impl std::fmt::Display for AssemblyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidName { outlet } => write!(f, "invalid or unstable plug name at {outlet}"),
            Self::DuplicateName { outlet, name } => write!(f, "duplicate plug {name} at {outlet}"),
            Self::OnTrial { outlet } => write!(
                f,
                "{outlet} is on trial and may change. Ask for it by name to use it"
            ),
            Self::NameLookup { outlet, reason } => {
                write!(f, "plug name lookup at {outlet} failed ({reason:?})")
            }
            Self::Declaration { plug } => write!(f, "invalid declaration for plug {plug}"),
        }
    }
}

impl std::error::Error for AssemblyError {}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    Failed,
    Panic,
    Oversized,
    Late,
    Cancelled,
    Quarantined,
    Unavailable,
}

/// Never copy arbitrary panic payloads, plug errors or rejected text into a record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Failure {
    pub outlet: String,
    pub plug: String,
    pub reason: Reason,
}

#[must_use]
#[derive(Debug)]
pub struct Report<T> {
    pub value: T,
    pub failures: Vec<Failure>,
}

pub type Notes = Vec<(String, Note)>;
pub type Parts = Vec<(String, Instructions)>;

type DeliveryRestore = dyn Fn(&psys_types::SessionKey, &[(String, Note)]) + Send + Sync;

pub struct Dispatcher {
    pub(crate) restore: Option<Box<DeliveryRestore>>,
    /// The clock of the host, if it gave one. Its sessions then record by it too.
    given: Option<Arc<dyn Clock>>,
    declared: HashMap<String, Declaration>,
    instructing: Vec<Slot<Instructing>>,
    opening: Vec<Slot<Opening>>,
    heard: Vec<Slot<Heard>>,
    act_before: Vec<Slot<ActBefore>>,
    acts_after: Vec<Slot<ActsAfter>>,
    shortening: Vec<Slot<Shortening>>,
    ended: Vec<Slot<Ended>>,
    child_ended: Vec<Slot<ChildEnded>>,
    stopped: Vec<Slot<Stopped>>,
    uncertain: Vec<Slot<Uncertain>>,
}

fn slots<O: Outlet>(
    plugs: Vec<Box<dyn Plug<O>>>,
    trials: &[String],
    names: &mut HashSet<String>,
) -> Result<Vec<Slot<O>>, AssemblyError> {
    if O::TRIAL && !plugs.is_empty() && !trials.iter().any(|name| name == O::NAME) {
        return Err(AssemblyError::OnTrial { outlet: O::NAME });
    }
    plugs
        .into_iter()
        .map(|plug| {
            let slot = Slot::new(plug)?;
            if !names.insert(slot.name.clone()) {
                return Err(AssemblyError::DuplicateName {
                    outlet: O::NAME,
                    name: slot.name,
                });
            }
            Ok(slot)
        })
        .collect()
}

impl Dispatcher {
    /// Names identify contributions throughout one assembly. An engine using
    /// multiple outlets must give each of its plugs a distinct name.
    pub fn new(plugs: Plugs) -> Result<Self, AssemblyError> {
        Self::assemble(plugs, None)
    }

    /// Run on the host's own date and time, as a simulation or a replay does.
    /// Plugs get this clock, and Icarus records its conversations by it.
    /// Model calls, retries and workers still wait in real time.
    pub fn with_clock(plugs: Plugs, clock: Arc<dyn Clock>) -> Result<Self, AssemblyError> {
        Self::assemble(plugs, Some(clock))
    }

    /// Let this session record at the time its plugs see. Without a clock from
    /// the host it stays on the system clock. Icarus does this for its own
    /// sessions. A host that opens one for `SessionOutlets` calls it once.
    #[must_use]
    pub fn on_clock<S: Store>(&self, session: Session<S>) -> Session<S> {
        let Some(clock) = &self.given else {
            return session;
        };
        let (now, zone) = (clock.clone(), clock.clone());
        session
            .with_clock(Arc::new(move || now.now()))
            .with_offset_lookup(move |at| zone.utc_offset_min(at))
    }

    /// The clock for one dispatch. Without one from the host this reads the time of
    /// the computer again, which can have slept since the last one.
    fn clock(&self) -> Arc<dyn Clock> {
        let given = self.given.clone();
        given.unwrap_or_else(|| Arc::new(SystemClock::default()))
    }

    /// Real milliseconds since a line was recorded. A host's clock can jump or run
    /// fast and says nothing about that, so a wait then starts over in full.
    pub(crate) fn waited_ms(&self, at: At) -> u64 {
        if self.given.is_some() {
            return 0;
        }
        crate::live::now_ms().saturating_sub(at.0)
    }

    fn assemble(plugs: Plugs, given: Option<Arc<dyn Clock>>) -> Result<Self, AssemblyError> {
        let mut names = HashSet::new();
        let trials = &plugs.trials;
        let mut declared = HashMap::new();
        for (plug, declaration) in plugs.declared {
            let named = declaration
                .required
                .as_ref()
                .is_none_or(|required| is_engine_name(&required.engine));
            if !named || declared.insert(plug.clone(), declaration).is_some() {
                return Err(AssemblyError::Declaration { plug });
            }
        }
        let built = Self {
            given,
            declared,
            restore: None,
            instructing: slots(plugs.instructing, trials, &mut names)?,
            opening: slots(plugs.opening, trials, &mut names)?,
            heard: slots(plugs.heard, trials, &mut names)?,
            act_before: slots(plugs.act_before, trials, &mut names)?,
            acts_after: slots(plugs.acts_after, trials, &mut names)?,
            shortening: slots(plugs.shortening, trials, &mut names)?,
            ended: slots(plugs.ended, trials, &mut names)?,
            child_ended: slots(plugs.child_ended, trials, &mut names)?,
            stopped: slots(plugs.stopped, trials, &mut names)?,
            uncertain: slots(plugs.uncertain, trials, &mut names)?,
        };
        // A mistyped name must not leave a required plug optional.
        let known: HashSet<_> = built.note_slots().collect();
        if let Some(plug) = built
            .declared
            .keys()
            .filter(|plug| !known.contains(plug.as_str()))
            .min()
        {
            return Err(AssemblyError::Declaration { plug: plug.clone() });
        }
        Ok(built)
    }

    fn note_slots(&self) -> impl Iterator<Item = &str> {
        self.opening
            .iter()
            .map(|s| s.name.as_str())
            .chain(self.heard.iter().map(|s| s.name.as_str()))
    }

    fn required(&self, plug: &str) -> Option<&Required> {
        self.declared.get(plug)?.required.as_ref()
    }

    /// Engines a run cannot do without, in registration order.
    pub(crate) fn engines(&self) -> impl Iterator<Item = crate::Module> {
        self.note_slots()
            .filter_map(|plug| self.required(plug))
            .map(|required| crate::Module::Engine(required.engine.clone()))
    }

    /// Those of `engines` whose background worker reports to the run.
    pub(crate) fn workers(&self) -> impl Iterator<Item = crate::Module> {
        self.note_slots()
            .filter_map(|plug| self.required(plug))
            .filter(|required| required.worker)
            .map(|required| crate::Module::Engine(required.engine.clone()))
    }

    pub(crate) fn recalls(&self, plug: &str) -> bool {
        self.declared.get(plug).is_some_and(|d| d.recalls)
    }

    /// Replace a live collector's scratch index from retained journal notes.
    /// The host must select only the names belonging to that collector. Notes
    /// kept beside a summary come first and have an empty name. Pass them on to
    /// a collector that recognizes its own, or it offers them again.
    pub fn with_delivery_restore(
        mut self,
        restore: impl Fn(&psys_types::SessionKey, &[(String, Note)]) + Send + Sync + 'static,
    ) -> Self {
        self.restore = Some(Box::new(restore));
        self
    }

    /// A missing required contribution prevents opening. An empty assembly is valid.
    pub async fn instructing(&self, input: OpeningIn, cancel: &Cancel) -> Report<Option<Parts>> {
        let Report { value, failures } = self.ask(&self.instructing, input, cancel).await;
        Report {
            value: failures.is_empty().then_some(value),
            failures,
        }
    }

    pub async fn opening(&self, input: OpeningIn, cancel: &Cancel) -> Report<Notes> {
        self.notes(&self.opening, input, cancel).await
    }

    pub async fn heard(&self, input: HeardIn, cancel: &Cancel) -> Report<Notes> {
        self.notes(&self.heard, input, cancel).await
    }

    pub async fn acts_after(&self, input: ActsIn, cancel: &Cancel) -> Report<Notes> {
        self.notes(&self.acts_after, input, cancel).await
    }

    pub async fn shortening(&self, input: ShorteningIn, cancel: &Cancel) -> Report<Notes> {
        self.notes(&self.shortening, input, cancel).await
    }

    async fn notes<O: Outlet<Out = Vec<Note>>>(
        &self,
        slots: &[Slot<O>],
        input: O::In,
        cancel: &Cancel,
    ) -> Report<Notes> {
        let Report { value, failures } = self.ask(slots, input, cancel).await;
        let mut notes = Vec::new();
        for (plug, group) in value {
            notes.extend(group.into_iter().map(|note| (plug.clone(), note)));
        }
        Report {
            value: notes,
            failures,
        }
    }

    /// The permission gate still decides. Equal objections keep the first reason.
    pub async fn act_before(&self, input: ActIn, cancel: &Cancel) -> Report<Narrow> {
        let Report { value, failures } = self.ask(&self.act_before, input, cancel).await;
        let mut decision = value
            .into_iter()
            .fold(Narrow::NoObjection, |all, (_, one)| all.with(one));
        if !failures.is_empty() && !matches!(decision, Narrow::Deny(_)) {
            decision = Narrow::Deny("act.before unavailable".into());
        }
        Report {
            value: decision,
            failures,
        }
    }

    pub async fn ended(&self, input: EndedIn, cancel: &Cancel) -> Report<Look> {
        let Report { value, failures } = self.ask(&self.ended, input, cancel).await;
        let soon = value.iter().any(|(_, look)| *look == Look::Soon);
        Report {
            value: if soon { Look::Soon } else { Look::Nothing },
            failures,
        }
    }

    pub async fn child_ended(&self, input: ChildIn, cancel: &Cancel) -> Report<()> {
        self.tell(&self.child_ended, input, cancel).await
    }

    pub async fn stopped(&self, input: StoppedIn, cancel: &Cancel) -> Report<()> {
        self.tell(&self.stopped, input, cancel).await
    }

    pub async fn uncertain(&self, input: UncertainIn, cancel: &Cancel) -> Report<()> {
        self.tell(&self.uncertain, input, cancel).await
    }

    async fn tell<O: Outlet<Out = ()>>(
        &self,
        slots: &[Slot<O>],
        input: O::In,
        cancel: &Cancel,
    ) -> Report<()> {
        let report = self.ask(slots, input, cancel).await;
        Report {
            value: (),
            failures: report.failures,
        }
    }

    async fn ask<O: Outlet>(
        &self,
        slots: &[Slot<O>],
        input: O::In,
        cancel: &Cancel,
    ) -> Report<Vec<(String, O::Out)>>
    where
        O::Out: Answer,
    {
        call::dispatch(slots, Arc::new(input), cancel, &self.clock()).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use psys_outlets::BoxFuture;

    struct Dawn;
    impl Outlet for Dawn {
        type In = ();
        type Out = ();
        const NAME: &'static str = "day.dawn";
        const WITHOUT: Without = Without::GoOn;
        const LIMIT_MS: u64 = 500;
        const MAX_CHARS: usize = 0;
        const TRIAL: bool = true;
    }
    struct Rooster;
    impl<O: Outlet<Out = ()>> Plug<O> for Rooster {
        fn name(&self) -> &str {
            "rooster"
        }
        fn at<'a>(&'a self, _: &'a O::In, _: &'a Cx) -> BoxFuture<'a, Result<(), PlugError>> {
            Box::pin(async { Ok(()) })
        }
    }

    #[test]
    fn a_plug_in_an_outlet_on_trial_needs_the_name_of_that_outlet() {
        let dawn = |plugs: Vec<Box<dyn Plug<Dawn>>>, ask: &[&str]| {
            let mut asked = Plugs::default();
            for name in ask {
                asked.allow_trial(name);
            }
            slots(plugs, &asked.trials, &mut HashSet::new()).map(|slots| slots.len())
        };
        let refused = Err(AssemblyError::OnTrial { outlet: Dawn::NAME });
        assert_eq!(dawn(vec![Box::new(Rooster)], &[]), refused);
        assert_eq!(
            dawn(vec![Box::new(Rooster)], &["day.dusk", "rooster"]),
            refused
        );
        assert_eq!(dawn(vec![Box::new(Rooster)], &[Dawn::NAME]), Ok(1));
        // Without a plug there is nothing to ask for.
        assert_eq!(dawn(vec![], &[]), Ok(0));
    }

    #[test]
    fn a_stable_outlet_needs_no_name_and_a_kept_name_does_no_harm() {
        for trials in [vec![], vec![Stopped::NAME.to_owned()]] {
            let plugs = Plugs {
                stopped: vec![Box::new(Rooster)],
                trials,
                ..Plugs::default()
            };
            assert!(Dispatcher::new(plugs).is_ok());
        }
    }
}
