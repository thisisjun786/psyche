// SPDX-License-Identifier: AGPL-3.0-only
//! Spaces that wait in one line behind the person.
use super::*;
use psys_outlets::run::{Limits, Runs, Shape, Urgency};
use psys_runtime::host::line::{Line, Rank};
use std::sync::Mutex;
use tokio::sync::watch;

const SPACES: [&str; 2] = ["space/one", "space/two"];

/// Keeps everyone who asks about the second step until it may answer.
struct Gate {
    sent: Arc<Mutex<Vec<String>>>,
    open: watch::Receiver<bool>,
}

impl Model for Gate {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        use psys_outlets::wire::{affinity, wire};
        let format = psys_outlets::model::Format::Messages;
        wire(request, format, &affinity(request, b"asks"))
    }

    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async move {
            let text = String::from_utf8_lossy(&wire.bytes);
            let steps = SPACES
                .iter()
                .flat_map(|s| [1, 2].map(|n| format!("{s} {n}")));
            let step = steps.into_iter().find(|step| text.contains(step)).unwrap();
            let held = step.ends_with('2');
            self.sent.lock().unwrap().push(step);
            if held {
                let _ = self.open.clone().wait_for(|open| *open).await;
            }
            let pieces = [Piece::Text("{}".into()), Piece::End(psys_types::Stop::Done)];
            Ok(Box::new(Reply(pieces.into_iter())) as Box<dyn Answering>)
        })
    }
}

/// Two steps, each asked of a model.
struct Space(&'static str, Arc<FileSeat>);

impl Worker for Space {
    fn name(&self) -> &str {
        self.0
    }
    fn next<'a>(
        &'a self,
        owner: &'a Owner,
        _: At,
    ) -> BoxFuture<'a, Result<Option<Todo>, WorkerError>> {
        Box::pin(async move {
            let n = self.1.done(self.0, owner, 0, 9).await.unwrap().len() + 1;
            let step = Step {
                engine: self.0.into(),
                owner: owner.clone(),
                key: StepKey(n.to_string()),
                basis: vec![],
                seen: None,
            };
            let run = Private {
                looks: vec![],
                files: vec![],
                owner: owner.clone(),
                label: "space".into(),
                lane: psys_types::Lane("space".into()),
                call: None,
                model: "small".into(),
                effort: String::new(),
                thinking: None,
                max_output: None,
                attempt_ms: None,
                instructions: "Answer.".into(),
                input: format!("{} {n}", self.0),
                shape: Shape {
                    name: "space".into(),
                    schema: Json(r#"{"type":"object"}"#.into()),
                    tries: 1,
                },
                urgency: Urgency::Idle,
                limits: Limits {
                    turns: 1,
                    retries: 0,
                    deaths: 0,
                    all_deaths: 0,
                    ms: 600_000,
                },
            };
            Ok((n <= 2).then(|| Todo::Ask(step, Runs::one(run))))
        })
    }
    fn read(&self, step: &Step, _: &[Asked<'_>]) -> Result<Vec<Proposal>, WorkerError> {
        Ok(vec![Proposal {
            kind: "space_result".into(),
            at: At(START),
            body: Json(format!("{{\"n\":{}}}", step.key.0)),
            made_from: vec![],
        }])
    }
    fn shorter(&self, _: &Step, _: &Private) -> Option<Private> {
        None
    }
    fn give_up(&self, step: &Step) -> Vec<Proposal> {
        panic!("gave up {step:?}")
    }
}

#[tokio::test]
async fn the_person_stops_every_space_at_its_model_and_each_goes_on_where_it_was() {
    use crate::engines::{Engine, Kinds};
    let dir = tempfile::tempdir().unwrap();
    let seat = Arc::new(FileSeat::open(dir.path().join("seat")).unwrap());
    let engines = SPACES.map(|name| Engine {
        name,
        module: Module::CRADLE,
        kinds: &[Kinds::Prefix("space_")],
    });
    let line = Line::new(2);
    let sent = Arc::<Mutex<Vec<String>>>::default();
    let (open, gate) = watch::channel(false);
    let mut bg = Background::new(
        false,
        Engines::new(engines.to_vec()).unwrap(),
        Arc::new(|said| panic!("{said}")),
    );
    for (name, rank) in SPACES.into_iter().zip([Rank::Everyday, Rank::Fiction]) {
        let model = Gate {
            sent: sent.clone(),
            open: gate.clone(),
        };
        let host = PrivateHost::new(Arc::new(model), 64).in_line(line.clone(), rank, name);
        bg.start_with(
            &Handle::current(),
            Arc::new(host),
            seat.clone(),
            step().owner,
            Space(name, seat.clone()),
            clock(&Arc::new(AtomicU64::new(START))),
        );
    }
    let asked = |step: &str| sent.lock().unwrap().iter().filter(|s| *s == step).count();
    let until = async |what: &str, done: &dyn Fn() -> bool| {
        let wait = async {
            while !done() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let end = tokio::time::timeout(Duration::from_secs(20), wait).await;
        end.unwrap_or_else(|_| panic!("waited for {what}: {:?}", sent.lock().unwrap()));
    };
    // More often than a step may be tried.
    for turn in 1..=5 {
        let both = || {
            SPACES
                .iter()
                .all(|name| asked(&format!("{name} 2")) == turn)
        };
        until("both at their model", &both).await;
        let person = line.person();
        bg.wake.send(()).unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(both(), "nobody asks while the person speaks");
        drop(person);
    }
    open.send(true).unwrap();
    for name in SPACES {
        let count = async || seat.read(name, &step().owner, 0, 9).await.unwrap().len();
        let wait = async {
            while count().await < 2 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let end = tokio::time::timeout(Duration::from_secs(20), wait).await;
        end.expect("the second step ends");
        // What was committed before the person spoke is not asked again.
        assert_eq!(asked(&format!("{name} 1")), 1);
    }
    bg.cancel.cancel();
}
