// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! One assembly per runtime. Keep it across requests so quarantine lasts until restart.
//! Persist each failure as a separate record before using the returned value.

mod call;
pub mod plug_test;

use call::Slot;
pub use call::{Clock, SystemClock};
use psyche_outlets::{Cancel, model::Instructions, outlets::*};
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, sync::Arc};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssemblyError {
    InvalidName {
        outlet: &'static str,
    },
    DuplicateName {
        outlet: &'static str,
        name: String,
    },
    NameLookup {
        outlet: &'static str,
        reason: Reason,
    },
}

impl std::fmt::Display for AssemblyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidName { outlet } => write!(f, "invalid or unstable plug name at {outlet}"),
            Self::DuplicateName { outlet, name } => write!(f, "duplicate plug {name} at {outlet}"),
            Self::NameLookup { outlet, reason } => {
                write!(f, "plug name lookup at {outlet} failed ({reason:?})")
            }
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

pub struct Dispatcher {
    clock: Arc<dyn Clock>,
    instructing: Vec<Slot<Instructing>>,
    opening: Vec<Slot<Opening>>,
    heard: Vec<Slot<Heard>>,
    act_before: Vec<Slot<ActBefore>>,
    acts_after: Vec<Slot<ActsAfter>>,
    shortening: Vec<Slot<Shortening>>,
    ended: Vec<Slot<Ended>>,
    child_ended: Vec<Slot<ChildEnded>>,
}

impl Dispatcher {
    /// Names identify contributions throughout one assembly. An engine using
    /// multiple outlets must give each of its plugs a distinct name.
    pub fn new(plugs: Plugs) -> Result<Self, AssemblyError> {
        Self::with_clock(plugs, Arc::new(SystemClock::default()))
    }

    pub fn with_clock(plugs: Plugs, clock: Arc<dyn Clock>) -> Result<Self, AssemblyError> {
        fn slots<O: Outlet>(
            plugs: Vec<Box<dyn Plug<O>>>,
            names: &mut HashSet<String>,
        ) -> Result<Vec<Slot<O>>, AssemblyError> {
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
        let mut names = HashSet::new();
        Ok(Self {
            clock,
            instructing: slots(plugs.instructing, &mut names)?,
            opening: slots(plugs.opening, &mut names)?,
            heard: slots(plugs.heard, &mut names)?,
            act_before: slots(plugs.act_before, &mut names)?,
            acts_after: slots(plugs.acts_after, &mut names)?,
            shortening: slots(plugs.shortening, &mut names)?,
            ended: slots(plugs.ended, &mut names)?,
            child_ended: slots(plugs.child_ended, &mut names)?,
        })
    }

    // These outlets share the same Entry::Note namespace. Shortening notes
    // are embedded in the summary and have no plug identifier on disk.
    pub(super) fn note_names(&self) -> impl Iterator<Item = &str> {
        self.opening
            .iter()
            .map(|s| s.name.as_str())
            .chain(self.heard.iter().map(|s| s.name.as_str()))
            .chain(self.acts_after.iter().map(|s| s.name.as_str()))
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

    // Compare a plug's whole answer before flattening it into journal items.
    pub(super) async fn heard_groups(
        &self,
        input: HeardIn,
        cancel: &Cancel,
    ) -> Report<Vec<(String, Vec<Note>)>> {
        self.ask(&self.heard, input, cancel).await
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
        let mut decision = Narrow::NoObjection;
        for (_, objection) in value {
            match objection {
                Narrow::Deny(_) => {
                    decision = objection;
                    break;
                }
                Narrow::Ask(_) if decision == Narrow::NoObjection => decision = objection,
                _ => {}
            }
        }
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
        let report = self.ask(&self.child_ended, input, cancel).await;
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
        O::Out: plug_test::Answer,
    {
        call::dispatch(slots, Arc::new(input), cancel, &self.clock).await
    }
}
