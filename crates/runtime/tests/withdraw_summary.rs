// SPDX-License-Identifier: AGPL-3.0-only
use psyche_outlets::{
    BoxFuture,
    model::{Answering, Model},
    past::{By, Past, What},
    store::StoreError,
};
use psyche_permission::{Gate, Rules};
use psyche_record::{Session, Sessions};
use psyche_runtime::{
    EventKind, Events, How, Icarus, Live, Parts, drive::seat::FileSeat, host::history,
};
use psyche_types::*;
use std::sync::{Arc, Mutex};
use tokio::time::{Duration, timeout};

const OLD: &str = "remember the cobalt orchard";
const KEPT: &str = "keep the amber garden";
const PLACEHOLDER: &str = "[withdrawn by the user]";
const HANDOFF: &str = "previous handoff";

struct Deny;
impl Rules for Deny {
    fn may(&self, _: &SessionKey, _: &Call, _: bool) -> Option<bool> {
        Some(false)
    }
}

struct Reply(std::vec::IntoIter<Result<Piece, ModelError>>);
impl Answering for Reply {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        Box::pin(async { self.0.next() })
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Trigger {
    Automatic,
    Refusal,
}

struct Script {
    trigger: Trigger,
    format: Format,
    sent: Mutex<Vec<Wire>>,
}

impl Model for Script {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        psyche_outlets::wire::wire(request, self.format, "stable")
    }

    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async move {
            let turn = {
                let mut sent = self.sent.lock().unwrap();
                sent.push(wire.clone());
                sent.len()
            };
            let pieces = match (self.trigger, turn) {
                (Trigger::Refusal, 3) => vec![Err(ModelError::TooLong)],
                (Trigger::Automatic, 3) | (Trigger::Refusal, 4) => vec![
                    Ok(Piece::Text(format!("{HANDOFF}: {OLD}"))),
                    Ok(Piece::End(Stop::Done)),
                ],
                _ => vec![Ok(Piece::Text("done".into())), Ok(Piece::End(Stop::Done))],
            };
            Ok(Box::new(Reply(pieces.into_iter())) as Box<dyn Answering>)
        })
    }
}

fn opening(key: SessionKey, format: Format) -> Opening {
    Opening {
        affinity: key,
        format,
        model: "script".into(),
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
                turns: 4,
                retries: 1,
                deaths: 1,
                all_deaths: 2,
                ms: 5000,
            },
        },
        parent: None,
    }
}

async fn turn(live: &Live, events: &mut Events, words: &str) {
    live.say(words, Delivery::Immediate).await.unwrap();
    loop {
        match events.recv().await.unwrap().kind {
            EventKind::Ended { answer, .. } => {
                assert_eq!(answer.as_deref(), Some("done"));
                return;
            }
            EventKind::Failure(error) => panic!("{error}"),
            _ => {}
        }
    }
}

fn body(wire: &Wire) -> &str {
    std::str::from_utf8(&wire.bytes).unwrap()
}

fn clean(text: &str) {
    assert!(!text.contains(OLD), "{text}");
    assert!(text.contains(PLACEHOLDER), "{text}");
}

fn input(wire: &Wire) -> String {
    let body: serde_json::Value = serde_json::from_slice(&wire.bytes).unwrap();
    let messages = body.get("messages").unwrap_or(&body["input"]);
    assert_eq!(messages[0]["role"], "user");
    messages[0]["content"][0]["text"]
        .as_str()
        .unwrap()
        .to_owned()
}

async fn exercise(trigger: Trigger, forget_first: bool, format: Format) {
    let dir = tempfile::tempdir().unwrap();
    let db = Sessions::at(dir.path());
    let store = Sessions::at(dir.path());
    let seat = Arc::new(FileSeat::open(dir.path().join("seat")).unwrap());
    let model = Arc::new(Script {
        trigger,
        format,
        sent: Mutex::default(),
    });
    let mut parts = Parts::new(model.clone(), Gate::new(Box::new(Deny)), move |key| {
        store
            .create(key)
            .map_err(|e| StoreError::Unsure(e.to_string()))
    });
    parts.seat = Some(seat.clone());
    parts.context_window = (trigger == Trigger::Automatic).then_some(1024);
    let key = SessionKey {
        owner: Owner::new("app", "reader", "guide").unwrap(),
        name: "chat".into(),
    };
    let live = Icarus::new(parts)
        .open(key.clone(), opening(key.clone(), format), How::Create, None)
        .await
        .unwrap();
    // A new subscription also replays earlier runs. Consume each end once.
    let mut events = live.events();
    turn(&live, &mut events, OLD).await;
    let ended = db.ended(&key.owner).await.unwrap();
    let past = db.stretch(&key.owner, &ended[0].0).await.unwrap().unwrap();
    let source = past
        .lines
        .into_iter()
        .find(|l| matches!(&l.what, What::Said { by: By::Person, text } if text == OLD))
        .unwrap()
        .source;
    if forget_first {
        live.forget(source.clone()).await.unwrap();
    }
    // A refusal can only summarize a request accepted since the last withdrawal.
    turn(&live, &mut events, KEPT).await;
    turn(&live, &mut events, &"continue ".repeat(300)).await;
    if !forget_first {
        live.forget(source).await.unwrap();
    }
    live.close().await.unwrap();

    let sent = model.sent.lock().unwrap().clone();
    let (index, prompt) = match trigger {
        Trigger::Automatic => (2, "Write only a concise handoff"),
        Trigger::Refusal => (3, "Summarize the accepted history only"),
    };
    assert_eq!(sent.len(), index + 2);
    assert_eq!(input(&sent[0]), OLD);
    assert!(body(&sent[index]).contains(prompt));
    assert!(body(&sent[index]).contains(KEPT));
    assert!(body(&sent[index + 1]).contains("continue"));

    let gate = Gate::new(Box::new(Deny));
    let file = db.resume(&key).unwrap();
    let mut session = Session::open(key, RunId(3), &gate, file).await.unwrap();
    let items = session.items().unwrap().to_vec();
    let original = items
        .iter()
        .find_map(|item| match &item.event {
            Entry::Shortened(s) => Some(s),
            _ => None,
        })
        .unwrap();
    if forget_first {
        for wire in &sent[1..] {
            clean(body(wire));
        }
        clean(&original.summary);
        assert_eq!(input(&sent[index + 1]), original.summary);
        return;
    }

    assert!(original.summary.is_empty());
    assert!(session.read().iter().all(|line| !line.0.contains(OLD)));
    assert!(body(&sent[index + 1]).contains(OLD));
    let mut called = false;
    let (_, request, _) = history::prepare(&mut session, Some(seat.as_ref()), |messages| {
        called = true;
        let input = format!("{messages:?}");
        clean(&input);
        assert!(input.contains(KEPT));
        assert!(!input.contains(HANDOFF));
        std::future::ready(Ok(format!("rebuilt {KEPT}: {OLD}")))
    })
    .await
    .unwrap();
    assert!(called, "withdrawal did not reach the summarizer");
    let items = session.items().unwrap().to_vec();
    let Entry::Shortened(rebuilt) = &items.last().unwrap().event else {
        panic!("withdrawal did not rebuild the summary");
    };
    assert_eq!(rebuilt.cut, original.cut);
    clean(&rebuilt.summary);
    let wire = model.wire(&request).unwrap();
    clean(body(&wire));
    assert_eq!(input(&wire), rebuilt.summary);
    assert!(body(&wire).contains("continue"));
}

#[tokio::test]
async fn forget_before_shortening_cleans_the_prompt_and_stale_reply() {
    for trigger in [Trigger::Automatic, Trigger::Refusal] {
        for format in [Format::Messages, Format::Responses] {
            timeout(Duration::from_secs(10), exercise(trigger, true, format))
                .await
                .unwrap();
        }
    }
}

#[tokio::test]
async fn forget_after_shortening_cleans_the_rebuild_and_stale_reply() {
    for trigger in [Trigger::Automatic, Trigger::Refusal] {
        for format in [Format::Messages, Format::Responses] {
            timeout(Duration::from_secs(10), exercise(trigger, false, format))
                .await
                .unwrap();
        }
    }
}
