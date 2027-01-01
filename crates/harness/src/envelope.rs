// SPDX-License-Identifier: AGPL-3.0-only
//! What a piece of work is allowed to touch and when it stops. It is fixed
//! before the work starts and holds no memory and no approval.
use crate::{Criterion, Route};
use psys_types::Door;
use serde::{Deserialize, Serialize};

/// How far work may reach. A later one includes the earlier.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reach {
    /// Read and search.
    Look,
    /// Also run commands and write, in a copy that is thrown away.
    Probe,
    /// The door adds no limit. The core's own gate decides, as it always does.
    Act,
}

/// What a tool call does, as the host sorts it.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Act {
    Read,
    Command,
    Write,
    /// Anything that leaves the computer, such as a message or a payment.
    Outward,
}

/// Where a tool call may run.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Place {
    Here,
    /// Only in a disposable copy. Without one the criterion stays undecided.
    Copy,
    Nowhere,
}

impl Reach {
    /// What a door opens with.
    #[must_use]
    pub const fn of(door: Door) -> Self {
        match door {
            Door::Dw | Door::Du => Self::Look,
            Door::Dc => Self::Probe,
            Door::Dg => Self::Act,
        }
    }

    /// The most a door can be asked for. Finding a cause may need a trial run.
    #[must_use]
    pub const fn most(door: Door) -> Self {
        match door {
            Door::Du => Self::Look,
            Door::Dw | Door::Dc => Self::Probe,
            Door::Dg => Self::Act,
        }
    }

    #[must_use]
    pub const fn place(self, act: Act) -> Place {
        match (self, act) {
            (Self::Act, _) | (_, Act::Read) => Place::Here,
            (Self::Probe, Act::Command | Act::Write) => Place::Copy,
            (Self::Probe, Act::Outward)
            | (Self::Look, Act::Command | Act::Write | Act::Outward) => Place::Nowhere,
        }
    }

    pub(crate) const fn says(self) -> &'static str {
        match self {
            Self::Look => "Read and search only. Change nothing.",
            Self::Probe => "Run and change things only in the disposable copy. Send nothing out.",
            Self::Act => "Carry the work out. The core asks where a question is needed.",
        }
    }
}

/// The same form for a whole goal and for one piece of it.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Envelope {
    pub route: Route,
    pub reach: Reach,
    /// What the person wants. A piece of the work keeps it word for word.
    pub goal: String,
    /// The piece, if this is not the whole.
    pub task: Option<String>,
    /// Folders, documents or other names the work stays within. Empty sets no
    /// limit. `a/b` lies within `a`.
    pub scope: Vec<String>,
    pub criteria: Vec<Criterion>,
    /// When to stop before the criteria are met.
    pub stop: Vec<String>,
}

/// What a piece of work asks for.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Ask {
    pub route: Route,
    /// Without one it gets what its door opens with.
    pub reach: Option<Reach>,
    /// Empty takes over the whole scope.
    pub scope: Vec<String>,
    /// Added to the conditions of the whole.
    pub stop: Vec<String>,
}

impl Ask {
    #[must_use]
    pub const fn new(route: Route) -> Self {
        Self {
            route,
            reach: None,
            scope: Vec::new(),
            stop: Vec::new(),
        }
    }
}

/// A request for more than there is to give.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum Wider {
    #[error("{asked:?} reaches further than {most:?}")]
    Reach { asked: Reach, most: Reach },
    #[error("{0:?} lies outside the scope")]
    Scope(String),
}

impl Envelope {
    #[must_use]
    pub fn new(route: Route, goal: &str) -> Self {
        Self {
            route,
            reach: Reach::of(route.opens()),
            goal: goal.into(),
            task: None,
            scope: Vec::new(),
            criteria: Vec::new(),
            stop: Vec::new(),
        }
    }

    /// Widen within what the door can be asked for, or narrow.
    ///
    /// # Errors
    /// Names the most this door allows.
    pub fn with_reach(mut self, reach: Reach) -> Result<Self, Wider> {
        let most = Reach::most(self.route.opens());
        if reach > most {
            return Err(Wider::Reach { asked: reach, most });
        }
        self.reach = reach;
        Ok(self)
    }

    /// The envelope of one piece. It never reaches further than the whole, and
    /// carries the goal and every condition to stop with it.
    ///
    /// # Errors
    /// Names what was asked for and is not there to give.
    pub fn piece(&self, task: &str, criteria: Vec<Criterion>, ask: Ask) -> Result<Self, Wider> {
        let asked = ask.reach.unwrap_or(Reach::of(ask.route.opens()));
        let most = self.reach.min(Reach::most(ask.route.opens()));
        if asked > most {
            return Err(Wider::Reach { asked, most });
        }
        if let Some(outside) = ask.scope.iter().find(|name| !self.covers(name)) {
            return Err(Wider::Scope(outside.clone()));
        }
        let mut stop = self.stop.clone();
        stop.extend(ask.stop.into_iter().filter(|one| !self.stop.contains(one)));
        Ok(Self {
            route: ask.route,
            reach: asked,
            goal: self.goal.clone(),
            task: Some(task.into()),
            scope: if ask.scope.is_empty() {
                self.scope.clone()
            } else {
                ask.scope
            },
            criteria,
            stop,
        })
    }

    /// Whether `name` is one of the scope's names or lies below one.
    #[must_use]
    pub fn covers(&self, name: &str) -> bool {
        let climbs = name.split('/').any(|part| part == "..");
        self.scope.is_empty()
            || !climbs
                && self.scope.iter().any(|whole| {
                    let whole = whole.trim_end_matches('/');
                    name.strip_prefix(whole)
                        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
                })
    }
}
