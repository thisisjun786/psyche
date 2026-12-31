// SPDX-License-Identifier: AGPL-3.0-only
//! Pure run decisions. The caller performs effects in order and supplies events.
#![no_std]
#![forbid(unsafe_code, clippy::disallowed_methods, clippy::disallowed_types)]

extern crate alloc;
use alloc::{vec, vec::Vec};
use psys_types::{Act, Delivery, Kind, MessageId};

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

pub use psys_types::events::{Event, Found, ModelError};

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Why {
    Open,
    Answer,
    Stopped,
    StillRunning,
    Limit,
    ModelFailed,
    MalformedStream,
    LocalPolicyBlock,
    CutOff,
    KeepsDying,
}

/// Write is a durability barrier. Dispatch consecutive Run effects concurrently.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Do {
    Write,
    Prepare { attempt: u64 },
    CallModel { attempt: u64 },
    Compact { attempt: u64 },
    ReportFailure { attempt: u64 },
    ReturnUnread { id: MessageId, delivery: Delivery },
    WakeLater { attempt: u64 },
    Judge(Act),
    AskPerson(Act),
    Run(Act),
    Spawn(Act),
    Cut(u64),
    Checkpoint(Shutdown),
    Check(Act),
    CheckEarlier(Act),
    TellStopped,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct Shutdown(u64);

impl Shutdown {
    pub fn cut(self) -> u64 {
        self.0
    }

    /// Persist the crash count (or final outcome) before attempting another
    /// potentially fatal cancellation. A failed write must still cancel.
    pub fn execute<E>(
        self,
        persist: impl FnOnce() -> Result<(), E>,
        cut: impl FnOnce(),
    ) -> Result<(), E> {
        let result = persist();
        cut();
        result
    }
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
    pub failure_reported: bool,
    pub deaths: u64,
    pub all_deaths: u64,
    pub stop: bool,
    /// Arrival order, including any message reserved by the active request.
    pub unread: Vec<(MessageId, Delivery)>,
    /// The host appends this message by id when preparing the request.
    pub reading: Option<MessageId>,
    /// A successful model response acknowledges its reserved message exactly once.
    pub consumed: Vec<MessageId>,
    pub why: Why,
    /// Cut reads awaiting confirmation and workers reported on StillRunning.
    pub survivors: Vec<Act>,
    pub cleared: u64,
    confirmed_gone: bool,
    interrupting: bool,
    /// Last cancellation issued in this run, including a checkpoint.
    pub cuts: u64,
    /// A child finished or a person refused after the current request was sent.
    unseen_outcome: bool,
    risk_questions: Vec<Act>,
    /// Children that the model works alongside instead of waiting for.
    pub background: Vec<u64>,
    /// The model answered and nothing has happened since.
    resting: bool,
}

impl Run {
    /// Reconstruct the state and the final transition's decisions without executing any.
    /// For crash recovery feed `PowerOn` to the restored state before dispatching work.
    pub fn restore(limits: Limits, events: impl IntoIterator<Item = Event>) -> (Self, Vec<Do>) {
        let mut run = Self::new(limits);
        let mut last = vec![];
        for event in events {
            last = run.on(event);
        }
        (run, last)
    }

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
            failure_reported: false,
            deaths: 0,
            all_deaths: 0,
            stop: false,
            unread: vec![],
            reading: None,
            consumed: vec![],
            why: Why::Open,
            survivors: vec![],
            cleared: 0,
            confirmed_gone: false,
            interrupting: false,
            cuts: 0,
            unseen_outcome: false,
            risk_questions: vec![],
            background: vec![],
            resting: false,
        }
    }

    fn get(&self, id: u64) -> Option<(Act, Mark)> {
        self.acts
            .get(usize::try_from(id).ok()?)
            .copied()
            .filter(|(a, _)| a.id == id)
    }

    /// Suppress the earlier-outcome prompt only for this explicitly accepted
    /// risk. The normal gate and all vetoes still apply.
    pub fn accepted_risk(&self, act: Act) -> bool {
        self.get(act.id) == Some((act, Mark::Answered)) && self.risk_questions.contains(&act)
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

    /// Whether the next request has to wait. A child in the background holds it
    /// back only while the model has nothing left to say or cannot be reached.
    fn held(&self) -> bool {
        let idle = self.resting || self.failure_reported;
        self.acts.iter().any(|(a, m)| match m {
            Mark::Waiting => true,
            Mark::Handed => idle || !self.background.contains(&a.id),
            _ => false,
        })
    }

    fn next_cut(&mut self) -> u64 {
        self.cuts += 1;
        self.confirmed_gone = false;
        self.cuts
    }

    fn end(&mut self, why: Why) -> Vec<Do> {
        let mut effects = self.finish(why);
        effects.insert(0, Do::Cut(self.next_cut()));
        effects
    }

    fn finish(&mut self, why: Why) -> Vec<Do> {
        self.interrupting = false;
        if why != Why::StillRunning {
            self.survivors.clear();
        }
        if why == Why::StillRunning {
            self.survivors.extend(
                self.acts.iter().filter_map(|(a, m)| {
                    matches!(m, Mark::Started(_) | Mark::Handed).then_some(*a)
                }),
            );
        }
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
        self.reading = None;
        let mut effects = Vec::from([Do::Write]);
        effects.extend(
            self.unread
                .iter()
                .map(|&(id, delivery)| Do::ReturnUnread { id, delivery }),
        );
        effects
    }

    fn model_failed(&mut self) -> Vec<Do> {
        if !self.outstanding() && self.first(Mark::Answered).is_none() {
            return self.end(Why::ModelFailed);
        }
        self.failure_reported = true;
        self.retry = false;
        self.reading = None;
        self.settle_with(Do::ReportFailure {
            attempt: self.attempt,
        })
    }

    fn pending(&self, delivery: Delivery) -> Option<MessageId> {
        self.unread
            .iter()
            .find(|(_, kind)| *kind == delivery)
            .map(|(id, _)| *id)
    }

    fn acknowledge(&mut self) {
        if let Some(id) = self.reading.take() {
            self.unread.retain(|(other, _)| *other != id);
            self.consumed.push(id);
        }
    }

    fn prepare(&mut self) -> Vec<Do> {
        if self.turns >= self.limits.turns || self.attempt == u64::MAX {
            return self.end(Why::Limit);
        }
        self.reading = self
            .pending(Delivery::Immediate)
            .or(self.reading)
            .or_else(|| self.pending(Delivery::Boundary));
        self.attempt += 1;
        self.failure_reported = false;
        self.resting = false;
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
        if self.pending(Delivery::Immediate).is_some() && !self.retry && !self.failure_reported {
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
        if !self.retry && self.reading.is_some() {
            return self.prepare();
        }
        if self.retry || self.held() {
            // A question may stay open for days. Nothing that was already said waits for its answer.
            if !self.retry && !self.failure_reported && !self.unread.is_empty() {
                self.reading = self
                    .pending(Delivery::Boundary)
                    .or_else(|| self.pending(Delivery::FollowUp));
                return self.prepare();
            }
            self.state = State::Parked;
            return vec![Do::Write];
        }
        self.prepare()
    }

    fn arrived(&mut self) -> Vec<Do> {
        self.resting = false;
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
        self.confirmed_gone = false;
        let mut effects = match self.state {
            State::Ended => return vec![],
            State::Parked => vec![],
            State::Compacting if self.retry => vec![],
            State::Stopping
            | State::Received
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
                    if self.state != State::Stopping {
                        self.state = State::Stopping;
                        self.stop = true;
                        self.retry = false;
                        self.why = Why::KeepsDying;
                        return vec![Do::Checkpoint(Shutdown(self.next_cut()))];
                    }
                    let mut final_effects = self.finish(Why::StillRunning);
                    final_effects[0] = Do::Checkpoint(Shutdown(self.next_cut()));
                    return final_effects;
                }
                if self.state == State::Stopping {
                    return vec![Do::Checkpoint(Shutdown(self.next_cut()))];
                }
                for (_, m) in &mut self.acts {
                    if let Mark::Ready(said) = *m {
                        *m = if said { Mark::Answered } else { Mark::Proposed };
                    }
                }
                if self.state == State::Compacting {
                    vec![
                        Do::Write,
                        Do::Compact {
                            attempt: self.attempt,
                        },
                    ]
                } else if self.started().is_some() || !self.survivors.is_empty() {
                    self.state = State::Reviving;
                    vec![Do::Write, Do::Cut(self.next_cut())]
                } else {
                    self.settle()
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

    /// The host must reconcile these workers before resuming the model.
    pub fn interrupting(&self) -> bool {
        self.interrupting && self.state == State::Reviving
    }

    fn said(&mut self, id: MessageId, delivery: Delivery) -> Vec<Do> {
        if self.consumed.contains(&id) || self.unread.iter().any(|(other, _)| *other == id) {
            return vec![];
        }
        self.unread.push((id, delivery));
        if self.state == State::Compacting && self.retry {
            // The rejected request still needs shortening. Keep the provider
            // wait armed and place even immediate words after the cut.
            return vec![Do::Write];
        }
        if self.state == State::Parked {
            if delivery == Delivery::FollowUp
                && self.reading.is_none()
                && self.pending(Delivery::Boundary).is_none()
            {
                self.reading = self.pending(Delivery::FollowUp);
            }
            return self.prepare();
        }
        match delivery {
            Delivery::FollowUp => return vec![Do::Write],
            Delivery::Boundary => return vec![Do::Write],
            Delivery::Immediate => self.retry = false,
        }
        match self.state {
            State::Thinking => {
                let mut effects = self.settle();
                if !matches!(effects.first(), Some(Do::Cut(_))) {
                    effects.insert(0, Do::Cut(self.next_cut()));
                }
                effects
            }
            State::Preparing | State::Judging => self.settle(),
            State::Acting => {
                // Discard late read replies immediately, but retain the full
                // set of workers until the matching cut is confirmed.
                for (act, mark) in &mut self.acts {
                    if act.kind == Kind::Read && matches!(mark, Mark::Started(_)) {
                        self.survivors.push(*act);
                        *mark = Mark::Cut;
                    }
                }
                self.interrupting = true;
                self.state = State::Reviving;
                vec![Do::Write, Do::Cut(self.next_cut())]
            }
            _ => vec![Do::Write],
        }
    }

    /// Recover terminal notifications by stable message id without issuing a new cut.
    pub fn terminal_notifications(&self) -> Vec<Do> {
        if self.state != State::Ended {
            return vec![];
        }
        let mut effects: Vec<_> = self
            .unread
            .iter()
            .map(|&(id, delivery)| Do::ReturnUnread { id, delivery })
            .collect();
        if self.why == Why::Stopped {
            effects.push(Do::TellStopped);
        }
        effects
    }

    /// Validate a worker callback against the effect and recovery generation
    /// captured at dispatch. Journal only accepted events. Replaying a journal
    /// uses `on` directly because the original handles no longer exist.
    pub fn worker_reply(&mut self, generation: u64, effect: Do, event: Event) -> Vec<Do> {
        if self.all_deaths != generation {
            return vec![];
        }
        let valid = match (effect, &event) {
            (Do::Run(a), Event::Result { id })
            | (Do::Spawn(a), Event::ChildDone { id })
            | (Do::Check(a) | Do::CheckEarlier(a), Event::Checked { id, .. }) => {
                a.id == *id && self.get(*id).is_some_and(|(current, _)| current == a)
            }
            (Do::Cut(id) | Do::Checkpoint(Shutdown(id)), Event::Gone { cut, .. }) => id == *cut,
            _ => false,
        };
        if valid { self.on(event) } else { vec![] }
    }

    /// Optional model work can fall back to the original request on exhaustion.
    pub fn can_retry(&self) -> bool {
        self.fails < self.limits.retries
    }

    /// Apply one event. Stale replies and events after termination have no effects.
    pub fn on(&mut self, event: Event) -> Vec<Do> {
        // Check here too: replay and live dispatch must accept the same input.
        if let Event::Gone { cut, .. } = &event
            && (*cut != self.cuts || self.confirmed_gone)
        {
            return vec![];
        }
        if self.state == State::Ended {
            return vec![];
        }
        let live = self.state != State::Stopping;
        match event {
            Event::PowerOn => return self.power_on(),
            Event::Said { id, delivery } if live => return self.said(id, delivery),
            Event::Stop if live => {
                self.stop = true;
                self.retry = false;
                self.state = State::Stopping;
                // Cancellation must run even if the following write fails.
                return vec![Do::Cut(self.next_cut()), Do::Write];
            }
            Event::Yes { id, rev } if live && self.waiting(id, rev) => {
                self.deaths = 0;
                self.mark(id, Mark::Answered);
                return self.arrived();
            }
            Event::No { id, rev } if live && self.waiting(id, rev) => {
                self.deaths = 0;
                self.mark(id, Mark::Blocked);
                self.unseen_outcome |= self.state == State::Thinking;
                return self.arrived();
            }
            Event::ChildDone { id }
                if live && self.get(id).is_some_and(|(_, m)| m == Mark::Handed) =>
            {
                self.deaths = 0;
                self.mark(id, Mark::Done);
                self.unseen_outcome |= self.state == State::Thinking;
                return self.arrived();
            }
            Event::Wake { attempt } if live && self.retry && attempt == self.attempt => {
                self.retry = false;
                if self.state == State::Compacting {
                    return vec![Do::Write, Do::Compact { attempt }];
                }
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
                self.unseen_outcome = false;
                vec![Do::Write, Do::CallModel { attempt }]
            }
            (State::Thinking, Event::Called { attempt, kinds }) if attempt == self.attempt => {
                self.compacted = false;
                self.acknowledge();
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
            (State::Thinking, Event::CutOff { attempt, .. }) if attempt == self.attempt => {
                self.turns += 1;
                self.end(Why::CutOff)
            }
            (State::Thinking, Event::Answered { attempt }) if attempt == self.attempt => {
                self.compacted = false;
                self.acknowledge();
                self.fails = 0;
                self.turns += 1;
                if self.first(Mark::Answered).is_some() || self.outstanding() {
                    self.resting = !self.unseen_outcome;
                    self.settle()
                } else if self.unseen_outcome || !self.unread.is_empty() {
                    if self.pending(Delivery::Boundary).is_none()
                        && self.pending(Delivery::Immediate).is_none()
                    {
                        self.reading = self.pending(Delivery::FollowUp);
                    }
                    self.prepare()
                } else {
                    self.end(Why::Answer)
                }
            }
            (State::Thinking | State::Compacting, Event::Failed { attempt, error })
                if attempt == self.attempt && !self.retry =>
            {
                match error {
                    ModelError::TooLong if !self.compacted => {
                        self.state = State::Compacting;
                        self.compacted = true;
                        return vec![Do::Write, Do::Compact { attempt }];
                    }
                    ModelError::Later | ModelError::MalformedStream if self.can_retry() => {}
                    ModelError::MalformedStream => return self.end(Why::MalformedStream),
                    ModelError::LocalPolicyBlock => return self.end(Why::LocalPolicyBlock),
                    ModelError::Fatal | ModelError::TooLong | ModelError::Later => {
                        return self.model_failed();
                    }
                }
                self.fails += 1;
                self.retry = true;
                let mut effects = if self.state == State::Compacting {
                    vec![Do::Write]
                } else {
                    self.settle()
                };
                effects.push(Do::WakeLater { attempt });
                effects
            }
            (State::Compacting, Event::Compacted { attempt, success })
                if attempt == self.attempt && !self.retry =>
            {
                if success {
                    self.prepare()
                } else {
                    self.model_failed()
                }
            }
            (State::Judging, Event::Background { id, rev })
                if judged(id, rev).is_some_and(|(a, _)| a.kind == Kind::Child) =>
            {
                self.mark(id, Mark::Handed);
                self.background.push(id);
                self.settle_with(Do::Spawn(self.acts[id as usize].0))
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
            // Older journals hold PolicyBlocked. It refuses the call like the rest.
            (
                State::Judging,
                Event::Denied { id, rev }
                | Event::PolicyDenied { id, rev }
                | Event::PolicyBlocked { id, rev },
            ) if judged(id, rev).is_some() => {
                self.mark(id, Mark::Blocked);
                self.settle()
            }
            (State::Judging, decision @ (Event::Ask { id, rev } | Event::Unsure { id, rev }))
                if judged(id, rev).is_some() =>
            {
                if matches!(decision, Event::Unsure { .. })
                    && self.accepted_risk(self.acts[id as usize].0)
                {
                    return vec![Do::Judge(self.acts[id as usize].0)];
                }
                let (act, mark) = &mut self.acts[id as usize];
                if *mark == Mark::Answered {
                    let Some(next) = rev.checked_add(1) else {
                        return self.end(Why::Limit);
                    };
                    act.rev = next;
                }
                if matches!(decision, Event::Unsure { .. }) {
                    *mark = Mark::Proposed;
                    self.state = State::Reviving;
                    vec![Do::Write, Do::CheckEarlier(*act)]
                } else {
                    *mark = Mark::Waiting;
                    let question = *act;
                    self.settle_with(Do::AskPerson(question))
                }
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
            (State::Reviving, Event::Gone { sure: false, .. }) if self.interrupting => {
                self.end(Why::StillRunning)
            }
            (State::Reviving, Event::Gone { sure: true, .. }) if !self.survivors.is_empty() => {
                self.survivors.clear();
                self.interrupting = false;
                self.settle()
            }
            (State::Reviving, Event::Gone { sure, .. }) => match self.started() {
                Some(a) if a.kind == Kind::Read => {
                    if !sure {
                        return self.end(Why::StillRunning);
                    }
                    let interrupted = self.pending(Delivery::Immediate).is_some()
                        && !self.retry
                        && !self.failure_reported;
                    for (_, mark) in &mut self.acts {
                        if let Mark::Started(approved) = *mark {
                            *mark = if approved {
                                Mark::Answered
                            } else if interrupted {
                                Mark::Cut
                            } else {
                                Mark::Proposed
                            };
                        }
                    }
                    self.interrupting = false;
                    self.settle()
                }
                Some(a) if sure => {
                    self.confirmed_gone = true;
                    vec![Do::Write, Do::Check(a)]
                }
                Some(a) => {
                    self.mark(a.id, Mark::Unknown);
                    self.settle()
                }
                None => vec![],
            },
            (State::Reviving, Event::Checked { id, found })
                if running(id) && self.confirmed_gone =>
            {
                self.confirmed_gone = false;
                match found {
                    Found::Happened => self.mark(id, Mark::Done),
                    Found::CannotTell => self.mark(id, Mark::Unknown),
                    Found::Not if self.interrupting => self.mark(id, Mark::Blocked),
                    Found::Not => {
                        let (a, mark) = &mut self.acts[id as usize];
                        if a.rev == u64::MAX {
                            return self.end(Why::Limit);
                        }
                        a.rev += 1;
                        *mark = Mark::Proposed;
                    }
                }
                self.interrupting = false;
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
                        self.risk_questions.push(self.acts[id as usize].0);
                        self.mark(id, Mark::Waiting);
                        self.settle_with(Do::AskPerson(self.acts[id as usize].0))
                    }
                }
            }
            (State::Stopping, Event::Gone { sure: true, .. }) => {
                if self.why == Why::KeepsDying {
                    return self.finish(Why::KeepsDying);
                }
                let mut effects = self.end(Why::Stopped);
                effects.push(Do::TellStopped);
                effects
            }
            (State::Stopping, Event::Gone { sure: false, .. }) => self.end(Why::StillRunning),
            _ => vec![],
        }
    }
}
