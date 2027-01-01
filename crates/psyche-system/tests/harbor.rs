// SPDX-License-Identifier: AGPL-3.0-only
//! A small core built from this one package. It reads a product, talks through
//! a loopback provider and lets every engine do its own work on one seat.
#[path = "harbor/conduct.rs"]
mod conduct;

use psyche_system::{
    clotho::{Activity, Meeting, Participant, Schedule, World},
    contract::Contract,
    icarus::{
        EventKind, How, Icarus, Parts,
        drive::{Driver, Outcome, Runner, seat::FileSeat},
        host::dispatch::Dispatcher,
    },
    kit::hands,
    larnax::{Library, pack::Packs},
    mnemosyne::large_files::{Bucket, LargeFiles, Sha256},
    moirai::mind::{
        engine::{Engine, NAME, kind},
        recall::MemoryView,
    },
    outlets::{
        commit::{Commit, RecordReader},
        outlets::Plugs,
        run::Worker,
        store::StoreError,
        thinking::Protocol,
    },
    packs,
    pieria::Definition,
    record::Sessions,
    riya::{Clock, Connection, Gateway},
    types::{
        At, Cancel, ChildGrant, Committed, Delivery, Format, Lane, Limits, Opening, Owner,
        SessionKey,
    },
};
use psys_mock_gateway::{MockGateway, Reply};
use serde_json::json;
use sha2::Digest as _;
use std::{fs, path::Path, sync::Arc, time::Duration};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const TOLD: &str = "I stored two amber telescopes.";
const ASKED: &str = "What do you know about my telescopes?";

struct Noon;
impl Clock for Noon {
    fn now(&self) -> At {
        At(1_750_000_000_000)
    }
}

fn owner(agent: &str) -> Owner {
    Owner::new("Harbor", "Rin", agent).unwrap()
}

/// What the agent is told: the product's voice and one reviewed method.
fn instructions(root: &Path) -> String {
    let folder = root.join("product");
    fs::create_dir_all(folder.join("agents")).unwrap();
    let product =
        format!("format: unstable-1\nname: Harbor\nmade_for: {VERSION}\npacks: [coding]\n");
    fs::write(folder.join("product.yaml"), product).unwrap();
    let agent = "name: Mara\nspecialty: Departures\nvoice: Call the reader Skipper.\n";
    fs::write(folder.join("agents/mara.yaml"), agent).unwrap();
    let contract = Contract::read(&folder, &VERSION.parse().unwrap()).unwrap();

    let chosen = contract.packs.iter().map(String::as_str);
    let packs = Packs::choose(&[&packs::coding::PACK], chosen).unwrap();
    let methods = Library::new(&packs).unwrap();
    let method = methods.select("coding", "tdd").unwrap();
    let agent = &contract.agents[0];
    Definition {
        product: &contract.name,
        name: &agent.name,
        voice: &agent.voice,
        duties: &agent.specialty,
        method: method.body(),
        needs: &[],
        rules: "",
    }
    .compile(&[])
    .unwrap()
}

struct Core {
    app: Icarus,
    seat: Arc<FileSeat>,
    memory: Engine,
    fixed: String,
}

impl Core {
    async fn open(root: &Path, provider: &str) -> Self {
        let seat = Arc::new(FileSeat::open(root.join("seat")).unwrap());
        Self::on(root, provider, seat, Plugs::default()).await
    }

    /// The same core with more parts beside each message.
    async fn on(root: &Path, provider: &str, seat: Arc<FileSeat>, more: Plugs) -> Self {
        for engine in [NAME, "world"] {
            seat.start(engine).await.unwrap();
        }
        let sessions = Sessions::at(root.join("sessions"));
        let memory = Engine::new(
            seat.clone(),
            Arc::new(sessions.clone()),
            Arc::new(MemoryView::default()),
            "fixture".into(),
        );
        let connection = Connection {
            protocol: Protocol::Chat,
            url: provider.into(),
            key: "local-fixture".into(),
            account: "harbor".into(),
        };
        let gateway =
            Gateway::open_connection(&connection, "harbor".into(), Arc::new(Noon), |_| {}).unwrap();
        let mut parts = Parts::new(Arc::new(gateway), hands::gate(), move |key| {
            sessions
                .create(key)
                .map_err(|error| StoreError::Unsure(error.to_string()))
        });
        let mut plugs = more;
        plugs.heard.push(Box::new(memory.clone()));
        plugs.ended.push(Box::new(memory.clone()));
        parts.plugs = Dispatcher::new(plugs).unwrap();
        parts.seat = Some(seat.clone());
        Self {
            app: Icarus::new(parts),
            seat,
            memory,
            fixed: instructions(root),
        }
    }

    async fn talk(&self, name: &str, words: &str) -> String {
        let key = SessionKey {
            owner: owner("mara"),
            name: name.into(),
        };
        let opening = Opening {
            affinity: key.clone(),
            format: Format::Responses,
            model: "fixture".into(),
            effort: "low".into(),
            thinking: None,
            max_output: 256,
            lane: Lane("chat".into()),
            fixed: self.fixed.clone(),
            tail: String::new(),
            tools: vec![],
            shape: None,
            grant: ChildGrant {
                folder: ".".into(),
                tools: vec![],
                limits: Limits {
                    turns: 2,
                    retries: 0,
                    deaths: 0,
                    all_deaths: 0,
                    ms: 5000,
                },
            },
            parent: None,
        };
        let first = Some((words.into(), Delivery::Boundary));
        let live = self
            .app
            .open(key, opening, How::Create, first)
            .await
            .unwrap();
        let mut events = live.events();
        let answer = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                match events.recv().await.unwrap().kind {
                    EventKind::Ended { answer, .. } => break answer.unwrap(),
                    EventKind::Failure(error) => panic!("{error}"),
                    _ => {}
                }
            }
        })
        .await
        .unwrap();
        live.close().await.unwrap();
        answer
    }

    /// One step of an engine beside the conversation. Core commits it.
    async fn step(&self, agent: &str, engine: &dyn Worker) {
        let outcome = Driver {
            seat: self.seat.clone(),
            host: Runner::Private(self.app.private_host()),
            owner: &owner(agent),
            hold_ms: 1000,
            max_tries: 1,
        }
        .work(engine, Noon.now(), &Cancel::default())
        .await
        .outcome;
        assert!(
            matches!(outcome, Outcome::Committed(Committed::Written(_))),
            "{outcome:?}"
        );
    }
}

fn says(text: &str) -> Reply {
    Reply::Stream(
        vec![text.into()],
        Some(json!({"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15})),
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn one_package_runs_a_product_with_every_engine() {
    let dir = tempfile::tempdir().unwrap();
    let claim = json!({"claims": [{"line": 1, "holder": "Rin", "text": TOLD, "kind": "event"}]});
    let provider = MockGateway::start(vec![
        says("Noted, Skipper."),
        says(&claim.to_string()),
        says("Two amber ones, Skipper."),
    ]);
    let core = Core::open(dir.path(), &provider.base_url()).await;

    // Moirai reads the first conversation, and the second one recalls it.
    assert_eq!(core.talk("first", TOLD).await, "Noted, Skipper.");
    core.step("mara", &core.memory).await;
    let memories = core.seat.read(NAME, &owner("mara"), 0, 10).await.unwrap();
    assert!(
        memories
            .iter()
            .any(|row| row.proposal.kind == kind::CLAIM && row.proposal.body.0.contains("amber")),
        "{memories:?}"
    );
    assert_eq!(core.talk("second", ASKED).await, "Two amber ones, Skipper.");

    let sent: Vec<String> = provider
        .requests()
        .iter()
        .map(|request| request.body["messages"].to_string())
        .collect();
    assert_eq!(sent.len(), 3);
    assert!(sent[0].contains("Call the reader Skipper."), "the voice");
    assert!(sent[2].contains("amber telescopes"), "the recalled note");

    // Clotho opens a meeting. One of the two is away, so no model is asked.
    let person = |id: &str, free| Participant {
        agent_id: id.into(),
        place: "Quay".into(),
        free,
    };
    let meeting = Activity::Meet(Meeting {
        at: At(1_749_999_000_000),
        place: "Quay".into(),
        topic: "The morning tide".into(),
        participants: [person("mara", true), person("oskar", false)],
        basis: vec![],
    });
    let schedule = Schedule::new(owner("world"), vec![meeting]).unwrap();
    let world = World::new(schedule, core.seat.clone(), "fixture".into());
    core.step("world", &world).await;
    assert_eq!(provider.requests().len(), 3);

    // Mnemosyne keeps a large file only under the hash of what it received.
    let files = LargeFiles::built_in(dir.path().join("files"));
    let chart = b"soundings of the east channel".as_slice();
    let sha256 = Sha256(sha2::Sha256::digest(chart).into());
    let size = chart.len() as u64;
    let bytes = || futures_util::stream::iter([Ok::<_, std::io::Error>(chart)]);
    let store = files.streamed().unwrap();
    let wrong = Sha256([0; 32]);
    assert!(
        store
            .take(Bucket::Files, &wrong, size, &mut bytes())
            .await
            .is_err()
    );
    store
        .take(Bucket::Files, &sha256, size, &mut bytes())
        .await
        .unwrap();
    assert!(files.holds(Bucket::Files, &sha256, size).await.unwrap());
    assert!(!files.holds(Bucket::Files, &wrong, size).await.unwrap());
}
