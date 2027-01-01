// SPDX-License-Identifier: AGPL-3.0-only
//! The only state machine for steps. Every change is an [`Event`]. The state is
//! worked out from the events alone, so whoever reads them sees the same thing.
//! Nothing here runs, waits, reads a clock or closes a goal.
use crate::{Criterion, Ending, Fault, Outcome, Plan, PlanError, Reports, Step, Why};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// One line of the ledger. Save it before acting on what caused it.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Event {
    Planned(Box<Plan>),
    Started {
        step: String,
        attempt: u32,
    },
    Ended {
        step: String,
        attempt: u32,
        ending: Ending,
        reports: Reports,
    },
    /// Its driver was lost while it ran.
    Interrupted {
        step: String,
    },
    /// What checking an unknown outcome found. Without reports it never happened.
    Settled {
        step: String,
        reports: Option<Reports>,
    },
    Skipped {
        step: String,
        reason: String,
    },
    /// The step runs once more, because of its own faults or those of `found_by`.
    Again {
        step: String,
        found_by: Option<String>,
    },
    StopAsked,
    Resumed,
}

/// What a step is doing now.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum State {
    /// Something it needs has no evidence yet.
    Waiting,
    Ready,
    Running,
    /// It was asked to stop. It may still be at work.
    Stopping,
    Done,
    Skipped(Why),
    Failed(Vec<Fault>),
    Stopped,
    /// An outward act may have happened. Find out, then call [`Ledger::settle`].
    OutcomeUnknown,
}

/// Whether the whole work stands still.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Halt {
    No,
    /// The stop was asked for and a step is still at work.
    Stopping,
    /// Every step that ran has ended.
    Stopped,
}

/// An output of an earlier step, by name and digest.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Input {
    pub step: String,
    pub name: String,
    pub digest: String,
}

/// Permission to run one step once. A later attempt makes it void.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Assignment {
    pub step: String,
    pub attempt: u32,
    pub inputs: Vec<Input>,
    /// Steps that were left out, so the worker knows what it does not get.
    pub absent: Vec<String>,
    /// What was wrong the last time.
    pub faults: Vec<Fault>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Blocker {
    Step {
        step: String,
        state: State,
    },
    /// An act that went out used something that has changed since. It is not
    /// repeated by itself.
    Outdated {
        step: String,
    },
}

/// What the core needs to decide whether it accepts the goal.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Standing {
    pub blockers: Vec<Blocker>,
    /// Shown even when nothing blocks. A skipped step never reads as a passed one.
    pub skipped: Vec<(String, Why)>,
}

impl Standing {
    /// The evidence is there. The goal stays open until the core accepts it.
    #[must_use]
    pub fn can_be_accepted(&self) -> bool {
        self.blockers.is_empty()
    }
}

/// A card as the ledger sees it: which of its lines are proved.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CardView {
    pub id: String,
    pub lines: Vec<(Criterion, bool)>,
}

impl CardView {
    #[must_use]
    pub fn proved(&self) -> bool {
        self.lines.iter().all(|(_, met)| *met)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum Refusal {
    #[error(transparent)]
    Plan(#[from] PlanError),
    #[error("the ledger does not begin with its plan")]
    NoPlan,
    #[error("there is no step {0:?}")]
    NoStep(String),
    #[error("{0} is not ready")]
    NotReady(String),
    #[error("{name} of {step} is missing or is no longer what was checked")]
    Changed { step: String, name: String },
    #[error("the work was stopped")]
    Stopped,
    #[error("a step is still running")]
    Running,
    #[error("another attempt has taken over {0}")]
    Late(String),
    #[error("a skipped step needs a reason")]
    NoReason,
    #[error("find out what {0} did first")]
    Unknown(String),
    #[error("the state of {0} does not allow this")]
    State(String),
    #[error("{found_by} does not rest on {step}")]
    NotTheCause { step: String, found_by: String },
}

#[derive(Clone, Debug)]
enum Phase {
    Open,
    Running,
    Ended(Outcome),
}

#[derive(Clone, Debug)]
struct Record {
    phase: Phase,
    attempt: u32,
    /// The event that ended it. Steps that used it remember this number.
    ended: usize,
    used: BTreeMap<String, usize>,
    reports: Reports,
    faults: Vec<Fault>,
}

#[derive(Clone, Debug)]
pub struct Ledger {
    plan: Plan,
    order: Vec<usize>,
    records: BTreeMap<String, Record>,
    events: Vec<Event>,
    stopping: bool,
}

impl Ledger {
    /// # Errors
    /// Names what the plan lacks. Nothing has started then.
    pub fn new(plan: Plan) -> Result<Self, Refusal> {
        Self::replay([Event::Planned(Box::new(plan))])
    }

    /// Read a saved ledger. Each event is checked like the change it records.
    ///
    /// # Errors
    /// The events do not belong together in this order.
    pub fn replay(events: impl IntoIterator<Item = Event>) -> Result<Self, Refusal> {
        let mut events = events.into_iter();
        let Some(Event::Planned(plan)) = events.next() else {
            return Err(Refusal::NoPlan);
        };
        let open = |step: &Step| {
            let record = Record {
                phase: Phase::Open,
                attempt: 0,
                ended: 0,
                used: BTreeMap::new(),
                reports: Reports::default(),
                faults: Vec::new(),
            };
            (step.id.clone(), record)
        };
        let mut ledger = Self {
            order: plan.order()?,
            records: plan.steps.iter().map(open).collect(),
            events: vec![Event::Planned(plan.clone())],
            plan: *plan,
            stopping: false,
        };
        for event in events {
            ledger.apply(event)?;
        }
        Ok(ledger)
    }

    #[must_use]
    pub fn plan(&self) -> &Plan {
        &self.plan
    }

    #[must_use]
    pub fn events(&self) -> &[Event] {
        &self.events
    }

    /// What the step told when it last ended.
    #[must_use]
    pub fn reports(&self, step: &str) -> Option<&Reports> {
        self.records.get(step).map(|record| &record.reports)
    }

    /// Every step, in an order that can run.
    #[must_use]
    pub fn states(&self) -> Vec<(&str, State)> {
        let usable = self.usable();
        self.steps()
            .map(|step| (step.id.as_str(), self.state_of(step, &usable)))
            .collect()
    }

    #[must_use]
    pub fn state(&self, step: &str) -> Option<State> {
        let step = self.step(step).ok()?;
        Some(self.state_of(step, &self.usable()))
    }

    /// The steps that can start now. They do not wait for one another.
    #[must_use]
    pub fn ready(&self) -> Vec<&str> {
        if self.stopping {
            return Vec::new();
        }
        let ready = |(id, state)| (state == State::Ready).then_some(id);
        self.states().into_iter().filter_map(ready).collect()
    }

    /// Start one step. `now` reads the current digest of an input, so that
    /// evidence that changed since it was checked stops the step here.
    ///
    /// # Errors
    /// The step is not ready, an input changed or the work was stopped.
    pub fn start(
        &mut self,
        step: &str,
        mut now: impl FnMut(&Input) -> Option<String>,
    ) -> Result<Assignment, Refusal> {
        self.startable(step, &self.usable())?;
        let mut assignment = self.assigned(self.step(step)?)?;
        assignment.attempt += 1;
        for input in &assignment.inputs {
            if now(input).as_ref() != Some(&input.digest) {
                return Err(Refusal::Changed {
                    step: input.step.clone(),
                    name: input.name.clone(),
                });
            }
        }
        self.apply(Event::Started {
            step: step.into(),
            attempt: assignment.attempt,
        })?;
        Ok(assignment)
    }

    /// What a step that runs now was started with, such as for a core that opened
    /// the ledger again.
    #[must_use]
    pub fn assignment(&self, step: &str) -> Option<Assignment> {
        let of = self.step(step).ok()?;
        let running = matches!(self.records[step].phase, Phase::Running);
        running.then(|| self.assigned(of).ok()).flatten()
    }

    fn assigned(&self, of: &Step) -> Result<Assignment, Refusal> {
        let mut inputs = Vec::new();
        let mut absent = Vec::new();
        for id in &of.needs {
            let record = &self.records[id];
            if matches!(record.phase, Phase::Ended(Outcome::Skipped(_))) {
                absent.push(id.clone());
                continue;
            }
            for slot in &self.step(id)?.gives {
                let handed = record.reports.handed.iter().find(|h| h.name == slot.name);
                inputs.push(Input {
                    step: id.clone(),
                    name: slot.name.clone(),
                    digest: handed.map(|h| h.digest.clone()).unwrap_or_default(),
                });
            }
        }
        let record = &self.records[&of.id];
        Ok(Assignment {
            step: of.id.clone(),
            attempt: record.attempt,
            inputs,
            absent,
            faults: record.faults.clone(),
        })
    }

    /// The worker has ended. Its evidence decides what that is worth.
    ///
    /// # Errors
    /// This attempt is not the one that runs.
    pub fn end(
        &mut self,
        step: &str,
        attempt: u32,
        ending: Ending,
        reports: Reports,
    ) -> Result<Outcome, Refusal> {
        self.apply(Event::Ended {
            step: step.into(),
            attempt,
            ending,
            reports,
        })?;
        self.outcome(step)
    }

    /// Call this once after a restart, when no earlier driver can be alive.
    /// A step with an outward act becomes unknown. Another one can run again.
    /// An answer that an old worker still sends comes too late.
    ///
    /// # Errors
    /// None for a ledger that was read whole.
    pub fn recover(&mut self) -> Result<Vec<String>, Refusal> {
        let lost: Vec<_> = self.running().map(String::from).collect();
        for step in &lost {
            self.apply(Event::Interrupted { step: step.clone() })?;
        }
        Ok(lost)
    }

    /// Record what checking an unknown outcome found: the evidence if the act
    /// happened, or nothing if it certainly did not. Evidence without the
    /// receipt leaves it unknown.
    ///
    /// # Errors
    /// The outcome of this step is not in doubt.
    pub fn settle(&mut self, step: &str, found: Option<Reports>) -> Result<State, Refusal> {
        self.apply(Event::Settled {
            step: step.into(),
            reports: found,
        })?;
        self.state(step).ok_or_else(|| Refusal::NoStep(step.into()))
    }

    /// Leave a step out. One that the method requires keeps blocking.
    ///
    /// # Errors
    /// There is no reason, or the step is done, running or unknown.
    pub fn skip(&mut self, step: &str, reason: &str) -> Result<(), Refusal> {
        self.apply(Event::Skipped {
            step: step.into(),
            reason: reason.trim().into(),
        })
    }

    /// Let a step that has ended run once more. Whatever used its result runs
    /// again after it, except acts that already went out.
    ///
    /// # Errors
    /// The step has not ended, or its outcome is unknown.
    pub fn again(&mut self, step: &str) -> Result<(), Refusal> {
        self.apply(Event::Again {
            step: step.into(),
            found_by: None,
        })
    }

    /// Give the faults of a failed step to the earlier step that caused them.
    ///
    /// # Errors
    /// `found_by` has not failed or does not rest on `step`.
    pub fn send_back(&mut self, found_by: &str, step: &str) -> Result<(), Refusal> {
        self.apply(Event::Again {
            step: step.into(),
            found_by: Some(found_by.into()),
        })
    }

    /// Start nothing more. The host tells the running workers.
    pub fn stop(&mut self) -> Halt {
        if !self.stopping {
            self.stopping = true;
            self.events.push(Event::StopAsked);
        }
        self.halt()
    }

    /// Go on after a stop. Finished steps keep their evidence.
    ///
    /// # Errors
    /// A step has not confirmed that it ended.
    pub fn resume(&mut self) -> Result<(), Refusal> {
        if self.stopping {
            self.apply(Event::Resumed)?;
        }
        Ok(())
    }

    #[must_use]
    pub fn halt(&self) -> Halt {
        match (self.stopping, self.running().next()) {
            (false, _) => Halt::No,
            (true, Some(_)) => Halt::Stopping,
            (true, None) => Halt::Stopped,
        }
    }

    #[must_use]
    pub fn standing(&self) -> Standing {
        let usable = self.usable();
        let mut blockers = Vec::new();
        let mut skipped = Vec::new();
        for step in self.steps() {
            let state = self.state_of(step, &usable);
            if let State::Skipped(why) = &state {
                skipped.push((step.id.clone(), why.clone()));
            }
            let passed = match state {
                State::Done => true,
                State::Skipped(_) => step.optional,
                _ => false,
            };
            if !passed {
                let step = step.id.clone();
                blockers.push(Blocker::Step { step, state });
            } else if !self.current(&self.records[&step.id], &usable) {
                let step = step.id.clone();
                blockers.push(Blocker::Outdated { step });
            }
        }
        Standing { blockers, skipped }
    }

    /// The cards of the goal. This is read from the evidence each time and
    /// stored nowhere, so it cannot drift from the steps.
    #[must_use]
    pub fn cards(&self) -> Vec<CardView> {
        let usable = self.usable();
        let view = |card: &crate::Card| {
            let proves = |line: &Criterion| {
                self.steps()
                    .filter(|step| step.card.as_ref() == Some(&card.id))
                    .filter(|step| step.criteria.contains(line))
                    .all(|step| match self.state_of(step, &usable) {
                        State::Done => self.records[&step.id].reports.proves(line),
                        // A step that has to run owes the same line.
                        State::Skipped(_) => step.optional,
                        _ => false,
                    })
            };
            let lines = card.done_when.iter().map(|line| Criterion::read(line));
            CardView {
                id: card.id.clone(),
                lines: lines.map(|line| (line.clone(), proves(&line))).collect(),
            }
        };
        self.plan.cards.iter().map(view).collect()
    }

    /// The cards together with their state on the map. `state` reads the map now,
    /// because the ledger keeps no state of its own that could disagree with it.
    #[must_use]
    pub fn board<S>(&self, mut state: impl FnMut(&str) -> Option<S>) -> Vec<(CardView, Option<S>)> {
        let cards = self.cards().into_iter();
        cards
            .map(|card| {
                let state = state(&card.id);
                (card, state)
            })
            .collect()
    }

    fn steps(&self) -> impl Iterator<Item = &Step> {
        self.order.iter().map(|at| &self.plan.steps[*at])
    }

    pub(crate) fn step(&self, id: &str) -> Result<&Step, Refusal> {
        let mut steps = self.plan.steps.iter();
        steps
            .find(|step| step.id == id)
            .ok_or_else(|| Refusal::NoStep(id.into()))
    }

    fn running(&self) -> impl Iterator<Item = &str> {
        let running = |id: &&str| matches!(self.records[*id].phase, Phase::Running);
        self.steps().map(|step| step.id.as_str()).filter(running)
    }

    fn outcome(&self, step: &str) -> Result<Outcome, Refusal> {
        match self.records.get(step).map(|record| &record.phase) {
            Some(Phase::Ended(outcome)) => Ok(outcome.clone()),
            _ => Err(Refusal::State(step.into())),
        }
    }

    /// Whether everything a step used is still what it used.
    fn current(&self, record: &Record, usable: &BTreeSet<&str>) -> bool {
        let same = |(id, ended): (&String, &usize)| {
            usable.contains(id.as_str()) && self.records[id].ended == *ended
        };
        record.used.iter().all(same)
    }

    /// The steps that others can rest on. A result made from something that
    /// has changed since is none, unless it is an act that already went out.
    ///
    /// A skipped step hands over nothing, so what it needed is still owed to
    /// the steps after it.
    fn usable(&self) -> BTreeSet<&str> {
        self.usable_if(|step, usable| step.needs.iter().all(|id| usable.contains(id.as_str())))
    }

    /// `passes` decides whether a skipped step lets the ones after it go on.
    fn usable_if(&self, passes: impl Fn(&Step, &BTreeSet<&str>) -> bool) -> BTreeSet<&str> {
        let mut usable = BTreeSet::new();
        for step in self.steps() {
            let record = &self.records[&step.id];
            let ended = match &record.phase {
                Phase::Ended(Outcome::Done) => {
                    record.reports.went_out(step) || self.current(record, &usable)
                }
                Phase::Ended(Outcome::Skipped(_)) => {
                    step.optional && self.current(record, &usable) && passes(step, &usable)
                }
                _ => false,
            };
            if ended {
                usable.insert(step.id.as_str());
            }
        }
        usable
    }

    fn state_of(&self, step: &Step, usable: &BTreeSet<&str>) -> State {
        let record = &self.records[&step.id];
        let open = || {
            if step.needs.iter().all(|id| usable.contains(id.as_str())) {
                State::Ready
            } else {
                State::Waiting
            }
        };
        match &record.phase {
            Phase::Open => open(),
            Phase::Running if self.stopping => State::Stopping,
            Phase::Running => State::Running,
            Phase::Ended(Outcome::Unknown) => State::OutcomeUnknown,
            // An act that went out never becomes ready again by itself.
            Phase::Ended(_) if !self.current(record, usable) && !record.reports.went_out(step) => {
                open()
            }
            Phase::Ended(Outcome::Done) => State::Done,
            Phase::Ended(Outcome::Skipped(why)) => State::Skipped(why.clone()),
            Phase::Ended(Outcome::Failed(faults)) => State::Failed(faults.clone()),
            Phase::Ended(Outcome::Stopped) => State::Stopped,
        }
    }

    fn startable(&self, step: &str, usable: &BTreeSet<&str>) -> Result<(), Refusal> {
        if self.stopping {
            return Err(Refusal::Stopped);
        }
        match self.state_of(self.step(step)?, usable) {
            State::Ready => Ok(()),
            State::OutcomeUnknown => Err(Refusal::Unknown(step.into())),
            _ => Err(Refusal::NotReady(step.into())),
        }
    }

    fn rests_on(&self, step: &str, cause: &str) -> bool {
        let mut open = vec![step];
        let mut seen = BTreeSet::new();
        while let Some(id) = open.pop() {
            for needs in self.step(id).map(|step| &step.needs).into_iter().flatten() {
                if needs == cause {
                    return true;
                }
                if seen.insert(needs) {
                    open.push(needs);
                }
            }
        }
        false
    }

    /// Every change goes through here, a new one and a replayed one alike.
    fn apply(&mut self, event: Event) -> Result<(), Refusal> {
        let at = self.events.len();
        match &event {
            Event::Planned(_) => return Err(Refusal::NoPlan),
            Event::Started { step, attempt } => {
                // `start` has checked a new one. A saved ledger can hold a start
                // from when a skip did not pass on what it needed, and it must
                // stay readable. Its states follow the rule of today.
                self.startable(step, &self.usable_if(|_, _| true))?;
                let used = self.step(step)?.needs.iter();
                let used = used
                    .map(|id| (id.clone(), self.records[id].ended))
                    .collect();
                let record = self.record(step)?;
                if *attempt != record.attempt + 1 {
                    return Err(Refusal::Late(step.clone()));
                }
                record.phase = Phase::Running;
                record.attempt = *attempt;
                record.used = used;
                record.reports = Reports::default();
            }
            Event::Ended {
                step,
                attempt,
                ending,
                reports,
            } => {
                let outcome = reports.outcome(self.step(step)?, *ending);
                let record = self.record(step)?;
                if !matches!(record.phase, Phase::Running) || record.attempt != *attempt {
                    return Err(Refusal::Late(step.clone()));
                }
                record.finish(outcome, reports.clone(), at);
            }
            Event::Interrupted { step } => {
                let outward = self.step(step)?.outward;
                let record = self.record(step)?;
                if !matches!(record.phase, Phase::Running) {
                    return Err(Refusal::State(step.clone()));
                }
                if outward {
                    record.finish(Outcome::Unknown, Reports::default(), at);
                } else {
                    record.phase = Phase::Open;
                }
            }
            Event::Settled { step, reports } => {
                let of = self.step(step)?;
                let outcome = reports.as_ref().map(|found| {
                    match found.outcome(of, Ending::Done) {
                        // Looking found nothing. That is no answer either.
                        Outcome::Skipped(_) => Outcome::Unknown,
                        outcome => outcome,
                    }
                });
                let record = self.record(step)?;
                if !matches!(record.phase, Phase::Ended(Outcome::Unknown)) {
                    return Err(Refusal::State(step.clone()));
                }
                match outcome {
                    Some(outcome) => {
                        record.finish(outcome, reports.clone().unwrap_or_default(), at);
                    }
                    None => record.phase = Phase::Open,
                }
            }
            Event::Skipped { step, reason } => {
                if reason.trim().is_empty() {
                    return Err(Refusal::NoReason);
                }
                let state = self.state_of(self.step(step)?, &self.usable());
                if state == State::OutcomeUnknown {
                    return Err(Refusal::Unknown(step.clone()));
                }
                if matches!(state, State::Running | State::Stopping | State::Done) {
                    return Err(Refusal::State(step.clone()));
                }
                let record = self.record(step)?;
                record.used.clear();
                let why = Why::Reason(reason.clone());
                record.finish(Outcome::Skipped(why), Reports::default(), at);
            }
            Event::Again { step, found_by } => {
                let faults = match found_by {
                    None => None,
                    Some(by) if !self.rests_on(by, step) => {
                        return Err(Refusal::NotTheCause {
                            step: step.clone(),
                            found_by: by.clone(),
                        });
                    }
                    Some(by) => match self.outcome(by)? {
                        Outcome::Failed(faults) => Some(faults),
                        _ => return Err(Refusal::State(by.clone())),
                    },
                };
                match self.record(step)?.phase {
                    Phase::Ended(Outcome::Unknown) => return Err(Refusal::Unknown(step.clone())),
                    Phase::Ended(_) => {}
                    Phase::Open | Phase::Running => return Err(Refusal::State(step.clone())),
                }
                if let Some(by) = found_by
                    && !self.records[by].reports.went_out(self.step(by)?)
                {
                    self.record(by)?.phase = Phase::Open;
                }
                let record = self.record(step)?;
                record.phase = Phase::Open;
                if let Some(faults) = faults {
                    record.faults = faults;
                }
            }
            Event::StopAsked => self.stopping = true,
            Event::Resumed => {
                if self.running().next().is_some() {
                    return Err(Refusal::Running);
                }
                self.stopping = false;
                for record in self.records.values_mut() {
                    if matches!(record.phase, Phase::Ended(Outcome::Stopped)) {
                        record.phase = Phase::Open;
                    }
                }
            }
        }
        self.events.push(event);
        Ok(())
    }

    fn record(&mut self, step: &str) -> Result<&mut Record, Refusal> {
        self.records
            .get_mut(step)
            .ok_or_else(|| Refusal::NoStep(step.into()))
    }
}

impl Record {
    fn finish(&mut self, outcome: Outcome, reports: Reports, at: usize) {
        self.faults = match &outcome {
            Outcome::Failed(faults) => faults.clone(),
            _ => Vec::new(),
        };
        self.phase = Phase::Ended(outcome);
        self.reports = reports;
        self.ended = at;
    }
}
