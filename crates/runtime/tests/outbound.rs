// SPDX-License-Identifier: AGPL-3.0-only
//! Observe what enters the adapter and the exact bytes handed to the transport.
use psys_outlets::{
    BoxFuture,
    model::{Answering, Model},
    outlets::Cx,
    run::{Host, Looks, WorkerError},
    store::StoreError,
};
use psys_permission::{Gate, Rules};
use psys_record::FileStore;
use psys_runtime::{EventKind, How, Icarus, Parts, host::private::PrivateHost};
use psys_types::*;
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Duration,
};

type Script = Vec<Result<Piece, ModelError>>;

#[derive(Default)]
struct Capture {
    summary_model: Option<String>,
    requests: Mutex<Vec<Request>>,
    sends: Mutex<Vec<Wire>>,
    replies: Mutex<VecDeque<Script>>,
}

struct Stream(std::vec::IntoIter<Result<Piece, ModelError>>);

impl Answering for Stream {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        Box::pin(async { self.0.next() })
    }
}

impl Model for Capture {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        self.requests.lock().unwrap().push(request.clone());
        psys_outlets::wire::wire(request, Format::Messages, "stable")
    }

    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        self.sends.lock().unwrap().push(wire.clone());
        Box::pin(async {
            let reply =
                self.replies.lock().unwrap().pop_front().unwrap_or_else(|| {
                    vec![Ok(Piece::Text("1".into())), Ok(Piece::End(Stop::Done))]
                });
            Ok(Box::new(Stream(reply.into_iter())) as Box<dyn Answering>)
        })
    }
}

fn fragments() -> [&'static str; 7] {
    [
        "before\nAuthorization: Bearer a1B2c3D4",
        "e5F6g7H8i9J0\npass",
        "word: spring882\n4111 1111 ",
        "1111 1111\naccount number: 98237",
        "065432\n900101-",
        "1234567\npassword=",
        "winter774\nafter",
    ]
}

fn check_safe(text: &str) {
    for part in [
        "a1B2c3D4",
        "e5F6g7H8i9J0",
        "spring882",
        "4111 1111",
        "1111 1111",
        "98237",
        "065432",
        "900101",
        "1234567",
        "winter774",
    ] {
        assert!(!text.contains(part), "a sensitive fragment escaped");
    }
}

impl Capture {
    fn check(&self, count: usize) {
        let requests = self.requests.lock().unwrap();
        let sends = self.sends.lock().unwrap();
        assert_eq!(requests.len(), count);
        assert_eq!(sends.len(), count);
        for (request, wire) in requests.iter().zip(sends.iter()) {
            assert_eq!(request.model, "example-model-2026");
            for payload in [&wire.bytes, &wire.plain] {
                let body = std::str::from_utf8(payload).unwrap();
                assert!(body.contains("example-model-2026"));
            }
        }
    }
}

fn private() -> Private {
    Private {
        attempt_ms: None,
        call: None,
        thinking: None,
        max_output: None,
        looks: vec![],
        owner: Owner::new("app", "reader", "guide").unwrap(),
        label: "count".into(),
        lane: Lane("facts".into()),
        model: "example-model-2026".into(),
        effort: "low".into(),
        instructions: "Count only.".into(),
        input: "Start".into(),
        shape: Shape {
            name: "count".into(),
            schema: Json(r#"{"type":"integer"}"#.into()),
            tries: 2,
        },
        urgency: Urgency::Work,
        limits: Limits {
            turns: 4,
            retries: 1,
            deaths: 1,
            all_deaths: 2,
            ms: 5000,
        },
    }
}

async fn execute(model: &Arc<Capture>, run: Private) -> Finished {
    PrivateHost::new(model.clone(), 128)
        .private(run, None, &Cancel::default())
        .await
}

fn split_reply(blocks: bool) -> Script {
    fragments()
        .into_iter()
        .map(|s| {
            Ok(if blocks {
                Piece::Block(Block::Text(s.into()))
            } else {
                Piece::Text(s.into())
            })
        })
        .chain([Ok(Piece::End(Stop::Done))])
        .collect()
}

#[tokio::test]
async fn private_input_and_repair_keep_streamed_and_finished_text() {
    for blocks in [true, false] {
        let model = Arc::new(Capture::default());
        model.replies.lock().unwrap().push_back(split_reply(blocks));
        let mut run = private();
        let all = fragments().concat();
        run.instructions.clone_from(&all);
        run.input = fragments().concat();
        let result = execute(&model, run).await;
        assert_eq!(result.end, PrivateEnd::Answer(Json("1".into())));
        model.check(2);
        let sends = model.sends.lock().unwrap();
        assert!(sends[0].is_continued_by(&sends[1]));
        let body = std::str::from_utf8(&sends[1].bytes).unwrap();
        for part in ["before", "spring882", "winter774", "after"] {
            assert_eq!(body.matches(part).count(), 3, "{part}");
        }
        assert_eq!(model.requests.lock().unwrap()[0].instructions.fixed, all);
    }
}

#[tokio::test]
async fn tool_and_response_schemas_can_declare_credential_fields_byte_for_byte() {
    let tool = r#"{ "type":"object", "properties":{"password":{"type":"string","minLength":8},"token":{"type":"string"}}, "required":["password"] }"#;
    let shape = r#"{"type":"object","properties":{"login":{"anyOf":[{"properties":{"api_key":{"type":"string","description":"Key to use"}}},{"type":"null"}]}}}"#;
    let mut run = private();
    run.shape.schema = Json(shape.into());
    run.looks.push(Look {
        name: "read".into(),
        about: "Read".into(),
        schema: Json(tool.into()),
    });
    let step = Step {
        engine: "reader".into(),
        owner: run.owner.clone(),
        key: StepKey("step".into()),
        basis: vec![],
        seen: None,
    };
    let model = Arc::new(Capture::default());
    model.replies.lock().unwrap().push_back(vec![
        Ok(Piece::Text("{}".into())),
        Ok(Piece::End(Stop::Done)),
    ]);
    let result = PrivateHost::new(model.clone(), 128)
        .private(run, Some((&step, &Reader)), &Cancel::default())
        .await;
    assert_eq!(result.end, PrivateEnd::Answer(Json("{}".into())));
    model.check(1);
    let sends = model.sends.lock().unwrap();
    for bytes in [&sends[0].bytes, &sends[0].plain] {
        let body = std::str::from_utf8(bytes).unwrap();
        assert!(body.contains(tool) && body.contains(shape));
    }
}

#[tokio::test]
async fn schema_values_are_sent_as_written_unless_a_key_repeats() {
    for schema in [
        r#"{"properties":{"password":{"type":"string","default":"spring882"}}}"#,
        r#"{"properties":{"password":{"anyOf":[{"const":"spring882"}]}}}"#,
        r#"{"properties":{"token":{"enum":["a1B2c3D4e5F6g7H8i9J0"]}}}"#,
        r#"{"properties":{"account_number":{"examples":["98237065432"]}}}"#,
        r#"{"properties":{"password":{"value":"spring882"}}}"#,
        r#"{"properties":{"password":{"description":"password: spring882"}}}"#,
        r#"{"properties":{"password":{"type":"string"},"violet\u0020meadow":{}}}"#,
        r#"{"properties":{"password":{"description":"violet\u0020meadow"}}}"#,
        r#"{"properties":{"password":{"type":"string"}},"examples":[{"properties":{"password":{"value":"spring882"}}}]}"#,
        r#"{"properties":{"password":{"default":"spring882"},"pass\u0077ord":{"type":"string"}}}"#,
    ] {
        let mut run = private();
        run.shape.schema = Json(schema.into());
        let model = Arc::new(Capture::default());
        let result = PrivateHost::new(model.clone(), 128)
            .with_hidden(vec!["violet meadow".into()])
            .private(run, None, &Cancel::default())
            .await;
        if schema.contains(r"pass\u0077ord") {
            // A repeated key hides one of its values from every reader.
            model.check(0);
            assert_eq!(result.end, PrivateEnd::LocalPolicyBlock);
        } else {
            assert!(!matches!(result.end, PrivateEnd::LocalPolicyBlock));
            assert!(
                model.requests.lock().unwrap()[0]
                    .shape
                    .as_ref()
                    .unwrap()
                    .schema
                    .0
                    == schema
            );
        }
    }
}

fn signed(raw: &str) -> Block {
    Block::Opaque {
        model: private().model,
        provider: Format::Messages.name().into(),
        raw: Json(raw.into()),
    }
}

#[tokio::test]
async fn signed_items_are_replayed_byte_for_byte() {
    for raw in [
        r#"{ "signature" : "v1-exact", "thinking":"safe" }"#,
        r#"{"signature":"900101-1234567"}"#,
        r#"{ "type":"thinking","thinking":"password: spring882","signature":"violet meadow" }"#,
    ] {
        let model = Arc::new(Capture::default());
        model.replies.lock().unwrap().push_back(vec![
            Ok(Piece::Block(signed(raw))),
            Ok(Piece::Text("not a number".into())),
            Ok(Piece::End(Stop::Done)),
        ]);
        let host = PrivateHost::new(model.clone(), 128).with_hidden(vec!["violet meadow".into()]);
        host.private(private(), None, &Cancel::default()).await;
        model.check(2);
        let sends = model.sends.lock().unwrap();
        assert!(std::str::from_utf8(&sends[1].bytes).unwrap().contains(raw));
    }
}

struct Deny;
impl Rules for Deny {
    fn may(&self, _: &SessionKey, _: &Call, _: bool) -> Option<bool> {
        Some(false)
    }
}

async fn live(model: &Arc<Capture>, run: Private, turns: usize) -> (String, String) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chat");
    let result = open_live(
        model,
        run,
        turns,
        &path,
        How::Create,
        vec!["violet meadow".into()],
    )
    .await;
    (result, std::fs::read_to_string(path).unwrap())
}

async fn open_live(
    model: &Arc<Capture>,
    run: Private,
    turns: usize,
    path: &std::path::Path,
    how: How,
    hidden: Vec<String>,
) -> String {
    let file = path.to_owned();
    let mut parts = Parts::new(model.clone(), Gate::new(Box::new(Deny)), move |_| {
        FileStore::open(&file).map_err(|e| StoreError::Unsure(e.to_string()))
    });
    parts.hidden = hidden;
    if let Some(name) = &model.summary_model {
        parts.summary_model = Some(psys_runtime::SummaryModel::new(name.clone(), model.clone()));
    }
    let key = SessionKey {
        owner: run.owner,
        name: "chat".into(),
    };
    let opening = Opening {
        affinity: key.clone(),
        format: Format::Messages,
        model: run.model,
        effort: run.effort,
        thinking: None,
        max_output: 128,
        lane: run.lane,
        fixed: run.instructions,
        tail: String::new(),
        tools: vec![],
        shape: None,
        grant: ChildGrant {
            folder: "/work".into(),
            tools: vec![],
            limits: run.limits,
        },
        parent: None,
    };
    let session = Icarus::new(parts)
        .open(key, opening, how, None)
        .await
        .unwrap();
    let mut events = session.events();
    let mut observed = String::new();
    for _ in 0..turns {
        session.say(&run.input, Delivery::Immediate).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let event = events.recv().await.unwrap();
                observed.push_str(&format!("{:?}", event.kind));
                if matches!(event.kind, EventKind::Ended { .. })
                    || session.health().cause().is_some()
                        && matches!(event.kind, EventKind::Failure(_))
                {
                    break;
                }
            }
        })
        .await
        .unwrap();
    }
    if let Some(part) = session.health().cause() {
        assert_eq!(part, psys_runtime::Module::Gateway);
        assert_eq!(
            session.close().await,
            Err(psys_runtime::Error::Unavailable(part))
        );
    } else {
        session.close().await.unwrap();
    }
    observed
}

#[tokio::test]
async fn live_replay_keeps_split_text() {
    for blocks in [true, false] {
        let model = Arc::new(Capture::default());
        model.replies.lock().unwrap().push_back(split_reply(blocks));
        let mut run = private();
        run.input = fragments().concat();
        let (events, journal) = live(&model, run, 2).await;
        model.check(2);
        assert!(!events.contains("LocalPolicyBlock"));
        assert!(journal.contains("winter774"));
        let sends = model.sends.lock().unwrap();
        assert!(sends[0].is_continued_by(&sends[1]));
        let body = std::str::from_utf8(&sends[1].bytes).unwrap();
        for part in ["before", "spring882", "winter774", "after"] {
            assert_eq!(body.matches(part).count(), 3, "{part}");
        }
    }
}

#[tokio::test]
async fn live_provider_diagnostics_are_safe_in_events_and_on_disk() {
    let model = Arc::new(Capture::default());
    model
        .replies
        .lock()
        .unwrap()
        .push_back(vec![Err(ModelError::Fatal(fragments().concat()))]);
    let (events, journal) = live(&model, private(), 1).await;
    model.check(1);
    assert!(events.contains("Failure"));
    check_safe(&events);
    check_safe(&journal);
}

#[tokio::test]
async fn a_newly_registered_value_does_not_lock_an_old_session() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chat");
    let old = Arc::new(Capture::default());
    old.replies.lock().unwrap().push_back(vec![
        Ok(Piece::Block(signed(
            r#"{"type":"thinking","thinking":"plan","signature":"violet meadow"}"#,
        ))),
        Ok(Piece::Block(Block::Text("answer".into()))),
        Ok(Piece::End(Stop::Done)),
    ]);
    open_live(&old, private(), 1, &path, How::Create, vec![]).await;
    old.check(1);
    let model = Arc::new(Capture::default());
    let events = open_live(
        &model,
        private(),
        1,
        &path,
        How::Resume,
        vec!["violet meadow".into()],
    )
    .await;
    model.check(1);
    assert!(events.contains("Used") && !events.contains("LocalPolicyBlock"));
    let sends = model.sends.lock().unwrap();
    assert!(String::from_utf8_lossy(&sends[0].bytes).contains("violet meadow"));
}

#[tokio::test]
async fn a_signed_fragment_cannot_leak_into_a_failed_live_attempt() {
    let model = Arc::new(Capture::default());
    model.replies.lock().unwrap().push_back(vec![
        Ok(Piece::Block(signed(r#"{"signature":"900101-1234567"}"#))),
        Err(ModelError::Fatal("provider stopped".into())),
    ]);
    let (events, journal) = live(&model, private(), 1).await;
    model.check(1);
    check_safe(&events);
    check_safe(&journal);
}

struct Reader;
impl Looks for Reader {
    fn look<'a>(
        &'a self,
        _: &'a Step,
        _: &'a str,
        args: &'a Json,
        _: &'a Cx,
    ) -> BoxFuture<'a, Result<String, WorkerError>> {
        Box::pin(async move {
            assert_eq!(args.0, r#"{ "scope" : "example" }"#);
            Ok(fragments().concat())
        })
    }
}

#[tokio::test]
async fn private_look_descriptions_results_call_ids_and_json_are_exact() {
    let mut run = private();
    run.looks.push(Look {
        name: "read".into(),
        about: fragments().concat(),
        schema: Json(r#"{"type":"object"}"#.into()),
    });
    let step = Step {
        engine: "reader".into(),
        owner: run.owner.clone(),
        key: StepKey("step".into()),
        basis: vec![],
        seen: None,
    };
    let args = r#"{ "scope" : "example" }"#;
    let model = Arc::new(Capture::default());
    model.replies.lock().unwrap().push_back(vec![
        Ok(Piece::Block(Block::Call {
            id: "id-012".into(),
            item_id: Some("item-345".into()),
            tool: "read".into(),
            args: Json(args.into()),
        })),
        Ok(Piece::End(Stop::Calls)),
    ]);
    let result = PrivateHost::new(model.clone(), 128)
        .private(run, Some((&step, &Reader)), &Cancel::default())
        .await;
    assert_eq!(result.end, PrivateEnd::Answer(Json("1".into())));
    model.check(2);
    let sends = model.sends.lock().unwrap();
    let body = std::str::from_utf8(&sends[1].bytes).unwrap();
    assert!(body.contains(args));
    assert_eq!(body.matches("id-012").count(), 2);
    for part in ["before", "spring882", "winter774", "after"] {
        assert_eq!(body.matches(part).count(), 2, "{part}");
    }
}

#[tokio::test]
async fn the_shared_private_host_leaves_room_for_thinking() {
    let model = Arc::new(Capture::default());
    let parts = Parts::new(model.clone(), Gate::new(Box::new(Deny)), |_| {
        Err::<FileStore, _>(StoreError::Unsure("unused".into()))
    });
    let app = Icarus::new(parts);
    let limits = [(None, 32_768), (Some(900), 900)];
    for (own, _) in limits {
        let mut run = private();
        run.max_output = own;
        app.private_host()
            .private(run, None, &Cancel::default())
            .await;
    }
    let requests = model.requests.lock().unwrap();
    let sent: Vec<_> = requests.iter().map(|r| r.max_output).collect();
    assert_eq!(sent, limits.map(|(_, sent)| sent));
}
