// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! A second product assembles the public slot and chooses its own review order.
use psyche_outlets::{
    BoxFuture,
    model::{Answering, Model},
    outlets::{Cx, Ended, EndedIn, Look, Plug, PlugError, Plugs},
    store::StoreError,
};
use psyche_permission::{Gate, Rules};
use psyche_record::Sessions;
use psyche_runtime::{EventKind, How, Icarus, Parts, host::dispatch::Dispatcher};
use psyche_types::*;
use std::sync::{Arc, Mutex};
use tokio::time::{Duration, timeout};

#[tokio::test]
async fn another_core_reviews_right_then_left_before_combining() {
    let dir = tempfile::tempdir().unwrap();
    let sessions = Sessions::at(dir.path());
    let offline = Offline::default();
    let gate = Gate::new(Box::new(offline.clone()));
    let mut parts = Parts::new(Arc::new(offline.clone()), gate, move |key| {
        sessions
            .create(key)
            .map_err(|e| StoreError::Unsure(e.to_string()))
    });
    parts.plugs = Dispatcher::new(Plugs {
        ended: vec![Box::new(offline.clone())],
        ..Default::default()
    })
    .unwrap();

    let desk = CopyDesk(Icarus::new(parts));
    let report = timeout(Duration::from_secs(10), desk.report())
        .await
        .unwrap();
    assert_eq!(
        *offline.0.lock().unwrap(),
        [
            "review right",
            "right: Answer",
            "review left",
            "left: Answer",
            "combine two typos and one omission",
            "combine: Answer",
        ]
    );
    assert_eq!(report, "Report: two typos and one omission");
}

struct CopyDesk(Icarus);

impl CopyDesk {
    async fn report(&self) -> String {
        let right = self.run("right", "review right").await;
        let left = self.run("left", "review left").await;
        self.run("combine", &format!("combine {left} and {right}"))
            .await
    }

    async fn run(&self, name: &str, input: &str) -> String {
        let key = SessionKey {
            owner: Owner::new("copy-desk", "editor", "proofreader").unwrap(),
            name: name.into(),
        };
        let opening = Opening {
            affinity: key.clone(),
            format: Format::Messages,
            model: "offline".into(),
            effort: "none".into(),
            thinking: None,
            max_output: 64,
            lane: Lane("proofs".into()),
            fixed: "Check the copy.".into(),
            tail: String::new(),
            tools: vec![],
            shape: None,
            grant: ChildGrant {
                folder: "/copy".into(),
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
        let first = Some((input.into(), Delivery::Immediate));
        let live = self.0.open(key, opening, How::Create, first).await.unwrap();
        let mut events = live.events();
        loop {
            if let EventKind::Ended { why, answer } = events.recv().await.unwrap().kind {
                live.close().await.unwrap();
                assert_eq!(why, "Answer");
                return answer.unwrap();
            }
        }
    }
}

// Observe model requests and committed run ends independently of the desk.
#[derive(Clone, Default)]
struct Offline(Arc<Mutex<Vec<String>>>);

impl Plug<Ended> for Offline {
    fn name(&self) -> &str {
        "copy-desk.ends"
    }

    fn at<'a>(&'a self, input: &'a EndedIn, _: &'a Cx) -> BoxFuture<'a, Result<Look, PlugError>> {
        let name = input.session.as_deref().unwrap();
        self.0
            .lock()
            .unwrap()
            .push(format!("{name}: {}", input.label));
        Box::pin(async { Ok(Look::Nothing) })
    }
}

impl Rules for Offline {
    fn may(&self, _: &SessionKey, _: &Call, _: bool) -> Option<bool> {
        Some(false)
    }
}

impl Model for Offline {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        assert_eq!(request.messages.len(), 1);
        psyche_outlets::wire::wire(request, Format::Messages, "offline")
    }

    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async move {
            let body: serde_json::Value = serde_json::from_slice(&wire.bytes).unwrap();
            let input = body["messages"][0]["content"][0]["text"].as_str().unwrap();
            self.0.lock().unwrap().push(input.into());
            let text = match input {
                "review left" => "two typos".into(),
                "review right" => "one omission".into(),
                _ => format!("Report: {}", input.strip_prefix("combine ").unwrap()),
            };
            let pieces = [Piece::Text(text), Piece::End(Stop::Done)];
            Ok(Box::new(Reply(pieces.into_iter())) as Box<dyn Answering>)
        })
    }
}

struct Reply(std::array::IntoIter<Piece, 2>);

impl Answering for Reply {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        Box::pin(async { self.0.next().map(Ok) })
    }
}
