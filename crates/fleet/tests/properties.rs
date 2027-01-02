// SPDX-License-Identifier: AGPL-3.0-only
//! What the ledger's rules keep whatever machines say, in any order, late or
//! twice. Every run of a job has a number, and only the latest one counts.
use proptest::{collection::vec, option, prelude::*};
use psys_fleet::{
    Applied, BoxFuture, Change, Error, Refusal, Rows, apply, key::Secret, ledger::Kind, records::*,
};
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet},
    future::ready,
};

const MACHINES: usize = 3;
const JOB: &str = "job";

fn run<T>(work: impl Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(work)
}

/// One store. A refused command must leave it as it was, like a transaction.
#[derive(Clone, Default, PartialEq, Debug)]
struct Memory {
    rows: BTreeMap<(&'static str, String), (bool, String)>,
    notes: Vec<(String, String)>,
}

impl Rows for Memory {
    fn get<'a>(
        &'a mut self,
        kind: Kind,
        id: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, Error>> {
        let row = self.rows.get(&(kind.name(), id.to_owned()));
        Box::pin(ready(Ok(row.map(|(_, body)| body.clone()))))
    }
    fn list(&mut self, kind: Kind, open: bool) -> BoxFuture<'_, Result<Vec<String>, Error>> {
        let rows = self.rows.iter().filter(|((of, _), _)| *of == kind.name());
        let rows = rows.filter(|(_, (is, _))| *is || !open);
        Box::pin(ready(Ok(rows.map(|(_, (_, body))| body.clone()).collect())))
    }
    fn put<'a>(
        &'a mut self,
        kind: Kind,
        id: &'a str,
        open: bool,
        body: &'a str,
    ) -> BoxFuture<'a, Result<(), Error>> {
        self.rows
            .insert((kind.name(), id.into()), (open, body.into()));
        Box::pin(ready(Ok(())))
    }
    fn remove<'a>(&'a mut self, kind: Kind, id: &'a str) -> BoxFuture<'a, Result<(), Error>> {
        self.rows.remove(&(kind.name(), id.to_owned()));
        Box::pin(ready(Ok(())))
    }
    fn note<'a>(&'a mut self, id: &'a str, body: &'a str) -> BoxFuture<'a, Result<(), Error>> {
        self.notes.push((id.into(), body.into()));
        Box::pin(ready(Ok(())))
    }
    fn notes(&mut self, limit: u32) -> BoxFuture<'_, Result<Vec<String>, Error>> {
        let notes = self.notes.iter().take(limit as usize);
        Box::pin(ready(Ok(notes.map(|(_, body)| body.clone()).collect())))
    }
    fn settle<'a>(&'a mut self, id: &'a str) -> BoxFuture<'a, Result<(), Error>> {
        self.notes.retain(|(known, _)| known != id);
        Box::pin(ready(Ok(())))
    }
}

#[derive(Clone, Debug)]
enum Step {
    /// A machine asks for work and names a run, or stays silent about it.
    /// It may be unable to tell whether that run has ended.
    Poll(usize, Option<u64>, bool, bool),
    /// Any machine speaks for any run, also one it never had.
    Report(usize, u64, u64, Body),
    Begin(usize, u64, &'static str),
    Stop,
    Decide(Decision),
    /// Let only this machine take it, or any.
    Reassign(Option<usize>),
    Sweep,
    Wake,
    Revoke(usize),
    Wait(u64),
}

fn step() -> impl Strategy<Value = Step> {
    let machine = || 0..MACHINES;
    let epoch = || 0_u64..7;
    let act = || prop::sample::select(vec!["mail", "pay"]);
    let body = prop_oneof![
        1 => Just(Body::Progress(json!("half"))),
        2 => (act(), any::<bool>()).prop_map(|(name, done)| Body::Act { name: name.into(), done }),
        2 => (any::<bool>(), 0..100).prop_map(|(ok, n)| Body::Finished { ok, result: json!(n) }),
        3 => Just(Body::Terminated { exit: Exit::note("killed") }),
    ];
    let decision = prop_oneof![
        4 => Just(Decision::Retry),
        1 => (100..200).prop_map(|n| Decision::Done { result: json!(n) }),
        1 => Just(Decision::Ended),
        1 => Just(Decision::Abandon),
    ];
    prop_oneof![
        8 => (machine(), option::of(epoch()), prop::bool::weighted(0.8), prop::bool::weighted(0.2))
            .prop_map(|(who, held, first, unsure)| Step::Poll(who, held, first, unsure)),
        8 => (machine(), epoch(), 1_u64..5, body)
            .prop_map(|(who, epoch, n, body)| Step::Report(who, epoch, n, body)),
        3 => (machine(), epoch(), act()).prop_map(|(who, epoch, act)| Step::Begin(who, epoch, act)),
        1 => Just(Step::Stop),
        3 => decision.prop_map(Step::Decide),
        1 => option::of(machine()).prop_map(Step::Reassign),
        2 => Just(Step::Sweep),
        1 => Just(Step::Wake),
        1 => machine().prop_map(Step::Revoke),
        5 => prop::sample::select(vec![1_000, 30_000, 90_000]).prop_map(Step::Wait),
    ]
}

struct Bench {
    store: Memory,
    machines: Vec<Proof>,
    at: u64,
}

impl Bench {
    fn new(outward: bool) -> Self {
        let machines = (0..MACHINES).map(|n| Proof {
            node: format!("node-{n}"),
            key: Secret::fresh().unwrap().digest(),
        });
        let mut bench = Self {
            store: Memory::default(),
            machines: machines.collect(),
            at: 1_000_000,
        };
        for machine in bench.machines.clone() {
            let (id, key) = (machine.node, machine.key);
            let (name, facts) = (id.clone(), Labels::new());
            bench
                .say(Command::Local {
                    id,
                    name,
                    key,
                    facts,
                })
                .unwrap();
        }
        let work = NewJob {
            id: JOB.into(),
            payload: json!("work"),
            needs: Labels::new(),
            node: None,
            outward,
        };
        bench.say(Command::Assign(work)).unwrap();
        bench
    }

    /// One transaction.
    fn say(&mut self, command: Command) -> Result<Applied, Error> {
        let mut open = self.store.clone();
        let change = Change {
            at: self.at,
            policy: Policy::default(),
            command,
        };
        let applied = run(apply(&mut open, &change))?;
        self.store = open;
        Ok(applied)
    }

    fn job(&self) -> Job {
        let (_, body) = &self.store.rows[&(Kind::Job.name(), JOB.into())];
        serde_json::from_str(body).unwrap()
    }
}

/// The run that may speak for the job, by the plain rule: the latest number,
/// not ended, and nothing settled since.
fn speaks(job: &Job, who: &str, epoch: u64) -> bool {
    let run = job.runs.get(&epoch);
    epoch == job.epoch
        && matches!(job.phase, Phase::Running | Phase::Unknown)
        && run.is_some_and(|run| run.node == who && !run.ended)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(1024))]

    #[test]
    fn only_the_latest_run_ever_counts(steps in vec(step(), 1..50), outward in any::<bool>()) {
        let mut bench = Bench::new(outward);
        // Which machine got each number.
        let mut given = BTreeMap::new();
        let mut retries = 0;
        for (index, step) in steps.into_iter().enumerate() {
            let before = bench.job();
            let policy = Policy::default();
            match step {
                Step::Poll(who, held, first, unsure) => {
                    let by = bench.machines[who].clone();
                    let held = held.map(|epoch| Held {
                        job: JOB.into(), epoch, ending: false,
                        unconfirmed: unsure.then(|| "cannot tell".into()),
                    });
                    let poll = Poll { version: None, held: held.into_iter().collect(), room: 1, wait: 0 };
                    if let Ok(Applied { reply: Reply::Orders(orders), .. }) =
                        bench.say(Command::Poll { by: by.clone(), poll, first })
                    {
                        for (_, epoch) in &orders.ended {
                            prop_assert!(unsure && before.runs[epoch].ended);
                        }
                        for offer in orders.offers {
                            prop_assert!(before.only().is_none_or(|only| only == by.node));
                            let latest = given.keys().last().copied().unwrap_or(0);
                            if let Some(node) = given.get(&offer.epoch) {
                                // Only the machine that has it gets it again.
                                prop_assert_eq!(node, &by.node);
                                prop_assert_eq!(offer.epoch, latest);
                            } else {
                                prop_assert_eq!(offer.epoch, latest + 1);
                                given.insert(offer.epoch, by.node.clone());
                            }
                            prop_assert_eq!(bench.job().epoch, offer.epoch);
                        }
                    }
                }
                Step::Report(who, epoch, n, body) => {
                    let by = bench.machines[who].clone();
                    let report = Report { job: JOB.into(), epoch, n, body: body.clone() };
                    let said = Command::Report { by: by.clone(), reports: vec![report] };
                    if let Ok(Applied { reply: Reply::Acks(acks), .. }) = bench.say(said.clone()) {
                        let after = bench.job();
                        let current = speaks(&before, &by.node, epoch);
                        prop_assert!(current || acks[0] != Ack::Committed);
                        if !current {
                            prop_assert_eq!(&after.result, &before.result);
                        }
                        if given.get(&epoch) != Some(&by.node) {
                            prop_assert_eq!(acks[0], Ack::Stale);
                            prop_assert_eq!(&after, &before);
                        }
                        // Saying it again changes nothing at all.
                        let saved = bench.store.clone();
                        let Ok(again) = bench.say(said) else { panic!("refused the second time") };
                        prop_assert!(again.receipts.is_empty());
                        prop_assert_eq!(&bench.store, &saved);
                    }
                }
                Step::Begin(who, epoch, act) => {
                    let by = bench.machines[who].clone();
                    let node = by.node.clone();
                    let request = Command::Begin {
                        by, job: JOB.into(), epoch, act: act.into(), attempt: index.to_string(),
                    };
                    let begun = bench.say(request.clone());
                    let after = bench.job();
                    if begun.is_ok() {
                        prop_assert!(speaks(&before, &node, epoch) && before.stop_at.is_none());
                        // A new call cannot repeat an act, even in the same run.
                        prop_assert!(before.acts.get(act).is_none_or(|old| old.state == ActState::NotDone));
                        // Retrying the granted call changes nothing.
                        let again = bench.say(request).unwrap();
                        prop_assert!(again.receipts.is_empty());
                        prop_assert_eq!(bench.job(), after);
                    } else {
                        prop_assert_eq!(&after, &before);
                    }
                }
                Step::Stop => drop(bench.say(Command::Stop { job: JOB.into() })),
                Step::Decide(decision) => {
                    let retry = decision == Decision::Retry;
                    let decided = bench.say(Command::Decide { job: JOB.into(), decision });
                    retries += usize::from(retry && decided.is_ok());
                }
                Step::Reassign(who) => {
                    let node = who.map(|who| bench.machines[who].node.clone());
                    let moved = bench.say(Command::Reassign { job: JOB.into(), node: node.clone() });
                    if moved.is_ok() {
                        let after = bench.job();
                        prop_assert_eq!(after.only(), node.as_deref());
                        prop_assert!(!after.stranded);
                    }
                }
                Step::Sweep => drop(bench.say(Command::Sweep).unwrap()),
                Step::Wake => drop(bench.say(Command::Wake).unwrap()),
                Step::Revoke(who) => {
                    let node = bench.machines[who].node.clone();
                    bench.say(Command::Change { node, change: NodeChange::Revoke }).unwrap();
                    let by = bench.machines[who].clone();
                    let poll = Poll { version: None, held: vec![], room: 1, wait: 0 };
                    let asked = bench.say(Command::Poll { by, poll, first: true });
                    prop_assert_eq!(asked, Err(Error::Refused(Refusal::Revoked)));
                }
                Step::Wait(ms) => bench.at += ms,
            }
            let after = bench.job();
            prop_assert!(after.epoch >= before.epoch, "the fencing token fell");
            prop_assert_eq!(after.epoch, given.len() as u64);
            if before.phase.settled() {
                prop_assert_eq!(after.phase, before.phase);
                prop_assert_eq!(&after.result, &before.result);
            }
            if after.phase == Phase::Stopped {
                prop_assert!(after.loose().next().is_none(), "stopped with a run at work");
            }
            if outward {
                prop_assert!(given.len() <= 1 + retries, "an act outside was handed out twice");
            }
            prop_assert!(after.epoch - after.decided <= policy.tries);
            // Receipts are numbered without a gap, and no number is used twice.
            let ids: BTreeSet<_> = bench.store.notes.iter().map(|(id, _)| id.clone()).collect();
            prop_assert_eq!(ids.len() as u64, after.receipts);
            prop_assert_eq!(bench.store.notes.len() as u64, after.receipts);
        }
    }
}
