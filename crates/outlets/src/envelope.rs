// SPDX-License-Identifier: AGPL-3.0-only
//! What a piece of work is given before it starts, and what the core found when it
//! looked for the proof. Daedalus runs the steps and Themis brings the methods. They
//! meet only in these shapes, and the core joins the two. An envelope holds no memory
//! and no approval, because every worker below reads it.
use crate::BoxFuture;
use psys_types::Door;
use serde::{Deserialize, Serialize};
use std::fmt;

mod route;
mod step;
pub use route::{Method, Route, Target};
pub use step::{Card, Handed, Slot, Step, digest};

/// How a line is proved. One kind never stands in for another.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Proof {
    /// A test that ran.
    Test,
    /// Another check by machine.
    Check,
    /// A file that is there and is not empty.
    File,
    /// What the receiver of an outward act confirmed.
    Receipt,
    /// Someone other than the maker looked at it.
    Judgment,
}

#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
pub struct Criterion {
    /// The whole line, with its ending.
    pub text: String,
    pub proof: Proof,
}

impl Criterion {
    /// Read a `done_when` line. Its ending says how it is proved: `(test)`,
    /// `(check)`, `(file)` or `(receipt)`. Any other line needs a judgment.
    #[must_use]
    pub fn read(line: &str) -> Self {
        let line = line.trim();
        let proof = [
            ("(test)", Proof::Test),
            ("(check)", Proof::Check),
            ("(file)", Proof::File),
            ("(receipt)", Proof::Receipt),
        ]
        .into_iter()
        .find(|(ending, _)| line.ends_with(ending))
        .map_or(Proof::Judgment, |(_, proof)| proof);
        Self {
            text: line.into(),
            proof,
        }
    }

    /// What the file that the host read says. One that is missing or empty fails.
    /// The finding is file evidence, whatever this line asks for, so it proves
    /// no line that needs a test.
    #[must_use]
    pub fn file(&self, bytes: Option<&[u8]>) -> Finding {
        let there = bytes.filter(|bytes| !bytes.is_empty());
        self.seen(
            Proof::File,
            if there.is_some() {
                Verdict::Met
            } else {
                Verdict::NotMet
            },
            &there.map(digest).unwrap_or_default(),
        )
    }

    /// What a test run that the host saw says. It proves no line that needs a file.
    #[must_use]
    pub fn tested(&self, passed: bool, run: &str) -> Finding {
        let verdict = if passed {
            Verdict::Met
        } else {
            Verdict::NotMet
        };
        self.seen(Proof::Test, verdict, run)
    }

    /// The finding names the kind of evidence that was there, not the one owed.
    fn seen(&self, proof: Proof, verdict: Verdict, source: &str) -> Finding {
        let text = self.text.clone();
        Self { text, proof }.found(verdict, source)
    }

    /// The host checked the line in the way it asks for.
    #[must_use]
    pub fn met(&self, source: &str) -> Finding {
        self.found(Verdict::Met, source)
    }

    #[must_use]
    pub fn found(&self, verdict: Verdict, source: &str) -> Finding {
        Finding {
            criterion: self.clone(),
            verdict,
            source: source.into(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Met,
    NotMet,
    /// It could not be checked here. This is no failure of the work.
    Undecided,
}

/// What the host saw about one line.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Finding {
    pub criterion: Criterion,
    pub verdict: Verdict,
    /// The run, digest or receipt behind it. Without one a met line counts as unproved.
    pub source: String,
}

/// The core's side. It looks for itself: a worker's report only says where.
pub trait EvidenceChecker: Send + Sync {
    /// `claim` is where the worker says the evidence is, such as a path, the name of
    /// a test run or the ID of a delivery. [`Verdict::Undecided`] means that nobody can
    /// tell now, so look again before anything is repeated.
    fn check<'a>(&'a self, criterion: &'a Criterion, claim: &'a str) -> BoxFuture<'a, Finding>;
}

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

    /// The same in words, for the worker.
    #[must_use]
    pub const fn says(self) -> &'static str {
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
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Wider {
    Reach { asked: Reach, most: Reach },
    Scope(String),
}

impl fmt::Display for Wider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Reach { asked, most } => write!(f, "{asked:?} reaches further than {most:?}"),
            Self::Scope(name) => write!(f, "{name:?} lies outside the scope"),
        }
    }
}

impl std::error::Error for Wider {}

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
