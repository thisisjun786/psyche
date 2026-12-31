// SPDX-License-Identifier: AGPL-3.0-only
//! Exhaust the reachable graph including crashes between individual effects.
use psys_loop::{Do, Event, Found, Limits, Mark, ModelError, Run, State, Why};
use psys_types::{
    Act, Delivery, Kind,
    Kind::{Child as C, Outward as O, Read as R},
    MessageId,
};
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum Pending {
    Prepare(u64),
    Model(u64),
    Wake(u64),
    Compact(u64),
    Judge(Act),
    Check(u64),
    Earlier(u64),
    Cut { cut: u64, targets: u8 },
}

// Three slots for this run and one unresolved outward request from the previous run.
const PREVIOUS: usize = 3;
#[derive(Clone, Default, Eq, Hash, PartialEq)]
struct Request {
    delivered: bool,
    in_flight: bool,
    ruled_out: bool,
}

#[derive(Clone, Eq, Hash, PartialEq)]
struct World {
    memory: Option<Run>,
    disk: Run,
    queue: VecDeque<Do>,
    pending: Vec<Pending>,
    /// What the last request could tell about each act.
    sent: Vec<Mark>,
    tools: Vec<(Act, bool)>,
    orphan: bool,
    unconfirmed: bool,
    requests: [Request; 4],
    children: Vec<u64>,
    grants: Vec<(u64, u64)>,
    shown: Vec<(u64, u64)>,
    approvals: Vec<(u64, u64)>,
    open: Option<usize>,
    crashes: u8,
    said: bool,
    stopped: bool,
    halt: bool,
    unheard: bool,
    sent_with_pending_outcomes: bool,
    runs: u8,
}

const SMALL: Limits = Limits {
    turns: 3,
    retries: 1,
    deaths: 2,
    all_deaths: 3,
};
#[derive(Clone, Copy)]
struct Case {
    name: &'static str,
    batches: &'static [&'static [Kind]],
    acts: usize,
    crashes: u8,
    runs: u8,
    said: bool,
    fail: bool,
}
const CASES: [Case; 6] = [
    Case {
        name: "failure",
        batches: &[&[O], &[R]],
        acts: 1,
        crashes: 2,
        runs: 1,
        said: true,
        fail: true,
    },
    Case {
        name: "mixed",
        batches: &[&[O], &[R], &[O, R], &[R, O]],
        acts: 2,
        crashes: 2,
        runs: 1,
        said: true,
        fail: false,
    },
    Case {
        name: "reads",
        batches: &[&[R, R], &[O]],
        acts: 3,
        crashes: 1,
        runs: 1,
        said: true,
        fail: false,
    },
    Case {
        name: "children",
        batches: &[&[C], &[O, C], &[C, R]],
        acts: 2,
        crashes: 1,
        runs: 1,
        said: true,
        fail: false,
    },
    Case {
        name: "unknown",
        batches: &[&[O]],
        acts: 1,
        crashes: 2,
        runs: 2,
        said: false,
        fail: false,
    },
    Case {
        name: "restarts",
        batches: &[&[O]],
        acts: 1,
        crashes: 4,
        runs: 1,
        said: false,
        fail: false,
    },
];

type Violation = Option<&'static str>;
type Edge = (String, World, Violation);

impl World {
    fn new() -> Self {
        let disk = Run::new(SMALL);
        Self {
            memory: Some(disk.clone()),
            disk,
            queue: VecDeque::new(),
            pending: vec![],
            sent: vec![],
            tools: vec![],
            orphan: false,
            unconfirmed: false,
            requests: Default::default(),
            children: vec![],
            grants: vec![],
            shown: vec![],
            approvals: vec![],
            open: None,
            crashes: 0,
            said: false,
            stopped: false,
            halt: false,
            unheard: false,
            sent_with_pending_outcomes: false,
            runs: 1,
        }
    }

    fn give(mut self, event: Event, index: Option<usize>) -> Edge {
        let label = format!("{event:?}");
        if let Some(i) = index {
            self.pending.remove(i);
        }
        if let Event::Allowed { id, rev } = event {
            self.grants.push((id, rev));
        }
        let run = self.memory.as_mut().unwrap();
        if run.state == State::Thinking
            && matches!(event, Event::Called { attempt, .. } | Event::Answered { attempt } if attempt == run.attempt)
        {
            self.unheard = false;
        }
        let answer = match event {
            Event::Yes { id, rev }
                if !matches!(run.state, State::Stopping | State::Ended)
                    && run
                        .acts
                        .iter()
                        .any(|(a, m)| (a.id, a.rev, *m) == (id, rev, Mark::Waiting)) =>
            {
                Some(id as usize)
            }
            _ => None,
        };
        let blind = matches!(event, Event::Allowed { id, .. } if self.open.is_some()
            && run.acts[id as usize].0.kind == O && run.acts[id as usize].1 == Mark::Proposed);
        let marks = |run: &Run| run.acts.iter().map(|(_, m)| *m).collect::<Vec<_>>();
        let heard_all = matches!(event, Event::Answered { .. })
            && run.state == State::Thinking
            && marks(run) == self.sent
            && run.unread.iter().all(|(id, _)| run.reading == Some(*id));
        let was_live = run.state != State::Ended;
        let confirmed = run.state == State::Stopping
            && matches!(event, Event::Gone { cut, sure: true } if cut == run.cuts);
        let rejudge = match event {
            Event::Ask { id, rev } | Event::Unsure { id, rev }
                if run.state == State::Judging
                    && run.cur == id
                    && run.acts[id as usize].0.rev == rev
                    && run.acts[id as usize].1 == Mark::Answered
                    && !(matches!(event, Event::Unsure { .. })
                        && run.accepted_risk(run.acts[id as usize].0)) =>
            {
                Some((id as usize, rev, matches!(event, Event::Unsure { .. })))
            }
            _ => None,
        };
        let stopping_crash = event == Event::PowerOn && run.state == State::Stopping;
        let deaths = (run.deaths, run.all_deaths);
        let fatal_waiter = matches!(event,Event::Failed {attempt,error:ModelError::Fatal} if run.state == State::Thinking && attempt == run.attempt)
            && run
                .acts
                .iter()
                .any(|(_, m)| matches!(m, Mark::Waiting | Mark::Handed));
        let stopping = event == Event::Stop && !matches!(run.state, State::Stopping | State::Ended);
        let checked_unknown = match event {
            Event::Checked {
                id,
                found: Found::CannotTell,
            } if run.state == State::Reviving
                && matches!(run.acts[id as usize].1, Mark::Started(_)) =>
            {
                Some(id as usize)
            }
            _ => None,
        };
        self.queue.extend(run.on(event));
        self.grants.retain(|g| {
            run.acts
                .iter()
                .any(|(a, m)| (a.id, a.rev) == *g && matches!(m, Mark::Ready(_) | Mark::Started(_)))
        });
        let bad = if answer.is_some_and(|i| run.acts[i].1 != Mark::Answered) {
            Some("lost a human answer")
        } else if rejudge.is_some_and(|(i, rev, unsure)| {
            let (act, mark) = run.acts[i];
            act.rev != rev + 1
                || if unsure {
                    !self.queue.contains(&Do::CheckEarlier(act))
                } else {
                    mark != Mark::Waiting || !self.queue.contains(&Do::AskPerson(act))
                }
        }) {
            Some("reused or lost a withdrawn approval")
        } else if stopping && !matches!(self.queue.front(), Some(Do::Cut(_))) {
            Some("stop depends on a successful write")
        } else if stopping_crash
            && run.stop
            && ((run.deaths, run.all_deaths) != (deaths.0 + 1, deaths.1 + 1)
                || ((run.deaths > run.limits.deaths || run.all_deaths > run.limits.all_deaths)
                    && run.why != Why::StillRunning))
        {
            Some("lost a stopping crash")
        } else if fatal_waiter
            && (!self.queue.contains(&Do::ReportFailure {
                attempt: run.attempt,
            }) || !run
                .acts
                .iter()
                .any(|(_, m)| matches!(m, Mark::Waiting | Mark::Handed)))
        {
            Some("lost waiter on fatal error")
        } else if checked_unknown.is_some_and(|i| run.acts[i].1 != Mark::Unknown) {
            Some("retried unknown outcome")
        } else if self.halt && !run.stop {
            Some("forgot durable stop")
        } else if was_live && run.state == State::Ended && run.why == Why::KeepsDying && !confirmed
        {
            Some("ended before confirmed shutdown")
        } else if was_live
            && !confirmed
            && run.state == State::Ended
            && !self
                .queue
                .iter()
                .any(|d| matches!(d, Do::Cut(_) | Do::Checkpoint(_)))
        {
            Some("ended without cancellation")
        } else if self.unheard && run.state == State::Thinking && run.unread.is_empty() {
            Some("cleared input before answer")
        } else if heard_all && run.state == State::Preparing {
            Some("asked again without news")
        } else if blind && self.queue.iter().any(|d| matches!(d, Do::Run(_))) {
            Some("repeated an unresolved request")
        } else {
            None
        };
        (label, self, bad)
    }

    // An unconfirmed kill still allows an outward request to arrive later.
    fn adrift(&mut self) {
        for (a, done) in self.tools.drain(..) {
            if a.kind == O && !done {
                self.requests[a.id as usize].in_flight = true;
            }
        }
        self.orphan = false;
    }

    fn effect(&self, run: &Run, effect: Do) -> Edge {
        let mut n = self.clone();
        n.queue.pop_front();
        let mut bad = None;
        match effect {
            Do::Checkpoint(_) | Do::Write => {
                if let Do::Checkpoint(shutdown) = effect {
                    shutdown
                        .execute(
                            || Ok::<_, ()>(()),
                            || n.queue.push_front(Do::Cut(shutdown.cut())),
                        )
                        .unwrap();
                }
                for (i, (a, m)) in run.acts.iter().enumerate() {
                    let was = self.disk.acts.get(i).map(|x| x.1);
                    if *m == Mark::Unknown && was != Some(Mark::Unknown) {
                        n.open = Some(i);
                    }
                    if matches!(m, Mark::Started(_))
                        && !matches!(was, Some(Mark::Started(_)))
                        && a.kind == O
                    {
                        n.open = None;
                    }
                    if *m == Mark::Answered && !n.approvals.contains(&(a.id, a.rev)) {
                        n.approvals.push((a.id, a.rev));
                        n.approvals.sort_unstable();
                    }
                }
                if run.cleared > self.disk.cleared {
                    n.open = None;
                }
                n.halt |= run.stop;
                n.unheard |= !run.unread.is_empty();
                n.disk = run.clone();
            }
            Do::Prepare { attempt } => {
                if run.unread.is_empty()
                    && run.acts.iter().any(|(a, m)| match m {
                        Mark::Waiting => true,
                        Mark::Handed => !run.background.contains(&a.id),
                        _ => false,
                    })
                {
                    bad = Some("prepared while waiting");
                }
                n.pending.push(Pending::Prepare(attempt));
            }
            Do::CallModel { attempt } => {
                if n.halt {
                    bad = Some("called model after stop");
                }
                // A request sent before a result exists cannot answer for it,
                // even if every pending act has settled by the time it replies.
                n.sent_with_pending_outcomes = run
                    .acts
                    .iter()
                    .any(|(_, m)| matches!(m, Mark::Waiting | Mark::Handed | Mark::Answered));
                n.sent = run.acts.iter().map(|(_, m)| *m).collect();
                n.pending.push(Pending::Model(attempt));
            }
            Do::Compact { attempt } => n.pending.push(Pending::Compact(attempt)),
            Do::WakeLater { attempt } => {
                if !n.pending.contains(&Pending::Wake(attempt)) {
                    n.pending.push(Pending::Wake(attempt));
                }
            }
            Do::Judge(a) => n.pending.push(Pending::Judge(a)),
            Do::Check(a) => {
                if !self.tools.is_empty() {
                    bad = Some("checked a surviving tool");
                }
                n.pending.push(Pending::Check(a.id));
            }
            Do::CheckEarlier(a) => n.pending.push(Pending::Earlier(a.id)),
            Do::Spawn(a) => {
                if !n.children.contains(&a.id) {
                    n.children.push(a.id);
                }
            }
            Do::Run(a) => {
                let slot = &mut n.requests[a.id as usize];
                if !n.grants.contains(&(a.id, a.rev)) {
                    bad = Some("ran without permission");
                }
                if !n
                    .disk
                    .acts
                    .iter()
                    .any(|(b, m)| *b == a && matches!(m, Mark::Started(_)))
                {
                    bad = Some("ran before writing");
                }
                if n.halt || run.stop {
                    bad = Some("ran after stop");
                }
                if n.tools.iter().any(|(b, _)| b.kind == O || a.kind == O) {
                    bad = Some("overlapping outward action");
                }
                if slot.in_flight {
                    bad = Some("retried in flight");
                }
                n.grants.retain(|g| *g != (a.id, a.rev));
                slot.ruled_out = false;
                n.tools.push((a, false));
            }
            Do::Cut(cut) => {
                if matches!(run.state, State::Stopping | State::Ended) {
                    n.children.clear();
                }
                if !matches!(run.state, State::Reviving | State::Stopping) {
                    n.adrift();
                }
                // An interrupt can reply after a newer tool starts. Its reply
                // describes only the workers targeted at dispatch.
                if run.state != State::Ended {
                    let targets = n.tools.iter().fold(0, |mask, (a, _)| mask | (1 << a.id));
                    n.pending.push(Pending::Cut { cut, targets });
                }
            }
            Do::AskPerson(a) => {
                if run.acts[a.id as usize].1 != Mark::Waiting {
                    bad = Some("showed withdrawn question");
                }
                if self.approvals.contains(&(a.id, a.rev)) {
                    bad = Some("asked twice after approval");
                }
                if !n.shown.contains(&(a.id, a.rev)) {
                    n.shown.push((a.id, a.rev));
                }
            }
            Do::TellStopped => {
                if !self.tools.is_empty() || !self.children.is_empty() || self.unconfirmed {
                    bad = Some("claimed an unconfirmed stop");
                }
            }
            Do::ReportFailure { attempt } => {
                if !run.failure_reported || run.attempt != attempt {
                    bad = Some("stale failure report");
                }
            }
            Do::ReturnUnread { id, delivery } => {
                if run.state != State::Ended || !run.unread.contains(&(id, delivery)) {
                    bad = Some("returned an acknowledged message");
                }
            }
        }
        (format!("{effect:?}"), n, bad)
    }

    fn replies(&self, run: &Run, case: Case, i: usize, pending: Pending, edges: &mut Vec<Edge>) {
        let mut send = |event| edges.push(self.clone().give(event, Some(i)));
        match pending {
            Pending::Prepare(attempt) => send(Event::Ready { attempt }),
            Pending::Wake(attempt) => send(Event::Wake { attempt }),
            Pending::Compact(attempt) => {
                if case.fail {
                    for error in [ModelError::Later, ModelError::Fatal] {
                        send(Event::Failed { attempt, error });
                    }
                }
                for success in [true, false] {
                    send(Event::Compacted { attempt, success });
                }
            }
            Pending::Model(attempt) => {
                send(Event::Answered { attempt });
                if case.fail {
                    for error in [ModelError::Later, ModelError::Fatal, ModelError::TooLong] {
                        send(Event::Failed { attempt, error });
                    }
                }
                for batch in case.batches {
                    if run.acts.len() + batch.len() <= case.acts {
                        send(Event::Called {
                            attempt,
                            kinds: batch.to_vec(),
                        });
                    }
                }
            }
            Pending::Judge(a) => {
                let (id, rev) = (a.id, a.rev);
                let approved = run.acts[id as usize].1 == Mark::Answered;
                let risk_accepted = run.accepted_risk(a);
                // Bound changed policy to one revision so another yes cannot grow the graph forever.
                if case.name == "changed policy" && approved && rev == 0 {
                    send(Event::Ask { id, rev });
                    send(Event::Unsure { id, rev });
                }
                if self.open.is_some() && a.kind == O && !risk_accepted {
                    send(Event::Unsure { id, rev });
                } else {
                    send(Event::Allowed { id, rev });
                    if a.kind == C && case.name == "background" {
                        send(Event::Background { id, rev });
                    }
                    if !approved {
                        send(Event::Ask { id, rev });
                    }
                }
                send(Event::Denied { id, rev });
            }
            Pending::Check(id) | Pending::Earlier(id) => {
                let slot = if matches!(pending, Pending::Earlier(_)) {
                    self.open.unwrap_or(PREVIOUS)
                } else {
                    id as usize
                };
                let request = &self.requests[slot];
                send(Event::Checked {
                    id,
                    found: Found::CannotTell,
                });
                if request.delivered {
                    send(Event::Checked {
                        id,
                        found: Found::Happened,
                    });
                } else if !request.in_flight {
                    let mut n = self.clone();
                    n.requests[slot].ruled_out = true;
                    edges.push(n.give(
                        Event::Checked {
                            id,
                            found: Found::Not,
                        },
                        Some(i),
                    ));
                }
            }
            Pending::Cut { cut, targets } => {
                let mut n = self.clone();
                n.tools.retain(|(a, _)| targets & (1 << a.id) == 0);
                let targeted = n.tools.len() < self.tools.len();
                if n.tools.is_empty() {
                    n.orphan = false;
                }
                // Confirmation covers the full set captured at dispatch, even
                // if a previous uncertain reply moved a worker out of tools.
                if cut == run.cuts && matches!(run.state, State::Stopping | State::Reviving) {
                    n.unconfirmed = false;
                }
                let alive = !n.tools.is_empty();
                let (label, next, mut bad) = n.give(Event::Gone { cut, sure: true }, Some(i));
                if alive && next.queue.contains(&Do::TellStopped) {
                    bad = Some("obsolete cut confirmed stop with a live tool");
                }
                edges.push((format!("cut {cut} replied: {label}"), next, bad));
                if targeted {
                    let mut n = self.clone();
                    // A stale failure says nothing about the later cut. Keep
                    // the worker available for either outcome of that cut.
                    if cut == run.cuts {
                        n.adrift();
                        n.unconfirmed = true;
                    }
                    edges.push(n.give(Event::Gone { cut, sure: false }, Some(i)));
                }
            }
        }
    }

    fn next(&self, case: Case) -> Vec<Edge> {
        let mut edges = vec![];
        for (i, request) in self.requests.iter().enumerate() {
            if request.in_flight {
                let mut n = self.clone();
                n.requests[i].in_flight = false;
                n.requests[i].delivered = true;
                for (a, done) in &mut n.tools {
                    if a.id as usize == i {
                        *done = true;
                    }
                }
                let bad = if request.ruled_out {
                    Some("late delivery after absence")
                } else if request.delivered {
                    Some("duplicate outward action")
                } else {
                    None
                };
                edges.push((format!("arrived {i}"), n, bad));
            }
        }
        for (a, done) in &self.tools {
            let i = a.id as usize;
            if a.kind == O && !done && !self.requests[i].in_flight {
                let mut n = self.clone();
                n.requests[i].in_flight = true;
                edges.push((format!("sent {i}"), n, None));
            }
        }
        let Some(run) = &self.memory else {
            let mut n = self.clone();
            // A final checkpoint can survive a crash inside cancellation. Every
            // remaining handle must be reported, including unfinished children.
            if self.disk.why == Why::StillRunning {
                if n.tools
                    .iter()
                    .any(|(a, _)| !self.disk.survivors.contains(a))
                    || n.children
                        .iter()
                        .any(|id| !self.disk.survivors.iter().any(|a| a.id == *id))
                {
                    edges.push(("restart".into(), n, Some("lost survivor identity")));
                    return edges;
                }
                n.adrift();
                n.children.clear();
                n.unconfirmed = true;
            }
            n.memory = Some(self.disk.clone());
            edges.push(n.give(Event::PowerOn, None));
            return edges;
        };
        if self.crashes < case.crashes && !self.ended() {
            let mut n = self.clone();
            n.memory = None;
            n.queue.clear();
            n.pending.clear();
            n.orphan = !n.tools.is_empty();
            n.grants.clear();
            n.shown.clear();
            n.crashes += 1;
            edges.push(("crash".into(), n, None));
        }
        if let Some(effect) = self.queue.front() {
            edges.push(self.effect(run, *effect));
            return edges;
        }
        for (i, pending) in self.pending.iter().enumerate() {
            self.replies(run, case, i, *pending, &mut edges);
        }
        if !self.orphan {
            for (i, (a, done)) in self.tools.iter().enumerate() {
                if *done || a.kind == R {
                    let mut n = self.clone();
                    n.tools.remove(i);
                    edges.push(n.give(Event::Result { id: a.id }, None));
                }
            }
        }
        for &id in &self.children {
            edges.push(self.clone().give(Event::ChildDone { id }, None));
        }
        if run.state == State::Received {
            edges.push(self.clone().give(Event::Go, None));
        }
        for (a, _) in &run.acts {
            let (id, rev) = (a.id, a.rev);
            if self.shown.contains(&(id, rev)) {
                edges.push(self.clone().give(Event::Yes { id, rev }, None));
                edges.push(self.clone().give(Event::No { id, rev }, None));
            }
            if rev > 0 {
                edges.push(self.clone().give(Event::Yes { id, rev: rev - 1 }, None));
            }
        }
        if case.said && !self.said {
            let mut n = self.clone();
            n.said = true;
            edges.push(n.give(
                Event::Said {
                    id: MessageId(1),
                    delivery: Delivery::Immediate,
                },
                None,
            ));
        }
        if !self.stopped {
            let mut n = self.clone();
            n.stopped = true;
            edges.push(n.give(Event::Stop, None));
        }
        if run.state == State::Ended && self.runs < case.runs {
            let mut n = Self::new();
            n.crashes = self.crashes;
            n.said = self.said;
            n.stopped = self.stopped;
            n.runs = self.runs + 1;
            if let Some(slot) = self.open {
                n.requests[PREVIOUS] = self.requests[slot].clone();
                n.open = Some(PREVIOUS);
            }
            edges.push(("new run".into(), n, None));
        }
        edges
    }

    fn ended(&self) -> bool {
        self.memory
            .as_ref()
            .is_some_and(|r| r.state == State::Ended)
            && self.queue.is_empty()
    }

    fn check(&self) -> Violation {
        let run = self.memory.as_ref()?;
        if !self.queue.is_empty() {
            return None;
        }
        if *run != self.disk {
            return Some("memory and disk differ");
        }
        if run.state == State::Ended {
            if !self.tools.is_empty() || !self.children.is_empty() {
                return Some("work survived termination");
            }
            if run.why == Why::Answer && !run.unread.is_empty() {
                return Some("answered with unread input");
            }
            if run.why == Why::Answer && self.sent_with_pending_outcomes {
                return Some("answered without seeing a pending outcome");
            }
        }
        if run.retry && !self.pending.contains(&Pending::Wake(run.attempt)) {
            return Some("missing wake");
        }
        if run.state == State::Parked {
            if !self.tools.is_empty() {
                return Some("parked with running tools");
            }
            if self.unheard && !run.retry && !run.failure_reported {
                return Some("parked with unheard input");
            }
            if run
                .acts
                .iter()
                .any(|(a, m)| *m == Mark::Waiting && !self.shown.contains(&(a.id, a.rev)))
            {
                return Some("missing question");
            }
            if run
                .acts
                .iter()
                .any(|(a, m)| *m == Mark::Handed && !self.children.contains(&a.id))
            {
                return Some("missing child");
            }
            if !run.retry
                && !run
                    .acts
                    .iter()
                    .any(|(_, m)| matches!(m, Mark::Waiting | Mark::Handed))
            {
                return Some("parked without work");
            }
        }
        None
    }
}

fn path(parents: &[(usize, String)], mut index: usize, last: String) -> String {
    let mut steps = vec![last];
    while index != 0 {
        steps.push(parents[index].1.clone());
        index = parents[index].0;
    }
    steps.reverse();
    steps.join(" > ")
}

fn explore(case: Case) -> Result<usize, String> {
    // Share each complete state with the frontier. Growing the hash table
    // then copies only pointers, while equality still checks every field.
    let initial = Rc::new(World::new());
    let mut seen = HashMap::from([(initial.clone(), 0)]);
    let mut queue = VecDeque::from([(0, initial)]);
    let mut parents = vec![(0, String::new())];
    let mut predecessors = vec![vec![]];
    let mut ends = vec![];
    let mut crash_states = HashSet::new();
    let mut reasons = HashSet::new();
    let mut concurrent = 0;
    while let Some((i, world)) = queue.pop_front() {
        concurrent = concurrent.max(world.tools.len());
        if world.ended() {
            ends.push(i);
            reasons.insert(world.disk.why);
        }
        let edges = world.next(case);
        if edges.is_empty() && !world.ended() {
            return Err(path(&parents, i, "dead end".into()));
        }
        for (label, next, bad) in edges {
            if label == "crash" {
                crash_states.insert(world.memory.as_ref().unwrap().state);
            }
            if let Some(error) = bad.or_else(|| next.check()) {
                return Err(format!("{error}\n{}", path(&parents, i, label)));
            }
            let j = if let Some(&known) = seen.get(&next) {
                known
            } else {
                let j = parents.len();
                let next = Rc::new(next);
                seen.insert(next.clone(), j);
                parents.push((i, label));
                predecessors.push(vec![]);
                queue.push_back((j, next));
                j
            };
            predecessors[j].push(i);
        }
    }
    // Reverse reachability checks that a path out exists even in cyclic components.
    let mut reachable = vec![false; parents.len()];
    while let Some(i) = ends.pop() {
        if reachable[i] {
            continue;
        }
        reachable[i] = true;
        ends.extend(&predecessors[i]);
    }
    if let Some(i) = reachable.iter().position(|ok| !ok) {
        return Err(path(&parents, i, "cannot reach termination".into()));
    }
    println!(
        "{} explored {} states, {} crash states, {concurrent} concurrent tools, {reasons:?}",
        case.name,
        parents.len(),
        crash_states.len()
    );
    Ok(parents.len())
}

#[test]
fn delayed_cut_search() {
    explore(Case {
        name: "delayed cut",
        batches: &[&[O]],
        acts: 1,
        crashes: 0,
        runs: 1,
        said: true,
        fail: false,
    })
    .unwrap();
}

#[test]
fn bounded_search() {
    // The cases share nothing, so the slowest one sets the time.
    std::thread::scope(|scope| {
        for mut case in CASES {
            case.acts = case.acts.min(2);
            case.crashes = 1;
            case.said = case.name == "failure";
            scope.spawn(move || explore(case).unwrap());
        }
    });
}

#[test]
fn background_search() {
    explore(Case {
        name: "background",
        batches: &[&[C], &[C, R]],
        acts: 2,
        crashes: 1,
        runs: 1,
        said: false,
        fail: false,
    })
    .unwrap();
}

#[test]
fn changed_policy_and_stopping_crashes() {
    explore(Case {
        name: "changed policy",
        batches: &[&[O]],
        acts: 1,
        crashes: 1,
        runs: 1,
        said: false,
        fail: false,
    })
    .unwrap();
    explore(Case {
        name: "stopping",
        batches: &[],
        acts: 0,
        crashes: 3,
        runs: 1,
        said: false,
        fail: false,
    })
    .unwrap();
}

// Each node is a durable prefix. A crash before a write restarts at the parent,
// a crash after a write restarts at the child. Keep a ledger independent of Run.
#[test]
fn words_survive_each_write_and_are_acknowledged_once() {
    let limits = Limits {
        turns: 3,
        retries: 1,
        deaths: 2,
        all_deaths: 2,
    };
    let modes = [Delivery::Immediate, Delivery::Boundary, Delivery::FollowUp];
    for first in modes {
        for second in modes {
            let messages = [(MessageId(11), first), (MessageId(22), second)];
            let mut seen = HashSet::new();
            let mut queue = VecDeque::from([(
                Run::new(limits),
                Vec::<Event>::new(),
                0usize,
                Vec::<MessageId>::new(),
                false,
            )]);
            let mut finished = false;
            while let Some((run, journal, sent, read, crashed)) = queue.pop_front() {
                if !seen.insert((run.clone(), crashed)) {
                    continue;
                }
                if run.state == State::Ended {
                    if run.why == Why::Answer {
                        assert_eq!(sent, read.len());
                        finished |= crashed && sent == 2;
                    }
                    continue;
                }
                let attempt = run.attempt;
                let mut events = match run.state {
                    State::Received => vec![Event::Go],
                    State::Preparing => vec![Event::Ready { attempt }],
                    State::Thinking => {
                        let mut replies = vec![Event::Answered { attempt }];
                        if run.acts.is_empty() {
                            replies.push(Event::Called {
                                attempt,
                                kinds: vec![R],
                            });
                        }
                        if run.fails == 0 {
                            replies.push(Event::Failed {
                                attempt,
                                error: ModelError::Later,
                            });
                        }
                        replies
                    }
                    State::Judging => vec![Event::Allowed {
                        id: 0,
                        rev: run.acts[0].0.rev,
                    }],
                    State::Reviving => {
                        vec![
                            Event::Gone {
                                cut: run.cuts,
                                sure: true,
                            },
                            Event::Gone {
                                cut: run.cuts,
                                sure: false,
                            },
                        ]
                    }
                    State::Acting => vec![Event::Result { id: 0 }],
                    State::Parked => vec![Event::Wake { attempt }],
                    State::Stopping => vec![Event::Gone {
                        cut: run.cuts,
                        sure: true,
                    }],
                    other => panic!("unexpected {other:?}"),
                };
                if sent < messages.len() && run.state != State::Stopping {
                    let (id, delivery) = messages[sent];
                    events.push(Event::Said { id, delivery });
                }
                if !crashed {
                    events.push(Event::PowerOn);
                }
                if sent == 2 && run.state != State::Stopping {
                    events.push(Event::Stop);
                }
                for event in events {
                    let mut next = if event == Event::PowerOn {
                        let (restored, _) = Run::restore(limits, journal.iter().cloned());
                        assert_eq!(restored, run);
                        restored
                    } else {
                        run.clone()
                    };
                    let mut acknowledged = read.clone();
                    let count = sent + usize::from(matches!(event, Event::Said { .. }));
                    if matches!(event, Event::Answered { .. } | Event::Called { .. })
                        && let Some(id) = run.reading
                    {
                        assert!(messages[..sent].iter().any(|(other, _)| *other == id));
                        assert!(
                            !acknowledged.contains(&id),
                            "duplicate acknowledgment after {journal:?}"
                        );
                        acknowledged.push(id);
                    }
                    let effects = next.on(event.clone());
                    let pending: Vec<_> = messages[..count]
                        .iter()
                        .copied()
                        .filter(|(id, _)| !acknowledged.contains(id))
                        .collect();
                    assert_eq!(next.unread, pending, "after {journal:?} and {event:?}");
                    assert_eq!(next.consumed, acknowledged);
                    if let Some(id) = next.reading {
                        assert!(pending.iter().any(|(other, _)| *other == id));
                    }
                    if next.state == State::Ended {
                        let returned: Vec<_> = effects
                            .iter()
                            .filter_map(|effect| match *effect {
                                Do::ReturnUnread { id, delivery } => Some((id, delivery)),
                                _ => None,
                            })
                            .collect();
                        assert_eq!(returned, pending);
                    }
                    let mut log = journal.clone();
                    if effects
                        .iter()
                        .any(|d| matches!(d, Do::Write | Do::Checkpoint(_)))
                    {
                        log.push(event.clone());
                    }
                    queue.push_back((
                        next,
                        log,
                        count,
                        acknowledged,
                        crashed || event == Event::PowerOn,
                    ));
                }
            }
            assert!(finished, "no complete delivery for {messages:?}");
        }
    }
}

#[test]
#[ignore = "full six-case graph, run in release mode"]
fn full_search() {
    let total: usize = CASES.into_iter().map(|case| explore(case).unwrap()).sum();
    println!("Explored {total} states");
    assert!(total > 8_000_000);
}

// There are three linear extensions of two ordered dispatches and their
// callbacks. The first cancellation cannot speak for the new outward tool.
#[test]
fn only_the_current_cut_can_confirm_stop() {
    for order in [0, 1, 2] {
        for old_sure in [true, false] {
            for new_sure in [true, false] {
                let mut log = vec![
                    Event::Go,
                    Event::Ready { attempt: 1 },
                    Event::Said {
                        id: MessageId(1),
                        delivery: Delivery::Immediate,
                    },
                ];
                let (mut run, first) = Run::restore(SMALL, log.clone());
                assert_eq!(first[0], Do::Cut(1));
                let old = first[0];
                let stale = |r: &mut Run| {
                    let before = r.clone();
                    let reply = r.worker_reply(
                        0,
                        old,
                        Event::Gone {
                            cut: 1,
                            sure: old_sure,
                        },
                    );
                    assert!(reply.is_empty() && *r == before, "accepted an obsolete cut");
                };
                if order == 0 {
                    stale(&mut run);
                }
                for event in [
                    Event::Ready { attempt: 2 },
                    Event::Called {
                        attempt: 2,
                        kinds: vec![O],
                    },
                    Event::Allowed { id: 0, rev: 0 },
                ] {
                    run.on(event.clone());
                    log.push(event);
                }
                assert_eq!(run.acts[0].1, Mark::Started(false));
                let stop = run.on(Event::Stop);
                log.push(Event::Stop);
                assert_eq!(stop[0], Do::Cut(2));
                let current = stop[0];
                let (restored, effects) = Run::restore(SMALL, log.clone());
                assert_eq!((&restored, effects), (&run, stop));
                for mut r in [run, restored] {
                    if order == 1 {
                        stale(&mut r);
                    }
                    let gone = Event::Gone {
                        cut: 2,
                        sure: new_sure,
                    };
                    let reply = r.worker_reply(0, current, gone.clone());
                    assert_eq!(reply.contains(&Do::TellStopped), new_sure);
                    assert_eq!(
                        r.why,
                        if new_sure {
                            Why::Stopped
                        } else {
                            Why::StillRunning
                        }
                    );
                    assert_eq!(r, Run::restore(SMALL, log.iter().cloned().chain([gone])).0);
                    if order == 2 {
                        stale(&mut r);
                    }
                }
            }
        }
    }
}

#[test]
fn checkpoint_replaces_the_stop_cut_on_replay() {
    let (mut run, first) = Run::restore(SMALL, [Event::Go, Event::Stop]);
    assert_eq!(first[0], Do::Cut(1));
    let effects = run.on(Event::PowerOn);
    let Do::Checkpoint(checkpoint) = effects[0] else {
        panic!("missing checkpoint")
    };
    assert_eq!(checkpoint.cut(), 2);
    let (mut restored, replayed) = Run::restore(SMALL, [Event::Go, Event::Stop, Event::PowerOn]);
    assert_eq!(replayed, effects);
    let stale = Event::Gone { cut: 1, sure: true };
    assert!(restored.on(stale.clone()).is_empty());
    assert!(restored.worker_reply(1, effects[0], stale).is_empty());
    let gone = Event::Gone { cut: 2, sure: true };
    assert!(restored.worker_reply(1, first[0], gone.clone()).is_empty());
    assert!(
        restored
            .worker_reply(1, effects[0], gone)
            .contains(&Do::TellStopped)
    );
}

#[test]
fn repeated_crashes() {
    for at in [
        "prepare",
        "model",
        "judge",
        "read",
        "outward",
        "alternating",
    ] {
        let mut disk = Run::new(Limits {
            turns: 250,
            retries: 1,
            deaths: 5,
            all_deaths: 20,
        });
        for boot in 0..100 {
            let mut run = disk.clone();
            let mut queue =
                VecDeque::from(run.on(if boot == 0 { Event::Go } else { Event::PowerOn }));
            while let Some(effect) = queue.pop_front() {
                let (crash, event) = match effect {
                    Do::Write => {
                        disk = run.clone();
                        continue;
                    }
                    Do::Prepare { attempt } => (at == "prepare", Event::Ready { attempt }),
                    Do::CallModel { attempt } => {
                        let outward =
                            at == "outward" || at == "alternating" && run.acts.len() % 2 == 1;
                        (
                            at == "model",
                            Event::Called {
                                attempt,
                                kinds: vec![if outward { O } else { R }],
                            },
                        )
                    }
                    Do::Judge(a) => (
                        at == "judge",
                        Event::Allowed {
                            id: a.id,
                            rev: a.rev,
                        },
                    ),
                    Do::Run(a) => (at == "read" || a.kind == O, Event::Result { id: a.id }),
                    Do::Checkpoint(shutdown) => {
                        shutdown
                            .execute(
                                || {
                                    disk = run.clone();
                                    Ok::<_, ()>(())
                                },
                                || {},
                            )
                            .unwrap();
                        (
                            false,
                            Event::Gone {
                                cut: shutdown.cut(),
                                sure: true,
                            },
                        )
                    }
                    Do::Cut(cut) => (false, Event::Gone { cut, sure: true }),
                    Do::Check(a) => (
                        false,
                        Event::Checked {
                            id: a.id,
                            found: Found::CannotTell,
                        },
                    ),
                    other => panic!("unexpected {other:?}"),
                };
                if crash {
                    break;
                }
                queue.extend(run.on(event));
            }
            if disk.state == State::Ended {
                break;
            }
        }
        assert_eq!(disk.why, Why::KeepsDying, "crash budget bypassed at {at}");
    }
}
