// SPDX-License-Identifier: AGPL-3.0-only
use psyche_cognition::mind::{
    claim::Claim,
    engine::{Engine, NAME, kind},
    recall::MemoryView,
};
use psyche_model::{Clock, Gateway};
use psyche_outlets::commit::RecordReader;
use psyche_outlets::{
    commit::Commit,
    outlets::Plugs,
    past::{Past, What},
    store::StoreError,
};
use psyche_permission::{Gate, Rules};
use psyche_record::Sessions;
use psyche_runtime::{
    EventKind, How, Icarus, Live, Parts,
    drive::{Driver, Outcome, Runner, seat::FileSeat},
    host::dispatch::Dispatcher,
};
use psyche_types::{
    At, Call, Cancel, ChildGrant, Committed, Delivery, Format, Lane, Limits, Opening, Owner,
    Record, SessionKey, SourceRef,
};
use std::{path::Path, sync::Arc, time::Duration};

pub fn owner() -> Owner {
    Owner::new("kit", "Rin", "Ada").unwrap()
}

struct NoTools;
impl Rules for NoTools {
    fn may(&self, _: &SessionKey, _: &Call, _: bool) -> Option<bool> {
        Some(false)
    }
}

struct Time;
impl Clock for Time {
    fn now(&self) -> At {
        At(1_750_000_000_000)
    }
}

pub struct App {
    pub seat: Arc<FileSeat>,
    engine: Engine,
    app: Icarus,
    db: Sessions,
}

impl App {
    pub async fn new(root: &Path) -> Self {
        let seat = Arc::new(FileSeat::open(root.join("seat")).unwrap().with_kind_policy(
            |engine, who, k| engine == NAME && who == &owner() && k.starts_with("mind_"),
        ));
        seat.start(NAME).await.unwrap();
        let db = Sessions::at(root);
        let engine = Engine::new(
            seat.clone(),
            Arc::new(db.clone()),
            Arc::new(MemoryView::default()),
            "fixture".into(),
        );
        let model =
            Gateway::from_env(Format::Messages, "kit".into(), Arc::new(Time), |_| {}).unwrap();
        let store = db.clone();
        let mut parts = Parts::new(Arc::new(model), Gate::new(Box::new(NoTools)), move |key| {
            store
                .create(key)
                .map_err(|e| StoreError::Unsure(e.to_string()))
        });
        let mut plugs = Plugs {
            opening: vec![Box::new(engine.clone())],
            heard: vec![Box::new(engine.clone())],
            ended: vec![Box::new(engine.clone())],
            ..Plugs::default()
        };
        psyche_cognition::moirai::require(&mut plugs);
        parts.plugs = Dispatcher::new(plugs).unwrap();
        parts.seat = Some(seat.clone());
        Self {
            seat,
            engine,
            app: Icarus::new(parts),
            db,
        }
    }

    pub async fn chat(&self, name: &str, words: &str, expected: &str) -> Live {
        let key = SessionKey {
            owner: owner(),
            name: name.into(),
        };
        let opening = Opening {
            affinity: key.clone(),
            format: Format::Messages,
            model: "fixture".into(),
            effort: "low".into(),
            thinking: None,
            max_output: 256,
            lane: Lane("chat".into()),
            fixed: "Answer briefly.".into(),
            tail: String::new(),
            tools: vec![],
            shape: None,
            grant: ChildGrant {
                folder: ".".into(),
                tools: vec![],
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
        let live = self
            .app
            .open(key, opening, How::Create, None)
            .await
            .unwrap();
        let mut events = live.events();
        live.say(words, Delivery::Immediate).await.unwrap();
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                match events.recv().await.unwrap().kind {
                    EventKind::Ended { answer, .. } => {
                        assert_eq!(answer.as_deref(), Some(expected));
                        break;
                    }
                    EventKind::Failure(e) => panic!("{e}"),
                    _ => {}
                }
            }
        })
        .await
        .unwrap();
        live
    }

    async fn wake(&self) -> Outcome {
        let work = Driver {
            seat: self.seat.clone(),
            host: Runner::Private(self.app.private_host()),
            owner: &owner(),
            hold_ms: 1000,
            max_tries: 3,
        }
        .work(&self.engine, Time.now(), &Cancel::default())
        .await;
        assert_eq!(work.lost_receipts, 0);
        work.outcome
    }

    pub async fn commit(&self, count: usize) {
        match self.wake().await {
            Outcome::Committed(Committed::Written(ids)) => assert_eq!(ids.len(), count),
            outcome => panic!("expected a committed step, got {outcome:?}"),
        }
    }

    pub async fn quiet(&self) {
        assert_eq!(self.wake().await, Outcome::Quiet);
    }

    pub async fn rows(&self) -> Vec<Record> {
        self.seat.read(NAME, &owner(), 0, 100).await.unwrap()
    }

    pub async fn claims(&self) -> Vec<String> {
        self.rows()
            .await
            .into_iter()
            .filter(|r| r.proposal.kind == kind::CLAIM)
            .map(|r| {
                serde_json::from_str::<Claim>(&r.proposal.body.0)
                    .unwrap()
                    .text
            })
            .collect()
    }

    pub async fn note(&self, name: &str) -> (String, Vec<SourceRef>) {
        for (source, _) in self.db.ended(&owner()).await.unwrap() {
            let stretch = self.db.stretch(&owner(), &source).await.unwrap().unwrap();
            if stretch.session == name {
                for line in stretch.lines {
                    if let What::Noted { plug, text, from } = line.what
                        && plug == "moirai.heard"
                    {
                        return (text, from);
                    }
                }
            }
        }
        panic!("no recall in {name}")
    }
}
