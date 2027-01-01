// SPDX-License-Identifier: AGPL-3.0-only
//! What a Core declares, held by the kit with one unchanged engine throughout.
use psys_contract::{
    Contract,
    core::{Behavior, CoreDeclaration, Reason},
};
use psys_kit::{
    background::Background,
    core::{Assembled, Refused, Switches, initial, opened},
    engines::{Engine, Engines, Kinds},
};
use psys_outlets::{
    At, BoxFuture, Cancel,
    canon::{
        self, Address, Aspect, Band, Contact, Decay, Event, Feeling, Growth, Rule, RuleScope,
        Shade, Shift,
    },
    commit::{Committed, RecordReader, Refusal, Step, StepKey, Unsure},
    conduct::{Initial, Parts, Streams, Voice, WorkInput, conduct},
    delivery::{Due, Judge, Message, Outcome, Receipts, Sent, Spaces, Transport, hand_over},
    model::{Answering, Model},
    projection::{self, MemoryProjection, sync},
    projection_test::{stream, write},
    run::{Asked, Private, Todo, Worker, WorkerError},
    seat_test::{Bench, block},
    stream::{EngineId, Scope},
};
use psys_runtime::{Module, drive::seat::FileSeat, host::private::PrivateHost};
use psys_types::{ModelError, Owner, Proposal, Request, SourceRef, Wire};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

const NOBODY: BTreeMap<String, canon::Reality> = BTreeMap::new();

fn declared(core: &str) -> CoreDeclaration {
    let dir = tempfile::tempdir().unwrap();
    let product = format!("format: unstable-1\nname: Harbor\nmade_for: 0.1.0\ncore:\n{core}");
    fs::write(dir.path().join("product.yaml"), product).unwrap();
    let contract = Contract::read(dir.path(), &"0.1.0".parse().unwrap()).unwrap();
    contract.core.unwrap()
}

fn attached(names: &[&'static str]) -> Engines {
    let engine = |name: &&'static str| Engine {
        name,
        module: Module::Engine((*name).into()),
        kinds: &[Kinds::Prefix("")],
    };
    Engines::new(names.iter().map(engine).collect()).unwrap()
}

fn assemble(core: &CoreDeclaration, engines: &[&'static str]) -> Result<Assembled, Refused> {
    Assembled::new(core, &attached(engines), &Switches::new(), &NOBODY)
}

const VILLAGE_AND_ROOM: &str = "  engines: {required: [atropos, lachesis, clotho]}
  behavior: [rules_and_intervention]
  spaces:
    - {id: village, reality: fiction, protocol: turns, missed_time: skip}
    - {id: advice, reality: real, protocol: blind_round, missed_time: once}
";

#[test]
fn nothing_starts_without_a_required_engine() {
    let core = declared("  engines: {required: [atropos, lachesis], optional: [larder]}\n");
    for (engines, missing) in [
        (&["atropos"][..], "lachesis"),
        (&["lachesis", "larder"], "atropos"),
        (&[], "atropos"),
    ] {
        let refused = assemble(&core, engines).unwrap_err();
        assert_eq!(refused, Refused::Missing(missing.into()));
    }
    let with = |engines: &[&'static str]| {
        let core = assemble(&core, engines).unwrap();
        core.needed().map(str::to_owned).collect::<Vec<_>>()
    };
    assert_eq!(with(&["atropos", "lachesis"]), ["atropos", "lachesis"]);
    // An attached optional engine is needed like any other from here on.
    assert_eq!(
        with(&["atropos", "lachesis", "larder"]),
        ["atropos", "lachesis", "larder"]
    );
}

#[test]
fn an_optional_engine_that_something_needs_cannot_be_left_out() {
    let core = declared("  engines: {optional: [lachesis]}\n  behavior: [mood_and_closeness]\n");
    let refused = assemble(&core, &[]).unwrap_err();
    assert_eq!(refused, Refused::Missing("lachesis".into()));
    let core = declared(
        "  engines: {optional: [clotho]}
  spaces: [{id: advice, reality: real, protocol: observe, missed_time: skip}]\n",
    );
    let refused = assemble(&core, &[]).unwrap_err();
    assert_eq!(refused, Refused::Missing("clotho".into()));
    // Switched off or not, a real space is no village.
    let off = Switches::from([("advice".into(), false)]);
    let refused = Assembled::new(&core, &attached(&[]), &off, &NOBODY).unwrap_err();
    assert_eq!(refused, Refused::Missing("clotho".into()));
    // Lachesis judges every check-in.
    let core = declared(
        "  engines: {optional: [lachesis]}\n  rhythm: {check_ins: [{name: morning, every_hours: 24}]}\n",
    );
    let refused = assemble(&core, &[]).unwrap_err();
    assert_eq!(refused, Refused::Missing("lachesis".into()));
}

/// A worker with one step. It either commits a note or never gets that far.
struct Steady {
    name: &'static str,
    broken: bool,
    asked: Arc<AtomicUsize>,
}

impl Worker for Steady {
    fn name(&self) -> &str {
        self.name
    }
    fn next<'a>(
        &'a self,
        owner: &'a Owner,
        _: At,
    ) -> BoxFuture<'a, Result<Option<Todo>, WorkerError>> {
        Box::pin(async move {
            let count = self.asked.fetch_add(1, Ordering::SeqCst);
            if self.broken {
                return Err(WorkerError("gone".into()));
            }
            let step = Step {
                engine: self.name.into(),
                owner: owner.clone(),
                key: StepKey(format!("{count}")),
                basis: vec![],
                seen: None,
            };
            Ok((count == 0).then_some(Todo::Ready(step, vec![])))
        })
    }
    fn read(&self, _: &Step, _: &[Asked<'_>]) -> Result<Vec<Proposal>, WorkerError> {
        unreachable!("no step asks a model")
    }
    fn shorter(&self, _: &Step, _: &Private) -> Option<Private> {
        None
    }
    fn give_up(&self, _: &Step) -> Vec<Proposal> {
        vec![]
    }
}

struct NoModel;
impl Model for NoModel {
    fn wire(&self, _: &Request) -> Result<Wire, ModelError> {
        unreachable!("no step asks a model")
    }
    fn send<'a>(
        &'a self,
        _: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        unreachable!("no step asks a model")
    }
}

/// Start a worker for each needed engine. `broken` fails every time it is asked.
/// Returns whether the whole run stopped, and how often each engine was asked
/// after that.
fn run(core: &Assembled, engines: &Engines, broken: &str) -> (bool, usize) {
    let dir = tempfile::tempdir().unwrap();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let seat = Arc::new(FileSeat::open(dir.path().join("seat")).unwrap());
    let host = Arc::new(PrivateHost::new(Arc::new(NoModel), 64));
    let mut background = Background::new(false, engines.clone(), Arc::new(|_| {}));
    let asked = Arc::new(AtomicUsize::new(0));
    let names: Vec<_> = core.needed().collect();
    for name in ["atropos", "lachesis", "clotho"] {
        if names.contains(&name) {
            let worker = Steady {
                name,
                broken: name == broken,
                asked: if name == broken {
                    Arc::default()
                } else {
                    asked.clone()
                },
            };
            let owner = Owner::new("app", "user", "mara").unwrap();
            background.start(&rt, host.clone(), seat.clone(), owner, worker);
        }
    }
    let stopped = rt.block_on(async {
        let limit = if broken.is_empty() { 1 } else { 120 };
        tokio::time::timeout(Duration::from_secs(limit), background.cancel.cancelled())
            .await
            .is_ok()
    });
    let before = asked.load(Ordering::SeqCst);
    let _ = background.wake.send(());
    std::thread::sleep(Duration::from_millis(100));
    let after = asked.load(Ordering::SeqCst) - before;
    rt.block_on(background.finish(false));
    (stopped, after)
}

#[test]
fn a_required_engine_that_does_not_recover_stops_everything() {
    let core = declared("  engines: {required: [atropos, lachesis]}\n");
    let engines = attached(&["atropos", "lachesis"]);
    let core = Assembled::new(&core, &engines, &Switches::new(), &NOBODY).unwrap();
    // No other engine takes another step once one of them is lost.
    assert_eq!(run(&core, &engines, "lachesis"), (true, 0));
    let health = core.health();
    let lost = Module::Engine("lachesis".into());
    assert!(health.required().contains(&lost));
    health.stop(lost.clone());
    assert_eq!(health.cause(), Some(lost));
}

#[test]
fn a_village_that_is_off_leaves_everything_else_alone() {
    let core = declared(VILLAGE_AND_ROOM);
    let all = attached(&["atropos", "lachesis", "clotho"]);
    let off = Switches::from([("village".into(), false)]);
    let spaces = |core: &Assembled| -> Vec<_> { core.open_spaces().cloned().collect() };
    let whole = Assembled::new(&core, &all, &Switches::new(), &NOBODY).unwrap();
    let quiet = Assembled::new(&core, &all, &off, &NOBODY).unwrap();
    assert_eq!(spaces(&whole).len(), 2);
    assert_eq!(spaces(&quiet), spaces(&whole)[1..]);
    assert_eq!(quiet.parts(), whole.parts());
    assert!(quiet.needed().eq(whole.needed()));

    // With no room beside it, the village is the only reason for Clotho.
    let mut alone = core.clone();
    alone.spaces.truncate(1);
    let without = attached(&["atropos", "lachesis"]);
    let refused = Assembled::new(&alone, &without, &Switches::new(), &NOBODY);
    assert_eq!(refused.unwrap_err(), Refused::Missing("clotho".into()));
    let off_alone = Assembled::new(&alone, &without, &off, &NOBODY).unwrap();
    assert!(off_alone.needed().eq(["atropos", "lachesis"]));
    // A room of real work is no such exception.
    let mut room = core.clone();
    room.spaces.remove(0);
    let closed = Switches::from([("advice".into(), false)]);
    let refused = Assembled::new(&room, &without, &closed, &NOBODY);
    assert_eq!(refused.unwrap_err(), Refused::Missing("clotho".into()));
    let unknown = Switches::from([("cellar".into(), false)]);
    assert!(matches!(
        Assembled::new(&core, &all, &unknown, &NOBODY),
        Err(Refused::Invalid(_))
    ));
}

struct Desk {
    seat: FileSeat,
    _dir: tempfile::TempDir,
}

impl Desk {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let seat = FileSeat::open(dir.path().join("seat")).unwrap();
        block(psys_outlets::commit::Commit::start(&seat, "lachesis")).unwrap();
        block(psys_outlets::commit::Commit::start(&seat, "clotho")).unwrap();
        Self { seat, _dir: dir }
    }

    fn add(&self, scope: Scope<'_>, key: &str, event: &Event, at: u64) {
        let rows = vec![event.proposal(At(at))];
        let done = write(self, event.engine().name(), &stream(scope), key, rows);
        assert!(matches!(done, Committed::Written(_)), "{key}: {done:?}");
    }
}

impl Bench for Desk {
    fn seat(&self) -> &dyn psys_outlets::commit::Commit {
        &self.seat
    }
    fn reopen(&mut self) {
        unreachable!("nothing here reopens")
    }
    fn put(&self, source: &SourceRef) {
        self.seat.put(source).unwrap();
    }
    fn withdraw(&self, id: &str) {
        self.seat.withdraw(id).unwrap();
    }
}

const MARA: Scope<'_> = Scope::Conversation { agent: "mara" };
const HARBOR: Scope<'_> = Scope::Project { project: "harbor" };
const RIN: Scope<'_> = Scope::Relation {
    observer: "mara",
    target: "rin",
};

fn rule(id: &str, scope: RuleScope, text: &str) -> Event {
    Event::Rule(Rule {
        id: id.into(),
        version: 1,
        scope,
        text: text.into(),
        basis: vec![],
        held: false,
        terms: None,
    })
}

/// A change of mood, or of closeness without a shade.
fn shift(shade: Option<Shade>, steps: i8) -> Event {
    Event::Shift(Shift {
        feeling: shade.map_or(Feeling::Closeness, |_| Feeling::Mood),
        shade,
        steps,
        decay: Decay::V1,
        basis: vec![],
    })
}

fn growth(aspect: Aspect, topic: &str, text: &str) -> Event {
    Event::Growth(Growth {
        aspect,
        topic: topic.into(),
        text: text.into(),
        basis: vec![],
    })
}

/// A ledger with something in every part of behavior.
fn lived_in() -> Desk {
    let desk = Desk::new();
    let commits = rule("commits", RuleScope::Project, "Write commits in English");
    desk.add(HARBOR, "commits", &commits, 1);
    let tone = rule("tone", RuleScope::Conversation, "Answer briefly");
    desk.add(MARA, "tone", &tone, 1);
    let tests = growth(Aspect::Preference, "tests", "small, tested changes");
    desk.add(MARA, "tests", &tests, 1);
    desk.add(MARA, "mood", &shift(Some(Shade::Low), 2), 1);
    desk.add(RIN, "closeness", &shift(None, 3), 1);
    let address = Event::Address(Address {
        name: Some("Rin".into()),
        ..Address::default()
    });
    desk.add(RIN, "address", &address, 1);
    desk
}

fn behave(
    desk: &Desk,
    parts: Parts,
    start: &Initial,
    agent: &str,
    project: &str,
) -> (psys_outlets::conduct::Rules, Voice) {
    let store = MemoryProjection::new(EngineId::Lachesis);
    let conversation = stream(Scope::Conversation { agent });
    let project = stream(Scope::Project { project });
    let relation = stream(Scope::Relation {
        observer: agent,
        target: "rin",
    });
    for owner in [&conversation, &project, &relation] {
        block(sync(&desk.seat, &store, owner)).unwrap();
    }
    let streams = Streams {
        conversation: &conversation,
        project: Some(&project),
        relation: &relation,
    };
    block(conduct(&store, parts, start, streams, At(1))).unwrap()
}

#[test]
fn all_eight_combinations_of_behavior_start_with_the_same_engine() {
    let desk = lived_in();
    let engines = attached(&["lachesis"]);
    let mut seen = BTreeSet::new();
    for mask in 0..8_u8 {
        let mut core = declared("  engines: {required: [lachesis]}\n");
        let chosen = Behavior::ALL.into_iter().enumerate();
        core.behavior = chosen
            .filter_map(|(bit, part)| (mask & (1 << bit) != 0).then_some(part))
            .collect();
        let core = Assembled::new(&core, &engines, &Switches::new(), &NOBODY).unwrap();
        assert!(!run(&core, &engines, "").0, "{mask}");
        let parts = core.parts();
        let (rules, voice) = behave(&desk, parts, &Initial::default(), "mara", "harbor");
        // Each part shows exactly when it is on, whatever the others do.
        assert_eq!(rules.approved().len(), if parts.rules { 2 } else { 0 });
        assert_eq!(rules.preferences().len(), usize::from(parts.growth));
        assert_eq!(voice.address.is_some(), parts.feelings);
        assert_eq!(voice.mood == Some((Shade::Low, true)), parts.feelings);
        assert_eq!(voice.closeness == Band::Familiar, parts.feelings);
        seen.insert((parts.rules, parts.growth, parts.feelings));
    }
    assert_eq!(seen.len(), 8);
}

#[test]
fn a_coding_core_judges_work_the_same_with_and_without_a_mood() {
    let desk = lived_in();
    let with = Parts {
        rules: true,
        growth: true,
        feelings: true,
    };
    let without = Parts {
        feelings: false,
        ..with
    };
    let judged = |parts| {
        let (rules, voice) = behave(&desk, parts, &Initial::default(), "mara", "harbor");
        let input = WorkInput {
            task: "Fix the ferry timetable",
            due: Some(At(9_000)),
            rules: &rules,
        };
        (input.request(), input.due, voice)
    };
    let (moody, due, voice) = judged(with);
    let (even, same_due, plain) = judged(without);
    assert_eq!(moody, even);
    assert_eq!(due, same_due);
    assert_ne!(voice, plain);
    assert!(moody.contains("Write commits in English") && moody.contains("small, tested"));
}

#[test]
fn agents_of_a_project_share_its_rules_and_no_other_project_sees_them() {
    let desk = lived_in();
    let parts = Parts {
        rules: true,
        ..Parts::default()
    };
    let rules = |agent, project| {
        let (rules, _) = behave(&desk, parts, &Initial::default(), agent, project);
        rules.approved().keys().cloned().collect::<Vec<_>>()
    };
    assert_eq!(rules("mara", "harbor"), ["agent/tone", "project/commits"]);
    assert_eq!(rules("oskar", "harbor"), ["project/commits"]);
    assert_eq!(rules("mara", "ferry"), ["agent/tone"]);
    // One stream holds it, so ending it once ends it for both.
    let ended = Event::RuleEnded(canon::RuleEnded {
        id: "commits".into(),
        version: 1,
        recipient: None,
    });
    desk.add(HARBOR, "ended", &ended, 2);
    assert_eq!(rules("mara", "harbor"), ["agent/tone"]);
    assert!(rules("oskar", "harbor").is_empty());
    let store = MemoryProjection::new(EngineId::Lachesis);
    let ferry = stream(Scope::Project { project: "ferry" });
    block(sync(&desk.seat, &store, &ferry)).unwrap();
    assert!(block(projection::rules(&store, &ferry)).unwrap().is_empty());
}

#[test]
fn initial_settings_are_a_start_and_no_lock() {
    let dir = tempfile::tempdir().unwrap();
    let write = |file: &str, text: &str| {
        let path = dir.path().join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    };
    write(
        "product.yaml",
        "format: unstable-1\nname: Harbor\nmade_for: 0.1.0\n",
    );
    write(
        "agents/mara.yaml",
        "name: Mara\npersonality: Careful\nvoice: Formal\npreferences: {tests: many, style: plain}\n",
    );
    let contract = Contract::read(dir.path(), &"0.1.0".parse().unwrap()).unwrap();
    let start = initial(contract.agents[0].initial());
    let parts = Parts {
        growth: true,
        ..Parts::default()
    };
    let desk = Desk::new();
    let (rules, voice) = behave(&desk, parts, &start, "mara", "harbor");
    assert_eq!(voice.personality.as_deref(), Some("Careful"));
    assert_eq!(voice.tone.as_deref(), Some("Formal"));
    assert_eq!(rules.preferences()["tests"], "many");
    for (aspect, topic, text) in [
        (Aspect::Name, "", "Mar"),
        (Aspect::Personality, "", "Easygoing"),
        (Aspect::Tone, "", "Warm"),
        (Aspect::Preference, "tests", "few and sharp"),
    ] {
        desk.add(MARA, text, &growth(aspect, topic, text), 2);
    }
    let (rules, voice) = behave(&desk, parts, &start, "mara", "harbor");
    assert_eq!(voice.name.as_deref(), Some("Mar"));
    assert_eq!(voice.personality.as_deref(), Some("Easygoing"));
    assert_eq!(voice.tone.as_deref(), Some("Warm"));
    assert_eq!(rules.preferences()["tests"], "few and sharp");
    assert_eq!(rules.preferences()["style"], "plain");
}

#[test]
fn a_space_never_changes_between_real_and_fiction() {
    let core = declared(VILLAGE_AND_ROOM);
    let engines = attached(&["atropos", "lachesis", "clotho"]);
    let desk = Desk::new();
    let village = Scope::Space { space: "village" };
    desk.add(village, "opened", &opened(&core.spaces[0]), 1);
    let store = MemoryProjection::new(EngineId::Clotho);
    let known = || {
        let owner = stream(village);
        block(sync(&desk.seat, &store, &owner)).unwrap();
        let space = block(projection::space(&store, &owner)).unwrap().unwrap();
        BTreeMap::from([("village".to_owned(), space.reality)])
    };
    assert!(Assembled::new(&core, &engines, &Switches::new(), &known()).is_ok());
    let mut changed = core.clone();
    changed.spaces[0].reality = psys_contract::core::Reality::Real;
    let refused = Assembled::new(&changed, &engines, &Switches::new(), &known());
    assert_eq!(refused.unwrap_err(), Refused::Reality("village".into()));
    // The ledger refuses a second opening that differs.
    let rows = vec![opened(&changed.spaces[0]).proposal(At(2))];
    let again = write(&desk, "clotho", &stream(village), "again", rows);
    assert_eq!(again, Committed::Refused(Refusal::NotAllowed));
    assert_eq!(known()["village"], canon::Reality::Fiction);
}

#[derive(Default)]
struct Harbor {
    judged: Mutex<Vec<String>>,
    ticks: Mutex<Vec<String>>,
    silent: bool,
    sent: Mutex<Vec<Message>>,
    cut: bool,
    receipts: Mutex<BTreeMap<String, Sent>>,
}

impl Judge for Harbor {
    fn check_in<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<Option<Message>, Unsure>> {
        self.judged.lock().unwrap().push(name.into());
        let message = (!self.silent).then(|| message(name));
        Box::pin(async move { Ok(message) })
    }
}

impl Spaces for Harbor {
    fn tick<'a>(&'a self, space: &'a str) -> BoxFuture<'a, Result<(), Unsure>> {
        self.ticks.lock().unwrap().push(space.into());
        Box::pin(async { Ok(()) })
    }
}

impl Transport for Harbor {
    fn send(&self, message: &Message) -> io::Result<()> {
        self.sent.lock().unwrap().push(message.clone());
        if self.cut {
            return Err(io::Error::other("the connection was cut after sending"));
        }
        Ok(())
    }
}

impl Receipts for Harbor {
    fn once(&self, key: &str, send: &mut dyn FnMut() -> io::Result<()>) -> Result<Sent, Unsure> {
        if let Some(earlier) = self.receipts.lock().unwrap().get(key) {
            return Ok(*earlier);
        }
        let (now, later) = match send() {
            Ok(()) => (Sent::Now, Sent::Before),
            Err(_) => (Sent::Unconfirmed, Sent::Unconfirmed),
        };
        self.receipts.lock().unwrap().insert(key.into(), later);
        Ok(now)
    }
}

fn message(id: &str) -> Message {
    Message {
        id: id.into(),
        to: "rin".into(),
        text: "The tide turns at nine".into(),
    }
}

fn hand(harbor: &Harbor, due: Due) -> Outcome {
    block(hand_over(due, harbor, harbor, harbor, harbor)).unwrap()
}

#[test]
fn only_a_check_in_is_judged() {
    let harbor = Harbor {
        silent: true,
        ..Harbor::default()
    };
    let sent = Outcome::Message(Sent::Now);
    assert_eq!(hand(&harbor, Due::Schedule(message("alarm"))), sent);
    assert_eq!(hand(&harbor, Due::Promise(message("report"))), sent);
    assert!(harbor.judged.lock().unwrap().is_empty());
    assert_eq!(hand(&harbor, Due::Space("village".into())), Outcome::Space);
    assert_eq!(*harbor.ticks.lock().unwrap(), ["village"]);
    assert_eq!(
        hand(&harbor, Due::CheckIn("morning".into())),
        Outcome::Silent
    );
    assert_eq!(*harbor.judged.lock().unwrap(), ["morning"]);
    assert_eq!(harbor.sent.lock().unwrap().len(), 2);
    let willing = Harbor::default();
    assert_eq!(hand(&willing, Due::CheckIn("morning".into())), sent);
}

#[test]
fn a_retry_never_reaches_the_person_twice() {
    for cut in [false, true] {
        let harbor = Harbor {
            cut,
            ..Harbor::default()
        };
        let first = hand(&harbor, Due::Promise(message("report")));
        // One that began is not one that arrived.
        let (expected, later) = if cut {
            (Sent::Unconfirmed, Sent::Unconfirmed)
        } else {
            (Sent::Now, Sent::Before)
        };
        assert_eq!(first, Outcome::Message(expected));
        for _ in 0..3 {
            let again = hand(&harbor, Due::Promise(message("report")));
            assert_eq!(again, Outcome::Message(later));
        }
        assert_eq!(harbor.sent.lock().unwrap().len(), 1);
    }
    let to = |to: &str, id: &str| Message {
        to: to.into(),
        ..message(id)
    };
    assert_ne!(to("rin", "a/b").key(), to("rin/a", "b").key());
}

#[test]
fn by_default_only_a_promise_a_deadline_or_a_mistake_speaks_first() {
    let core = declared("  engines: {required: [lachesis]}\n");
    let checks = declared(
        "  engines: {required: [lachesis]}\n  rhythm: {check_ins: [{name: morning, every_hours: 24}]}\n",
    );
    for reason in [Reason::Promise, Reason::Deadline, Reason::ClearMistake] {
        assert!(core.rhythm.allows(reason) && checks.rhythm.allows(reason));
    }
    assert!(!core.rhythm.allows(Reason::CheckIn("morning")));
    assert!(checks.rhythm.allows(Reason::CheckIn("morning")));
    assert!(!checks.rhythm.allows(Reason::CheckIn("evening")));
}

#[test]
fn everyone_counts_against_one_budget_of_contacts() {
    let desk = Desk::new();
    for (key, id, at) in [("1", "a", 10), ("2", "b", 20), ("3", "b", 30)] {
        let contact = Event::Contact(Contact { id: id.into() });
        desk.add(Scope::Contact, key, &contact, at);
    }
    let store = MemoryProjection::new(EngineId::Lachesis);
    let owner = stream(Scope::Contact);
    block(sync(&desk.seat, &store, &owner)).unwrap();
    let count = |since| block(projection::contacts(&store, &owner, At(since))).unwrap();
    assert_eq!((count(0), count(15), count(25)), (2, 1, 0));
    assert_eq!(
        block(desk.seat.read("lachesis", &owner, 0, 9))
            .unwrap()
            .len(),
        3
    );
}
