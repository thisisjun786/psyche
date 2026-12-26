// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Pure run decisions. The caller performs effects in order and supplies events.
#![no_std]
#![forbid(unsafe_code, clippy::disallowed_methods, clippy::disallowed_types)]

extern crate alloc;
use alloc::{vec, vec::Vec};
use psyche_types::{Act, Kind};

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum State {
    Received,
    Preparing,
    Thinking,
    Compacting,
    Judging,
    Acting,
    Parked,
    Reviving,
    Stopping,
    Ended,
}

/// Ready and Started remember whether a person said yes, for rejudgment after a crash.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Mark {
    Proposed,
    Waiting,
    Answered,
    Ready(bool),
    Started(bool),
    Handed,
    Done,
    Blocked,
    Cut,
    Unknown,
}

/// `Not` requires proof the request cannot arrive later.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Found {
    Happened,
    Not,
    CannotTell,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Why {
    Open,
    Answer,
    Stopped,
    StillRunning,
    Limit,
    ModelFailed,
    KeepsDying,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ModelError {
    TooLong,
    Later,
    Fatal,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum Event {
    Go,
    Ready { attempt: u64 },
    Called { attempt: u64, kinds: Vec<Kind> },
    Answered { attempt: u64 },
    Failed { attempt: u64, error: ModelError },
    Compacted { attempt: u64, success: bool },
    Wake { attempt: u64 },
    Allowed { id: u64, rev: u64 },
    Denied { id: u64, rev: u64 },
    Ask { id: u64, rev: u64 },
    Unsure { id: u64, rev: u64 },
    Result { id: u64 },
    ChildDone { id: u64 },
    Yes { id: u64, rev: u64 },
    No { id: u64, rev: u64 },
    Said,
    Stop,
    Gone { sure: bool },
    PowerOn,
    Checked { id: u64, found: Found },
}

/// Write is a durability barrier. Dispatch consecutive Run effects concurrently.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Do {
    Write,
    Prepare { attempt: u64 },
    CallModel { attempt: u64 },
    Compact { attempt: u64 },
    WakeLater { attempt: u64 },
    Judge(Act),
    AskPerson(Act),
    Run(Act),
    Spawn(Act),
    Cut,
    Check(Act),
    CheckEarlier(Act),
    TellStopped,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct Limits {
    pub turns: u64,
    pub retries: u64,
    pub deaths: u64,
    pub all_deaths: u64,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct Run {
    pub limits: Limits,
    pub state: State,
    pub acts: Vec<(Act, Mark)>,
    pub cur: u64,
    pub attempt: u64,
    pub turns: u64,
    pub fails: u64,
    pub retry: bool,
    /// At most one compaction between successful model responses.
    pub compacted: bool,
    pub deaths: u64,
    pub all_deaths: u64,
    pub stop: bool,
    pub unread: bool,
    pub why: Why,
    pub cleared: u64,
}

impl Run {
    pub fn new(limits: Limits) -> Self {
        Self {
            limits,
            state: State::Received,
            acts: vec![],
            cur: 0,
            attempt: 0,
            turns: 0,
            fails: 0,
            retry: false,
            compacted: false,
            deaths: 0,
            all_deaths: 0,
            stop: false,
            unread: false,
            why: Why::Open,
            cleared: 0,
        }
    }

    fn get(&self, id: u64) -> Option<(Act, Mark)> {
        self.acts
            .get(usize::try_from(id).ok()?)
            .copied()
            .filter(|(a, _)| a.id == id)
    }

    fn waiting(&self, id: u64, rev: u64) -> bool {
        self.get(id)
            .is_some_and(|(a, m)| a.rev == rev && m == Mark::Waiting)
    }

    // Only called with ids already matched against an entry.
    fn mark(&mut self, id: u64, mark: Mark) {
        self.acts[id as usize].1 = mark;
    }

    fn first(&self, mark: Mark) -> Option<Act> {
        self.acts.iter().find(|(_, m)| *m == mark).map(|(a, _)| *a)
    }

    fn started(&self) -> Option<Act> {
        self.acts
            .iter()
            .find(|(_, m)| matches!(m, Mark::Started(_)))
            .map(|(a, _)| *a)
    }

    fn outstanding(&self) -> bool {
        self.acts
            .iter()
            .any(|(_, m)| matches!(m, Mark::Waiting | Mark::Handed))
    }

    fn end(&mut self, why: Why) -> Vec<Do> {
        for (a, m) in &mut self.acts {
            *m = match (*m, a.kind) {
                (Mark::Started(_), Kind::Outward) => Mark::Unknown,
                (Mark::Started(_) | Mark::Handed, _) => Mark::Cut,
                (Mark::Proposed | Mark::Waiting | Mark::Answered | Mark::Ready(_), _) => {
                    Mark::Blocked
                }
                (Mark::Done | Mark::Blocked | Mark::Cut | Mark::Unknown, _) => *m,
            };
        }
        self.state = State::Ended;
        self.why = why;
        self.retry = false;
        vec![Do::Cut, Do::Write]
    }

    fn prepare(&mut self) -> Vec<Do> {
        if self.turns >= self.limits.turns || self.attempt == u64::MAX {
            return self.end(Why::Limit);
        }
        self.attempt += 1;
        self.retry = false;
        self.state = State::Preparing;
        vec![
            Do::Write,
            Do::Prepare {
                attempt: self.attempt,
            },
        ]
    }

    fn start(&mut self) -> Vec<Do> {
        let mut effects = vec![Do::Write];
        for (a, m) in &mut self.acts {
            if let Mark::Ready(said) = *m {
                *m = Mark::Started(said);
                effects.push(Do::Run(*a));
            }
        }
        self.state = State::Acting;
        effects
    }

    // Finish a batch before judging any non-read. A pending answer takes priority.
    fn settle(&mut self) -> Vec<Do> {
        if self.unread && !self.retry {
            for (_, m) in &mut self.acts {
                *m = match *m {
                    Mark::Proposed | Mark::Ready(false) => Mark::Blocked,
                    Mark::Ready(true) => Mark::Answered,
                    other => other,
                };
            }
            return self.prepare();
        }
        let next = self
            .first(Mark::Answered)
            .or_else(|| self.first(Mark::Proposed));
        let ready = self.acts.iter().any(|(_, m)| matches!(m, Mark::Ready(_)));
        if ready && next.is_none_or(|a| a.kind != Kind::Read) {
            return self.start();
        }
        if let Some(a) = next {
            self.cur = a.id;
            self.state = State::Judging;
            return vec![Do::Write, Do::Judge(a)];
        }
        if self.retry || self.outstanding() {
            self.state = State::Parked;
            return vec![Do::Write];
        }
        self.prepare()
    }

    fn arrived(&mut self) -> Vec<Do> {
        if self.state == State::Parked {
            self.settle()
        } else {
            vec![Do::Write]
        }
    }

    fn settle_with(&mut self, extra: Do) -> Vec<Do> {
        let mut effects = self.settle();
        if self.state != State::Ended {
            effects.insert(1, extra);
        }
        effects
    }

    fn power_on(&mut self) -> Vec<Do> {
        let mut effects = match self.state {
            State::Ended => return vec![],
            State::Stopping => return vec![Do::Cut],
            State::Parked => vec![],
            State::Received
            | State::Preparing
            | State::Thinking
            | State::Judging
            | State::Acting
            | State::Compacting
            | State::Reviving => {
                let exhausted = self.deaths == u64::MAX || self.all_deaths == u64::MAX;
                self.deaths = self.deaths.saturating_add(1);
                self.all_deaths = self.all_deaths.saturating_add(1);
                if exhausted
                    || self.deaths > self.limits.deaths
                    || self.all_deaths > self.limits.all_deaths
                {
                    return self.end(Why::KeepsDying);
                }
                let mut cut = false;
                for (a, m) in &mut self.acts {
                    if let Mark::Ready(said) | Mark::Started(said) = *m
                        && (a.kind == Kind::Read || matches!(m, Mark::Ready(_)))
                    {
                        cut |= matches!(m, Mark::Started(_));
                        *m = if said { Mark::Answered } else { Mark::Proposed };
                    }
                }
                if self.state == State::Compacting {
                    vec![Do::Write, Do::Compact { attempt: self.attempt }]
                } else if self.started().is_some() {
                    self.state = State::Reviving;
                    vec![Do::Write, Do::Cut]
                } else {
                    let mut effects = self.settle();
                    if cut {
                        effects.insert(0, Do::Cut);
                    }
                    effects
                }
            }
        };
        if self.state == State::Ended {
            return effects;
        }
        for (a, m) in &self.acts {
            match m {
                Mark::Waiting => effects.push(Do::AskPerson(*a)),
                Mark::Handed => effects.push(Do::Spawn(*a)),
                _ => {}
            }
        }
        if self.retry {
            effects.push(Do::WakeLater {
                attempt: self.attempt,
            });
        }
        effects
    }

    /// Apply one event. Stale replies and events after termination have no effects.
    pub fn on(&mut self, event: Event) -> Vec<Do> {
        if self.state == State::Ended {
            return vec![];
        }
        let live = self.state != State::Stopping;
        match event {
            Event::PowerOn => return self.power_on(),
            Event::Said if live => {
                self.retry = false;
                self.unread = true;
            }
            Event::Stop if live => {
                self.stop = true;
                self.retry = false;
                self.state = State::Stopping;
                return vec![Do::Write, Do::Cut];
            }
            Event::Yes { id, rev } if live && self.waiting(id, rev) => {
                self.deaths = 0;
                self.mark(id, Mark::Answered);
                return self.arrived();
            }
            Event::No { id, rev } if live && self.waiting(id, rev) => {
                self.deaths = 0;
                self.mark(id, Mark::Blocked);
                return self.arrived();
            }
            Event::ChildDone { id }
                if live && self.get(id).is_some_and(|(_, m)| m == Mark::Handed) =>
            {
                self.deaths = 0;
                self.mark(id, Mark::Done);
                return self.arrived();
            }
            Event::Wake { attempt } if live && self.retry && attempt == self.attempt => {
                self.retry = false;
                return self.arrived();
            }
            _ => {}
        }
        let current = self.get(self.cur);
        let judged = |id, rev| {
            current.filter(|(a, m)| {
                a.id == id && a.rev == rev && matches!(m, Mark::Proposed | Mark::Answered)
            })
        };
        let running = |id| {
            self.get(id)
                .is_some_and(|(_, m)| matches!(m, Mark::Started(_)))
        };
        match (self.state, event) {
            (State::Received, Event::Go) => self.prepare(),
            (State::Preparing, Event::Ready { attempt }) if attempt == self.attempt => {
                self.state = State::Thinking;
                vec![Do::Write, Do::CallModel { attempt }]
            }
            (State::Thinking, Event::Called { attempt, kinds }) if attempt == self.attempt => {
                self.compacted = false;
                self.unread = false;
                self.fails = 0;
                self.turns += 1;
                for kind in kinds {
                    self.acts.push((
                        Act {
                            id: self.acts.len() as u64,
                            rev: 0,
                            kind,
                        },
                        Mark::Proposed,
                    ));
                }
                self.settle()
            }
            (State::Thinking, Event::Answered { attempt }) if attempt == self.attempt => {
                self.compacted = false;
                self.unread = false;
                self.fails = 0;
                self.turns += 1;
                if self.first(Mark::Answered).is_some() || self.outstanding() {
                    self.settle()
                } else {
                    self.end(Why::Answer)
                }
            }
            (State::Thinking, Event::Failed { attempt, error }) if attempt == self.attempt => {
                match error {
                    ModelError::TooLong if !self.compacted => {
                        self.state = State::Compacting;
                        self.compacted = true;
                        return vec![Do::Write, Do::Compact { attempt }];
                    }
                    ModelError::Later if self.fails < self.limits.retries => {}
                    ModelError::Fatal | ModelError::TooLong | ModelError::Later => return self.end(Why::ModelFailed),
                }
                self.fails += 1;
                self.retry = true;
                let mut effects = self.settle();
                effects.push(Do::WakeLater { attempt });
                effects
            }
            (State::Compacting, Event::Compacted { attempt, success }) if attempt == self.attempt => {
                if success { self.prepare() } else { self.end(Why::ModelFailed) }
            }
            (State::Judging, Event::Allowed { id, rev }) => match judged(id, rev) {
                Some((a, _)) if a.kind == Kind::Child => {
                    self.mark(id, Mark::Handed);
                    self.settle_with(Do::Spawn(a))
                }
                Some((a, m)) => {
                    self.mark(id, Mark::Ready(m == Mark::Answered));
                    if a.kind == Kind::Outward {
                        self.start()
                    } else {
                        self.settle()
                    }
                }
                None => vec![],
            },
            (State::Judging, Event::Denied { id, rev }) if judged(id, rev).is_some() => {
                self.mark(id, Mark::Blocked);
                self.settle()
            }
            (State::Judging, Event::Ask { id, rev })
                if judged(id, rev).is_some_and(|(_, m)| m == Mark::Proposed) =>
            {
                self.mark(id, Mark::Waiting);
                self.settle_with(Do::AskPerson(self.acts[id as usize].0))
            }
            (State::Judging, Event::Unsure { id, rev })
                if judged(id, rev).is_some_and(|(_, m)| m == Mark::Proposed) =>
            {
                self.state = State::Reviving;
                vec![Do::Write, Do::CheckEarlier(self.acts[id as usize].0)]
            }
            (State::Acting, Event::Result { id }) if running(id) => {
                self.deaths = 0;
                self.mark(id, Mark::Done);
                if self.started().is_some() {
                    vec![Do::Write]
                } else {
                    self.settle()
                }
            }
            (State::Stopping, Event::Result { id }) if running(id) => {
                self.mark(id, Mark::Done);
                vec![Do::Write]
            }
            (State::Reviving, Event::Gone { sure }) => match self.started() {
                Some(a) if sure => vec![Do::Check(a)],
                Some(a) => {
                    self.mark(a.id, Mark::Unknown);
                    self.settle()
                }
                None => vec![],
            },
            (State::Reviving, Event::Checked { id, found }) if running(id) => {
                match found {
                    Found::Happened => self.mark(id, Mark::Done),
                    Found::CannotTell => self.mark(id, Mark::Unknown),
                    Found::Not => {
                        let (a, mark) = &mut self.acts[id as usize];
                        if a.rev == u64::MAX {
                            return self.end(Why::Limit);
                        }
                        a.rev += 1;
                        *mark = Mark::Proposed;
                    }
                }
                self.settle()
            }
            (State::Reviving, Event::Checked { id, found })
                if current.is_some_and(|(a, m)| a.id == id && m == Mark::Proposed) =>
            {
                match found {
                    Found::Happened | Found::Not => {
                        if self.cleared == u64::MAX {
                            return self.end(Why::Limit);
                        }
                        self.cleared += 1;
                        if found == Found::Happened {
                            self.mark(id, Mark::Blocked);
                        }
                        self.settle()
                    }
                    Found::CannotTell => {
                        self.mark(id, Mark::Waiting);
                        self.settle_with(Do::AskPerson(self.acts[id as usize].0))
                    }
                }
            }
            (State::Stopping, Event::Gone { sure: true }) => {
                let mut effects = self.end(Why::Stopped);
                effects.push(Do::TellStopped);
                effects
            }
            (State::Stopping, Event::Gone { sure: false }) => self.end(Why::StillRunning),
            (State::Thinking | State::Parked | State::Judging, Event::Said) => self.settle(),
            (State::Acting, Event::Said)
                if self.started().is_some_and(|a| a.kind == Kind::Read) =>
            {
                for (_, m) in &mut self.acts {
                    if matches!(m, Mark::Started(_)) {
                        *m = Mark::Cut;
                    }
                }
                let mut effects = self.settle();
                effects.insert(0, Do::Cut);
                effects
            }
            (State::Received | State::Preparing | State::Compacting | State::Reviving | State::Acting, Event::Said) => {
                vec![Do::Write]
            }
            _ => vec![],
        }
    }
}
