// SPDX-License-Identifier: AGPL-3.0-only
//! The smallest core: this package without a single feature. It opens a session, talks,
//! stops and goes on after a restart. The product brings its own model.
use psyche_system::{
    backend::{
        clock::{Clock, Misfire, Plan, When},
        store::FileStore,
    },
    icarus::{EventKind, How, Icarus, Parts},
    kit::{boundary::Workspace, hands},
    outlets::{
        BoxFuture,
        model::{Answering, Format, Model},
        store::StoreError,
        wire::{affinity, wire},
    },
    permission::Decision,
    session_journal::Sessions,
    types::{
        Act, At, Call, Cancel, ChildGrant, Delivery, Lane, Limits, ModelError, Opening, Owner,
        Piece, Request, RunId, SessionKey, Stop, Wire,
    },
};
use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

/// The product's own model. It keeps what it was sent.
#[derive(Default)]
struct Parrot(Mutex<Vec<String>>);

struct Pieces(std::vec::IntoIter<Piece>);
impl Answering for Pieces {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        Box::pin(async { self.0.next().map(Ok) })
    }
}

impl Model for Parrot {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        wire(request, Format::Messages, &affinity(request, b"bare"))
    }
    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        let sent = String::from_utf8(wire.bytes.to_vec()).unwrap();
        self.0.lock().unwrap().push(sent);
        let pieces = vec![Piece::Text("Aye.".into()), Piece::End(Stop::Done)];
        Box::pin(async { Ok(Box::new(Pieces(pieces.into_iter())) as Box<dyn Answering>) })
    }
}

fn key() -> SessionKey {
    SessionKey {
        owner: Owner::new("Bare", "Rin", "mara").unwrap(),
        name: "only".into(),
    }
}

fn opening() -> Opening {
    Opening {
        affinity: key(),
        format: Format::Messages,
        model: "parrot".into(),
        effort: "low".into(),
        thinking: None,
        max_output: 64,
        lane: Lane("chat".into()),
        fixed: "Answer briefly.".into(),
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
    }
}

/// Start the core, say one thing, hear the answer and stop.
async fn talk(dir: &Path, model: &Arc<Parrot>, how: How, words: &str) -> String {
    let sessions = Sessions::at(dir.join("sessions"));
    let resumes = matches!(how, How::Resume);
    let parts = Parts::new(model.clone(), hands::gate(), move |key| {
        let opened = if resumes {
            sessions.resume(key)
        } else {
            sessions.create(key)
        };
        opened.map_err(|error| StoreError::Unsure(error.to_string()))
    });
    let app = Icarus::new(parts);
    let live = app.open(key(), opening(), how, None).await.unwrap();
    let mut events = live.events();
    live.say(words, Delivery::Boundary).await.unwrap();
    let answer = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match events.recv().await.unwrap().kind {
                EventKind::Ended { answer, .. } => break answer.unwrap(),
                EventKind::Failure(error) => panic!("{error}"),
                _ => {}
            }
        }
    });
    let answer = answer.await.unwrap();
    live.close().await.unwrap();
    answer
}

#[tokio::test(flavor = "multi_thread")]
async fn a_core_without_any_feature_boots_talks_and_goes_on_after_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(Parrot::default());
    let first = talk(dir.path(), &model, How::Create, "The tide is high.").await;
    let second = talk(dir.path(), &model, How::Resume, "And now?").await;
    assert_eq!((&*first, &*second), ("Aye.", "Aye."));
    let sent = model.0.lock().unwrap();
    assert_eq!(sent.len(), 2);
    assert!(sent[1].contains("The tide is high."), "{}", sent[1]);
}

/// The floor does not come with the tools. A product that runs a shell of its own is
/// asked before a wipe and not before ordinary work.
#[test]
fn the_gate_knows_a_wipe_without_the_tools_of_psyche() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = Workspace::at(dir.path()).unwrap();
    let plan = hands::PlanMode::default();
    let gate = hands::live_gate(key(), vec![], plan, None, Some(workspace));
    let decide = |command: &str| {
        let call = Call {
            act: Act {
                id: 1,
                rev: 1,
                kind: hands::classify("shell"),
            },
            tool: "shell".into(),
            args: format!(r#"{{"command":"{command}"}}"#),
        };
        gate.decide(&key(), RunId(1), call, None)
    };
    assert!(matches!(decide("rm -rf /"), Decision::Ask));
    for ordinary in ["cargo test", "rm -rf target", "git push"] {
        assert!(
            matches!(decide(ordinary), Decision::Allowed(_)),
            "{ordinary}"
        );
    }
}

/// Nor does the clock need a messenger.
#[tokio::test]
async fn a_schedule_wakes_once_without_any_channel() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileStore::open(dir.path()).unwrap();
    let clock = Clock::new(&store);
    let plan = Plan::new(When::Once { at_ms: 2_000 }, Misfire::CoalesceOne);
    clock.put("tide", plan, At(1_000)).await.unwrap();
    assert!(clock.poll(At(1_999)).await.unwrap().fires.is_empty());
    assert_eq!(clock.poll(At(2_000)).await.unwrap().fires.len(), 1);
    assert!(clock.poll(At(2_001)).await.unwrap().fires.is_empty());
}
