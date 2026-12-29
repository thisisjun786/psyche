// SPDX-License-Identifier: AGPL-3.0-only
use super::{living, support::*};
use psyche_behavior::Context;
use psyche_outlets::{
    BoxFuture, commit::*, model::*, outlets::Plugs, run::WorkerError, store::StoreError,
};
use psyche_permission::{Gate, Rules};
use psyche_record::{Begun, FileStore, Session, tools::*};
use psyche_runtime::{
    EventKind, How, Icarus, Parts,
    drive::{Driver, Outcome, Runner, seat::FileSeat},
    host::dispatch::Dispatcher,
};
use psyche_types::{
    ActResult, At, Call, Cancel, ChildGrant, Delivery, Entry, Json, Lane, Limits, Opening, Owner,
    RunId, SessionKey, SourceRef,
};
use psyche_world::{Memories, Memory, Schedule, World, changed_hint};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex},
    time::Duration,
};

enum Script {
    Village,
    Broken,
    Work,
    Chat,
}

struct Recorder(Script, Mutex<Vec<Wire>>);
struct Pieces(std::array::IntoIter<Piece, 2>);

impl Answering for Pieces {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        Box::pin(async { self.0.next().map(Ok) })
    }
}

impl Model for Recorder {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        render(request)
    }

    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        let mut sent = self.1.lock().unwrap();
        sent.push(wire.clone());
        let pieces = match self.0 {
            Script::Village => return Storyteller.send(wire, cancel),
            Script::Broken => return Box::pin(async { Err(ModelError::Fatal("offline".into())) }),
            Script::Work if sent.len() == 1 => [
                Piece::Block(Block::Call {
                    id: "stamp-1".into(),
                    item_id: None,
                    tool: "stamp".into(),
                    args: Json("{}".into()),
                }),
                Piece::End(Stop::Calls),
            ],
            Script::Work | Script::Chat => [Piece::Text("done".into()), Piece::End(Stop::Done)],
        };
        Box::pin(async move { Ok(Box::new(Pieces(pieces.into_iter())) as Box<dyn Answering>) })
    }
}

struct AllowStamp;
impl Rules for AllowStamp {
    fn may(&self, _: &SessionKey, call: &Call, _: bool) -> Option<bool> {
        Some(call.tool == "stamp")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Absent,
    Running,
    Stopped,
    Broken,
}

enum Neighbour {
    Planned(Village),
    Living(living::Town),
}

impl Neighbour {
    async fn wake(&self, now: At) -> Outcome {
        match self {
            Self::Planned(v) => v.wake(now).await,
            Self::Living(t) => t.wake(now.0).await,
        }
    }
    fn seat(&self) -> Arc<FileSeat> {
        match self {
            Self::Planned(v) => v.seat(),
            Self::Living(t) => t.seat(),
        }
    }
}

#[derive(Clone)]
struct Stamp(State, Option<Arc<Neighbour>>, Arc<Mutex<Vec<String>>>);

impl Tools for Stamp {
    fn launch(&self, begun: Begun) -> BoxFuture<'_, Result<Box<dyn Pending>, String>> {
        assert_eq!(begun.call().args, "{}");
        Box::pin(async { Ok(Box::new(self.clone()) as Box<dyn Pending>) })
    }
    fn reopen<'a>(&'a self, _: &'a Identity) -> BoxFuture<'a, Reopened> {
        panic!("unexpected recovery")
    }
    fn check<'a>(&'a self, _: Gone<'a>) -> BoxFuture<'a, Effect> {
        panic!("unexpected effect check")
    }
}

impl Pending for Stamp {
    fn identity(&self) -> Identity {
        Identity {
            pid: 17,
            start_time: 1,
            launch_id: [1; 16],
        }
    }
    fn release(self: Box<Self>, _: Release<'_>) -> Option<Box<dyn Running>> {
        self.2.lock().unwrap().push("pier".into());
        Some(self)
    }
}

impl Running for Stamp {
    fn finish(&mut self) -> BoxFuture<'_, ActResult> {
        Box::pin(async {
            if let Some(v) = &self.1 {
                let now = At(START + 10 * HOUR);
                let wake = |seq| match self.0 {
                    State::Broken => Outcome::ModelFailed("offline".into()),
                    State::Stopped if seq == 2 => Outcome::Refused(Refusal::Stopped),
                    _ => Outcome::Committed(Committed::Written(vec![seq])),
                };
                assert_eq!(v.wake(now).await, wake(1));
                if self.0 == State::Stopped {
                    v.seat().stop("world").await.unwrap();
                }
                assert_eq!(v.wake(now).await, wake(2));
            }
            ActResult::Completed("stamped".into())
        })
    }
    fn stop(self: Box<Self>) -> BoxFuture<'static, Stopped> {
        panic!("unexpected stop")
    }
}

fn clerk() -> Owner {
    Owner::new("village", "visitor", "clerk").unwrap()
}

async fn session(
    home: &std::path::Path,
    stamp: Option<Stamp>,
    plugs: Plugs,
) -> (Vec<Wire>, Vec<Entry>) {
    let key = SessionKey {
        owner: clerk(),
        name: "desk".into(),
    };
    let script = if stamp.is_some() {
        Script::Work
    } else {
        Script::Chat
    };
    let model = Arc::new(Recorder(script, Mutex::default()));
    let path = home.join("journal");
    let journal = path.clone();
    let gate = || Gate::new(Box::new(AllowStamp));
    let mut parts = Parts::new(model.clone(), gate(), move |_| {
        FileStore::open(&journal).map_err(|e| StoreError::Unsure(e.to_string()))
    });
    parts.seat = Some(Arc::new(FileSeat::open(home.join("seat")).unwrap()));
    parts.plugs = Dispatcher::new(plugs).unwrap();
    let words: &[&str] = if let Some(tool) = stamp {
        parts.hands = Some(Arc::new(tool));
        &["stamp the log"]
    } else {
        &["calm", "calm", "windy"]
    };
    let opening = Opening {
        affinity: key.clone(),
        format: Format::Messages,
        model: "script".into(),
        effort: "low".into(),
        thinking: None,
        max_output: 64,
        lane: Lane("desk".into()),
        fixed: "Keep the log.".into(),
        tail: String::new(),
        tools: vec![Tool {
            name: "stamp".into(),
            about: "Stamp the log.".into(),
            schema: Json(r#"{"type":"object"}"#.into()),
        }],
        shape: None,
        grant: ChildGrant {
            folder: "/work".into(),
            tools: vec!["stamp".into()],
            limits: Limits {
                turns: 4,
                retries: 0,
                deaths: 1,
                all_deaths: 2,
                ms: 5000,
            },
        },
        parent: None,
    };
    let live = Icarus::new(parts)
        .open(key.clone(), opening, How::Create, None)
        .await
        .unwrap();
    let mut events = live.events();
    for word in words {
        live.say(*word, Delivery::Immediate).await.unwrap();
        loop {
            match events.recv().await.unwrap().kind {
                EventKind::Ended { answer, .. } => {
                    assert_eq!(answer.as_deref(), Some("done"));
                    break;
                }
                EventKind::Failure(e) => panic!("{e}"),
                _ => {}
            }
        }
    }
    live.close().await.unwrap();
    let saved = Session::open(key, RunId(1), &gate(), FileStore::open(path).unwrap())
        .await
        .unwrap();
    let entries = saved
        .items()
        .unwrap()
        .iter()
        .map(|i| i.event.clone())
        .filter(|e| {
            matches!(
                e,
                Entry::ToolResult { .. } | Entry::Ended { .. } | Entry::Note(..)
            )
        })
        .collect();
    (model.1.lock().unwrap().clone(), entries)
}

#[tokio::test]
async fn world_cannot_change_a_work_turn() {
    use State::*;
    let mut baseline = None;
    let worlds = [Running, Stopped, Broken].map(|s| [(s, false), (s, true)]);
    for (state, alive) in [(Absent, false)]
        .into_iter()
        .chain(worlds.into_iter().flatten())
    {
        let home = tempfile::tempdir().unwrap();
        let broken = || Arc::new(Recorder(Script::Broken, Mutex::default())) as Arc<dyn Model>;
        let village = match (state, alive) {
            (Absent, _) => None,
            (_, false) => {
                let model = match state {
                    Broken => broken(),
                    _ => Arc::new(Storyteller),
                };
                let village = Village::open(home.path(), plan(1), model).await;
                Some(Arc::new(Neighbour::Planned(village)))
            }
            (_, true) => {
                let model = match state {
                    Broken => broken(),
                    _ => Arc::new(living::Players::default()),
                };
                let town = living::Town::open(home.path(), model, vec![]).await;
                Some(Arc::new(Neighbour::Living(town)))
            }
        };
        let effects = Arc::new(Mutex::new(Vec::new()));
        let tool = Stamp(state, village, effects.clone());
        let (sent, saved) = session(home.path(), Some(tool), Plugs::default()).await;
        assert_eq!(sent.len(), 2);
        assert_eq!(*effects.lock().unwrap(), ["pier"]);
        assert!(
            matches!(&saved[..], [Entry::ToolResult { how: psyche_types::How::Done, text, .. }, Entry::Ended { answer: Some(answer), .. }] if text == "stamped" && answer == "done")
        );
        let trace = (sent, saved);
        if let Some((requests, results)) = &baseline {
            assert!(
                requests == &trace.0,
                "work request changed with World {state:?}, living: {alive}"
            );
            assert_eq!(results, &trace.1);
        } else {
            baseline = Some(trace);
        }
    }
}

fn finished(records: &[Record], day: u64) {
    assert_eq!(records.len(), 20);
    let closes: BTreeSet<_> = records
        .iter()
        .filter(|r| r.proposal.kind == "world_day_close")
        .map(|r| r.key.0.clone())
        .collect();
    assert_eq!(
        closes,
        VILLAGERS
            .map(|id| format!("day/{id}/named/day-{day}/close"))
            .into()
    );
}

#[tokio::test]
async fn world_finishes_alone() {
    let home = tempfile::tempdir().unwrap();
    let model = Arc::new(Recorder(Script::Village, Mutex::default()));
    let v = Village::open(home.path(), plan(1), model.clone()).await;
    v.live(At(START + DAY)).await;
    finished(&v.records().await, 0);
    let sent = model.1.lock().unwrap();
    assert_eq!(sent.len(), 18);
    for wire in sent.iter() {
        assert_eq!(input(wire)["remembers"], json!([]));
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Recall {
    Ready,
    Empty,
    Failed,
    Pending,
    Removed,
}

struct Snapshot(Recall, Mutex<usize>);

impl Memories for Snapshot {
    fn recall<'a>(
        &'a self,
        who: &'a Owner,
        _: At,
    ) -> BoxFuture<'a, Result<Option<Memory>, WorkerError>> {
        Box::pin(async move {
            *self.1.lock().unwrap() += 1;
            match self.0 {
                Recall::Empty => Ok(None),
                Recall::Failed => Err(WorkerError("offline".into())),
                Recall::Pending => std::future::pending().await,
                Recall::Ready | Recall::Removed => Ok(Some(Memory {
                    source: SourceRef {
                        id: who.agent().into(),
                        revision: 1,
                    },
                    detail: format!("private-{}", who.agent()),
                })),
            }
        })
    }
}

async fn two_days(v: &Village, seat: Arc<FileSeat>, recall: Option<Arc<Snapshot>>) {
    let driver = Driver {
        seat: seat.clone(),
        host: Runner::Private(&v.host),
        owner: &owner(),
        hold_ms: 1000,
        max_tries: 3,
    };
    let mut before = Vec::new();
    for d in 0..2 {
        let mut world = World::new(
            Schedule::new(owner(), v.plan.clone()).unwrap(),
            seat.clone(),
            "script".into(),
        );
        if let Some(snapshot) = &recall
            && !(snapshot.0 == Recall::Removed && d == 1)
        {
            world = world.with_memories(snapshot.clone());
        }
        for (hour, count) in [(10, 4), (13, 8), (16, 4), (23, 4)] {
            let now = At(START + d * DAY + hour * HOUR);
            for _ in 0..count {
                let work = driver.work(&world, now, &Cancel::default()).await;
                assert!(
                    matches!(work.outcome, Outcome::Committed(Committed::Written(_))),
                    "{work:?}"
                );
            }
        }
        let records = v.records().await;
        assert_eq!(&records[..before.len()], before);
        finished(&records[before.len()..], d);
        before = records;
    }
}

#[tokio::test]
async fn memory_is_optional_and_scoped_to_the_cast() {
    use Recall::*;
    for mode in [Ready, Empty, Failed, Pending, Removed] {
        let home = tempfile::tempdir().unwrap();
        let model = Arc::new(Recorder(Script::Village, Mutex::default()));
        let v = Village::open(home.path(), plan(2), model.clone()).await;
        let snapshot = Arc::new(Snapshot(mode, Mutex::default()));
        tokio::time::timeout(
            Duration::from_secs(30),
            two_days(&v, v.seat(), Some(snapshot.clone())),
        )
        .await
        .unwrap();
        assert_eq!(
            *snapshot.1.lock().unwrap(),
            if mode == Removed { 24 } else { 48 }
        );
        let sent = model.1.lock().unwrap();
        assert_eq!(sent.len(), 36);
        for (i, wire) in sent.iter().enumerate() {
            let mut request = input(wire);
            let notes = request["remembers"].take();
            assert!(!request.to_string().contains("private-"));
            let mut expected = vec![];
            if mode == Ready || (mode == Removed && i < 18) {
                let cast = request["participants"]
                    .as_array()
                    .map_or_else(|| std::slice::from_ref(&request["agent"]), Vec::as_slice);
                for person in cast {
                    let id = person["agent_id"].as_str().unwrap();
                    expected.push(json!({"agent_id":id,"detail":format!("private-{id}")}));
                }
            }
            assert_eq!(notes, json!(expected), "{}", request["step"]);
        }
    }
}

#[tokio::test]
async fn stop_blocks_work_and_restart_advances_once() {
    let home = tempfile::tempdir().unwrap();
    let model = Arc::new(Recorder(Script::Village, Mutex::default()));
    let v = Village::open(home.path(), plan(1), model.clone()).await;
    let now = At(START + 10 * HOUR);
    assert_eq!(
        v.wake(now).await,
        Outcome::Committed(Committed::Written(vec![1]))
    );
    let prior = v.records().await;
    v.seat().stop("world").await.unwrap();
    for at in [now, At(START + 16 * HOUR)] {
        assert_eq!(v.wake(at).await, Outcome::Refused(Refusal::Stopped));
        assert_eq!(v.records().await, prior);
        assert_eq!(model.1.lock().unwrap().len(), 1);
    }
    v.seat().start("world").await.unwrap();
    assert_eq!(
        v.wake(At(START + 16 * HOUR)).await,
        Outcome::Committed(Committed::Written(vec![2]))
    );
    let records = v.records().await;
    assert_eq!(records.len(), 2);
    assert_eq!(records[..1], prior);
    assert_eq!(records[1].key.0, format!("day/moss/named/day-0/{}", now.0));
    assert_eq!(model.1.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn seat_confines_world_to_village_kinds() {
    const KINDS: [&str; 5] = [
        "world_day",
        "world_day_close",
        "world_open",
        "world_event",
        "world_views",
    ];
    let home = tempfile::tempdir().unwrap();
    let v = Village::open(home.path(), plan(2), Arc::new(Storyteller)).await;
    let seat = Arc::new(
        FileSeat::open(home.path().join("seat"))
            .unwrap()
            .with_kind_policy(|engine, _, kind| engine != "world" || KINDS.contains(&kind)),
    );
    two_days(&v, seat.clone(), None).await;
    let rows = v.records().await;
    let kinds: BTreeSet<_> = rows.iter().map(|r| r.proposal.kind.as_str()).collect();
    assert_eq!(kinds, KINDS.into());
    for kind in [
        "fact",
        "task",
        "approval",
        "message",
        "calendar",
        "calendar_entry",
        "world_fact",
        "other",
    ] {
        let step = Step {
            owner: owner(),
            engine: "world".into(),
            key: StepKey(kind.into()),
            basis: vec![],
            seen: None,
        };
        let Claimed::Yours(claim) = seat.claim(step, At(START), 1000, 3).await.unwrap() else {
            panic!("claim {kind}")
        };
        let proposal = Proposal {
            kind: kind.into(),
            ..rows[0].proposal.clone()
        };
        assert_eq!(
            seat.commit(claim, vec![proposal]).await.unwrap(),
            Committed::Refused(Refusal::NotAllowed),
            "{kind}"
        );
    }
    assert_eq!(v.records().await, rows);
}

#[tokio::test]
async fn changed_hint_only_extends_the_request_tail() {
    let home = tempfile::tempdir().unwrap();
    let last = Mutex::new(None);
    let context = Context::new(clerk(), move |heard, _| {
        let mut prior = last.lock().unwrap();
        let source = SourceRef {
            id: "weather".into(),
            revision: 1,
        };
        let note = changed_hint(prior.as_ref(), Some((&heard.words, source)));
        if note.is_some() {
            *prior = note.clone();
        }
        Ok(note.into_iter().collect())
    });
    let plugs = Plugs {
        heard: vec![Box::new(context)],
        ..Default::default()
    };
    let (sent, saved) = session(home.path(), None, plugs).await;
    let hints: Vec<_> = saved
        .iter()
        .filter_map(|e| match e {
            Entry::Note(_, note) => Some(&note.text),
            _ => None,
        })
        .collect();
    assert_eq!(hints.len(), 2);
    assert!(hints[0].ends_with("calm") && hints[1].ends_with("windy"));
    assert_eq!(sent.len(), 3);
    assert!(
        sent.windows(2)
            .all(|pair| pair[0].is_continued_by(&pair[1]))
    );
    for (wire, texts) in sent.iter().zip([
        vec!["calm", hints[0]],
        vec!["calm"],
        vec!["windy", hints[1]],
    ]) {
        let body: Value = serde_json::from_slice(&wire.bytes).unwrap();
        let tail = body["messages"].as_array().unwrap().last().unwrap();
        let actual: Vec<_> = tail["content"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| b["text"].as_str().unwrap())
            .collect();
        assert_eq!(actual, texts);
    }
}

#[tokio::test]
async fn what_a_character_lived_reaches_the_talk_once_and_keeps_its_prefix() {
    // The runtime validates record IDs against the seat that issued them.
    let home = tempfile::tempdir().unwrap();
    let players = Arc::new(living::Players::default());
    let town = living::Town::open(home.path(), players, vec![]).await;
    town.live(START, START + 5 * DAY).await;
    let life = town.life().await;
    let worker = town.worker(town.seat());
    let told = Arc::new(Mutex::new(Vec::<SourceRef>::new()));
    let given = told.clone();
    let context = Context::new(clerk(), move |_, _| {
        let mut told = given.lock().unwrap();
        let note = worker.tell(&life, At(life.now), "kite", &told);
        if let Some(note) = &note {
            told.extend(note.from.clone());
        }
        Ok(note.into_iter().collect())
    });
    let plugs = Plugs {
        heard: vec![Box::new(context)],
        ..Default::default()
    };
    let (sent, saved) = session(home.path(), None, plugs).await;
    let notes: Vec<_> = saved
        .iter()
        .filter_map(|e| match e {
            Entry::Note(_, note) => Some(&note.text),
            _ => None,
        })
        .collect();
    assert!(notes.len() > 1, "nothing to tell: {notes:?}");
    assert!(
        notes
            .iter()
            .any(|note| note.contains("They compared two charts.")
                || note.contains("They nodded at each other.")),
        "{notes:?}"
    );
    for note in &notes {
        assert!(note.contains("Fiction") && note.contains("permissions"));
        assert!(
            !note.contains("felt closer"),
            "a relationship was inferred: {note}"
        );
        assert!(
            !note.contains("secret-") && !note.contains("between-"),
            "a private text was told: {note}"
        );
    }
    let told = told.lock().unwrap();
    let once: BTreeSet<_> = told.iter().map(|s| &s.id).collect();
    assert_eq!(once.len(), told.len(), "told twice: {told:?}");
    assert_eq!(sent.len(), 3);
    let last = std::str::from_utf8(&sent.last().unwrap().bytes).unwrap();
    assert!(
        last.contains("They compared two charts.") || last.contains("They nodded at each other.")
    );
    assert!(
        sent.windows(2)
            .all(|pair| pair[0].is_continued_by(&pair[1]))
    );
}
