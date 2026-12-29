// SPDX-License-Identifier: AGPL-3.0-only
//! What a parent is told, and what a product gets back, while its children work.
use super::*;
use psyche_outlets::outlets::{ChildEnded, ChildIn, Cx, Plug, PlugError, Plugs};
use psyche_runtime::{Live, host::dispatch::Dispatcher};
use tokio::sync::Semaphore;

/// The first request starts two children. They wait until the test lets them finish.
struct Busy {
    release: [Semaphore; 2],
    started: Semaphore,
    wires: Mutex<Vec<Wire>>,
}
impl Model for Busy {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        common::render(request)
    }
    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async move {
            let pieces = match common::input(wire).as_str() {
                "look east" | "look west" => {
                    self.started.add_permits(1);
                    let child = usize::from(common::input(wire) == "look west");
                    self.release[child].acquire().await.unwrap().forget();
                    vec![Piece::Text("open".into()), Piece::End(Stop::Done)]
                }
                _ => {
                    let mut wires = self.wires.lock().unwrap();
                    wires.push(wire.clone());
                    if wires.len() == 1 {
                        // The IDs sort the other way round than the calls.
                        let mut pieces = Vec::new();
                        for (id, name) in [("b", "east"), ("a", "west\n- north")] {
                            let task = format!("look {}", &name[..4]);
                            pieces.push(Piece::Block(Block::Call {
                                id: id.into(),
                                item_id: None,
                                tool: "delegate".into(),
                                args: Json(
                                    serde_json::json!({"name": name, "task": task, "tools": []})
                                        .to_string(),
                                ),
                            }));
                        }
                        pieces.push(Piece::End(Stop::Calls));
                        pieces
                    } else {
                        vec![Piece::Text("noted".into()), Piece::End(Stop::Done)]
                    }
                }
            };
            Ok(Box::new(Reply(pieces.into_iter())) as Box<dyn Answering>)
        })
    }
}
fn busy() -> Arc<Busy> {
    Arc::new(Busy {
        release: [Semaphore::new(0), Semaphore::new(0)],
        started: Semaphore::new(0),
        wires: Mutex::default(),
    })
}

fn assemble(dir: &Path, model: Arc<Busy>) -> Parts {
    let root = dir.to_owned();
    Parts::new(model, Gate::new(Box::new(Policy)), move |key| {
        FileStore::open(root.join(&key.name)).map_err(|e| StoreError::Unsure(e.to_string()))
    })
}
async fn open(parts: Parts, dir: &Path, how: How) -> Live {
    let first = (how == How::Create).then(|| ("review".into(), Delivery::Immediate));
    Icarus::new(parts)
        .open(parent(), opening(dir), how, first)
        .await
        .unwrap()
}
async fn until(what: &str, mut done: impl FnMut() -> bool) {
    let wait = async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    };
    timeout(Duration::from_secs(10), wait).await.expect(what);
}

fn listed(item: &Item) -> Option<&Note> {
    match &item.event {
        Entry::Note(name, note) if name == "Icarus" => Some(note),
        _ => None,
    }
}
const HEAD: &str = "Child work still running. Each result arrives later as a message:";
const EAST: &str = r#"
- "east" (call "b")"#;
const WEST: &str = r#"
- "west\n- north" (call "a")"#;

#[tokio::test]
async fn immediate_words_are_followed_by_the_children_at_work() {
    let dir = tempfile::tempdir().unwrap();
    let model = busy();
    let live = open(assemble(dir.path(), model.clone()), dir.path(), How::Create).await;
    let mut events = live.events();
    let requests = || model.wires.lock().unwrap().len();
    model.started.acquire_many(2).await.unwrap().forget();

    live.say("any news?", Delivery::Immediate).await.unwrap();
    until("second request", || requests() == 2).await;
    // One child comes back. The rest is still running at the next words.
    model.release[0].add_permits(1);
    timeout(Duration::from_secs(10), async {
        loop {
            match events.recv().await.unwrap().kind {
                EventKind::ToolEnded { call_id, .. } if call_id == "b" => break,
                EventKind::Failure(e) => panic!("{e}"),
                _ => {}
            }
        }
    })
    .await
    .unwrap();
    live.say("and now?", Delivery::Immediate).await.unwrap();
    until("third request", || requests() == 3).await;
    // Words that wait for their turn were not said over the children.
    live.say("take your time", Delivery::Boundary)
        .await
        .unwrap();
    until("fourth request", || requests() == 4).await;
    model.release[1].add_permits(1);
    timeout(Duration::from_secs(10), async {
        loop {
            match events.recv().await.unwrap().kind {
                EventKind::Ended { .. } => break,
                EventKind::Failure(e) => panic!("{e}"),
                _ => {}
            }
        }
    })
    .await
    .unwrap();
    live.say("thank you", Delivery::Immediate).await.unwrap();
    until("last request", || requests() == 6).await;
    live.close().await.unwrap();

    let log = items(dir.path(), parent()).await;
    let notes: Vec<_> = log.iter().filter_map(listed).collect();
    assert_eq!(notes.len(), 2, "{notes:?}");
    assert_eq!(notes[0].text, format!("{HEAD}{EAST}{WEST}"));
    assert_eq!(notes[1].text, format!("{HEAD}{WEST}"));
    for note in notes {
        assert_eq!(note.seen, Seen::ModelOnly);
    }
    // Each list stands right behind the words, in the batch that starts the request.
    for words in ["any news?", "and now?"] {
        let id = log
            .iter()
            .find_map(|i| match &i.event {
                Entry::Words(m) if m.text == words => Some(m.id),
                _ => None,
            })
            .unwrap();
        let at = log
            .iter()
            .position(|i| i.event == Entry::Placed(id))
            .unwrap();
        assert!(listed(&log[at + 1]).is_some(), "{words}");
        assert!(matches!(
            log[at + 2].event,
            Entry::Loop(psyche_loop::Event::Ready { .. })
        ));
    }

    let wires = model.wires.lock().unwrap();
    for (n, pair) in wires.windows(2).enumerate() {
        assert!(pair[0].is_continued_by(&pair[1]), "request {}", n + 2);
    }
    let body = String::from_utf8_lossy(&wires[1].bytes);
    assert!(body.find("any news?").unwrap() < body.find(HEAD).unwrap());
    assert_eq!(
        String::from_utf8_lossy(&wires[5].bytes)
            .matches(HEAD)
            .count(),
        2
    );
}

type Ending = (String, psyche_types::How, Option<Json>);
#[derive(Clone, Default)]
struct Returned(Arc<Mutex<Vec<Ending>>>);
impl Plug<ChildEnded> for Returned {
    fn name(&self) -> &str {
        "returned"
    }
    fn at<'a>(&'a self, input: &'a ChildIn, _: &'a Cx) -> BoxFuture<'a, Result<(), PlugError>> {
        assert_eq!(input.parent, "parent");
        let seen = (input.child.clone(), input.how, input.carry.clone());
        self.0.lock().unwrap().push(seen);
        Box::pin(async { Ok(()) })
    }
}
fn with_plug(mut parts: Parts, returned: &Returned) -> Parts {
    parts.plugs = Dispatcher::new(Plugs {
        child_ended: vec![Box::new(returned.clone())],
        ..Plugs::default()
    })
    .unwrap();
    parts
}
fn starts(log: &[Item]) -> Vec<&ChildStarted> {
    log.iter()
        .filter_map(|i| match &i.event {
            Entry::ChildStarted(start) => Some(start),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_product_gets_its_own_field_back_unread_even_after_a_restart() {
    // Not JSON at all: Psyche has no opinion about it.
    const GIVEN: &str = " {\"b\": 1.0, \"a\"\n";
    let dir = tempfile::tempdir().unwrap();
    let returned = Returned::default();
    let model = busy();
    let mut parts = with_plug(assemble(dir.path(), model.clone()), &returned);
    parts.child_carry = Some(Arc::new(|key, call| {
        assert_eq!(key, &parent());
        call.args.contains("east").then(|| Json(GIVEN.into()))
    }));
    let live = open(parts, dir.path(), How::Create).await;
    model.started.acquire_many(2).await.unwrap().forget();
    live.close().await.unwrap();
    assert_eq!(*returned.0.lock().unwrap(), []);

    let model = busy();
    model.release.iter().for_each(|child| child.add_permits(1));
    // The parent has made its first request in the earlier process.
    model.wires.lock().unwrap().push(Wire {
        bytes: vec![],
        plain: vec![],
        ends: vec![],
        marks: vec![],
    });
    let mut parts = with_plug(assemble(dir.path(), model), &returned);
    parts.child_carry = Some(Arc::new(|_, _| panic!("the record already has it")));
    let live = open(parts, dir.path(), How::Resume).await;
    until("both children", || returned.0.lock().unwrap().len() == 2).await;
    live.close().await.unwrap();

    let log = items(dir.path(), parent()).await;
    let given = [Some(Json(GIVEN.into())), None];
    for (start, carry) in starts(&log).into_iter().zip(given) {
        assert_eq!(start.carry, carry);
        let end = (start.child.name.clone(), psyche_types::How::Done, carry);
        assert!(returned.0.lock().unwrap().contains(&end), "{end:?}");
        // It is the product's own. Neither the child nor a model gets to see it.
        let child = fs::read_to_string(dir.path().join(&start.child.name)).unwrap();
        assert!(!child.contains("1.0"));
    }
}

#[tokio::test]
async fn a_field_that_could_not_be_kept_whole_stops_only_that_child() {
    let dir = tempfile::tempdir().unwrap();
    let model = busy();
    model.release.iter().for_each(|child| child.add_permits(1));
    let mut parts = assemble(dir.path(), model.clone());
    parts.hidden = vec!["open-sesame".into()];
    parts.child_carry = Some(Arc::new(|_, call| {
        Some(Json(if call.args.contains("east") {
            r#"{"key":"open-sesame"}"#.into()
        } else {
            r#"{"key":"none"}"#.into()
        }))
    }));
    let live = open(parts, dir.path(), How::Create).await;
    let mut events = live.events();
    timeout(Duration::from_secs(10), async {
        while !matches!(events.recv().await.unwrap().kind, EventKind::Ended { .. }) {}
    })
    .await
    .unwrap();
    live.close().await.unwrap();
    let log = items(dir.path(), parent()).await;
    let calls: Vec<_> = starts(&log).iter().map(|s| s.call_id.as_str()).collect();
    assert_eq!(calls, ["a"]);
    assert!(log.iter().any(|i| matches!(
        &i.event,
        Entry::ToolResult { id, how: psyche_types::How::Blocked, .. } if id == "b"
    )));
    let file = fs::read_to_string(dir.path().join("parent")).unwrap();
    assert!(!file.contains("open-sesame"));
}
