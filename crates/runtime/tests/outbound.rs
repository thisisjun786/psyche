// SPDX-License-Identifier: AGPL-3.0-only
//! Observe what enters the adapter and the exact bytes handed to the transport.
use psyche_outlets::{
    BoxFuture,
    model::{Answering, Model},
    outlets::Cx,
    run::{Host, Looks, WorkerError},
    store::StoreError,
};
use psyche_permission::{Gate, Rules};
use psyche_record::FileStore;
use psyche_runtime::{EventKind, How, Icarus, Parts, host::private::PrivateHost};
use psyche_types::*;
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
        psyche_outlets::wire::wire(request, Format::Messages, "stable")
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
            check_safe(&format!("{request:?}"));
            for payload in [&wire.bytes, &wire.plain] {
                let body = std::str::from_utf8(payload).unwrap();
                check_safe(body);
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
async fn private_input_and_repair_mask_both_streamed_and_finished_text() {
    for blocks in [true, false] {
        let model = Arc::new(Capture::default());
        model.replies.lock().unwrap().push_back(split_reply(blocks));
        let mut run = private();
        run.instructions = fragments().concat();
        run.input = fragments().concat();
        let result = execute(&model, run).await;
        assert_eq!(result.end, PrivateEnd::Answer(Json("1".into())));
        model.check(2);
        let sends = model.sends.lock().unwrap();
        assert!(sends[0].is_continued_by(&sends[1]));
        let body = std::str::from_utf8(&sends[1].bytes).unwrap();
        assert_eq!(body.matches("before").count(), 3);
        assert_eq!(body.matches("after").count(), 3);
    }
}

#[tokio::test]
async fn structural_values_are_never_rewritten_or_shown_to_the_adapter() {
    for field in ["model", "name", "schema", "escaped", "lane"] {
        let mut run = private();
        match field {
            "model" => run.model = "900101-1234567".into(),
            "name" => run.shape.name = "password: spring882".into(),
            "schema" => run.shape.schema = Json(r#"{"const":4111111111111111}"#.into()),
            "escaped" => run.shape.schema = Json(r#"{"description":"900101-\u0031234567"}"#.into()),
            "lane" => run.lane = Lane("account number: 98237065432".into()),
            _ => unreachable!(),
        }
        let model = Arc::new(Capture::default());
        let result = execute(&model, run).await;
        model.check(0);
        assert!(result.usage.is_empty());
        assert_eq!(result.end, PrivateEnd::LocalPolicyBlock);
        check_safe(&format!("{:?}", result.end));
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
async fn schema_values_still_block_encoding_even_under_credential_declarations() {
    for schema in [
        r#"{"properties":{"password":{"type":"string","default":"spring882"}}}"#,
        r#"{"properties":{"password":{"anyOf":[{"const":"spring882"}]}}}"#,
        r#"{"properties":{"token":{"enum":["a1B2c3D4e5F6g7H8i9J0"]}}}"#,
        r#"{"properties":{"account_number":{"examples":["98237065432"]}}}"#,
        r#"{"properties":{"password":{"value":"spring882"}}}"#,
        r#"{"properties":{"password":{"description":"password: spring882"}}}"#,
        r#"{"properties":{"password":{"type":"string"},"violet\u0020meadow":{}}}"#,
        r#"{"properties":{"password":{"description":"900101-\u0031234567"}}}"#,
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
        model.check(0);
        assert_eq!(result.end, PrivateEnd::LocalPolicyBlock);
        check_safe(&format!("{:?}", result.end));
    }
}

#[tokio::test]
async fn a_schema_shaped_object_in_regular_data_keeps_its_secret_labels() {
    let model = Arc::new(Capture::default());
    let mut run = private();
    run.input = r#"{"properties":{"password":{"type":"spring882"}}}"#.into();
    assert!(matches!(
        execute(&model, run).await.end,
        PrivateEnd::Answer(_)
    ));
    model.check(1);
}

fn signed(raw: &str) -> Block {
    Block::Opaque {
        model: private().model,
        provider: Format::Messages.name().into(),
        raw: Json(raw.into()),
    }
}

#[tokio::test]
async fn a_sensitive_signature_stops_before_replay_and_clean_bytes_stay_exact() {
    for (raw, safe) in [
        (r#"{ "signature" : "v1-exact", "thinking":"safe" }"#, true),
        (r#"{"signature":"900101-1234567"}"#, false),
        (
            r#"{"signature":"900101-\u0031234567","signature":"clean"}"#,
            false,
        ),
    ] {
        let model = Arc::new(Capture::default());
        model.replies.lock().unwrap().push_back(vec![
            Ok(Piece::Block(signed(raw))),
            Ok(Piece::Text("not a number".into())),
            Ok(Piece::End(Stop::Done)),
        ]);
        let result = execute(&model, private()).await;
        if safe {
            model.check(2);
            let sends = model.sends.lock().unwrap();
            assert!(std::str::from_utf8(&sends[1].bytes).unwrap().contains(raw));
        } else {
            model.check(1);
            assert_eq!(result.usage.len(), 1);
            assert!(!matches!(result.end, PrivateEnd::Answer(_)));
            check_safe(&format!("{:?}", result.end));
        }
    }
}

#[tokio::test]
async fn private_provider_diagnostics_are_safe_to_record() {
    for error in [
        ModelError::Refused(fragments().concat()),
        ModelError::Fatal(fragments().concat()),
    ] {
        let model = Arc::new(Capture::default());
        model.replies.lock().unwrap().push_back(vec![Err(error)]);
        let result = execute(&model, private()).await;
        model.check(1);
        check_safe(&format!("{:?}", result.end));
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
        parts.summary_model = Some(psyche_runtime::SummaryModel::new(
            name.clone(),
            model.clone(),
        ));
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
        assert_eq!(part, psyche_runtime::Module::Gateway);
        assert_eq!(
            session.close().await,
            Err(psyche_runtime::Error::Unavailable(part))
        );
    } else {
        session.close().await.unwrap();
    }
    observed
}

#[tokio::test]
async fn live_replay_masks_splits_before_journaling_and_sending() {
    for blocks in [true, false] {
        let model = Arc::new(Capture::default());
        model.replies.lock().unwrap().push_back(split_reply(blocks));
        let mut run = private();
        run.input = fragments().concat();
        let (events, journal) = live(&model, run, 2).await;
        model.check(2);
        check_safe(&events);
        check_safe(&journal);
        let sends = model.sends.lock().unwrap();
        assert!(sends[0].is_continued_by(&sends[1]));
        let body = std::str::from_utf8(&sends[1].bytes).unwrap();
        assert_eq!(body.matches("before").count(), 3);
        assert_eq!(body.matches("after").count(), 3);
    }
}

#[tokio::test]
async fn live_structural_failure_has_no_receipt_and_no_model_attempt() {
    let model = Arc::new(Capture::default());
    let mut run = private();
    run.model = "900101-1234567".into();
    let (events, _) = live(&model, run, 1).await;
    model.check(0);
    assert!(events.contains("LocalPolicyBlock") && !events.contains("Used"));
    check_safe(&events);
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
async fn newly_protected_signature_on_resume_prevents_even_encoding() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chat");
    let old = Arc::new(Capture::default());
    old.replies.lock().unwrap().push_back(vec![
        Ok(Piece::Block(signed(r#"{"signature":"violet meadow"}"#))),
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
    model.check(0);
    assert!(events.contains("LocalPolicyBlock") && !events.contains("Used"));
    assert!(!events.contains("violet"));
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

#[tokio::test]
async fn a_split_across_signed_and_plain_blocks_is_not_replayed() {
    let model = Arc::new(Capture::default());
    model.replies.lock().unwrap().push_back(vec![
        Ok(Piece::Block(Block::Text("4111 1111 ".into()))),
        Ok(Piece::Block(signed(r#"{"signature":"v1-exact"}"#))),
        Ok(Piece::Block(Block::Text("1111 1111".into()))),
        Ok(Piece::End(Stop::Done)),
    ]);
    let result = execute(&model, private()).await;
    model.check(1);
    assert!(!matches!(result.end, PrivateEnd::Answer(_)));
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
            Ok(match args.0.as_str() {
                r#"{"part":"first"}"# => "4111 1111 ".into(),
                r#"{"part":"last"}"# => "1111 1111".into(),
                _ => fragments().concat(),
            })
        })
    }
}

#[tokio::test]
async fn private_look_descriptions_and_results_are_masked_but_call_ids_and_json_are_exact() {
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
    assert_eq!(body.matches("before").count(), 2);
    assert_eq!(body.matches("after").count(), 2);
}

#[test]
fn single_character_streams_never_release_a_sensitive_prefix() {
    for (label, number) in [
        ("account number", "12345678"),
        ("account", "210456789012"),
        ("SSN", "123-45-6789"),
        ("IBAN", "GB82 WEST 1234 5698 7654 32"),
        ("Paid with", "4111 1111 1111 1111"),
        ("ID", "900101-1234567"),
    ] {
        let mut stream = psyche_record::StreamingMasker::new(vec![]);
        let mut shown = String::new();
        let expected = format!("{label} «redacted-secret»");
        for ch in format!("{label} {number}").chars() {
            shown.push_str(&stream.push(&ch.to_string()));
            assert!(
                expected.starts_with(&shown),
                "stream emitted an undecided prefix"
            );
        }
        shown.push_str(&stream.finish());
        assert_eq!(shown, expected);
    }
}

#[tokio::test]
async fn configured_literals_split_between_finished_blocks_leave_no_fragments_on_disk() {
    let model = Arc::new(Capture::default());
    model.replies.lock().unwrap().push_back(vec![
        Ok(Piece::Block(Block::Text("left violet".into()))),
        Ok(Piece::Block(Block::Text(" meadow right".into()))),
        Ok(Piece::End(Stop::Done)),
    ]);
    let (events, journal) = live(&model, private(), 2).await;
    model.check(2);
    let sends = model.sends.lock().unwrap();
    for text in [
        &events[..],
        &journal,
        std::str::from_utf8(&sends[1].bytes).unwrap(),
    ] {
        assert!(!text.contains("violet") && !text.contains("meadow"));
        assert!(text.contains("left «redacted-secret» right"));
    }
}

#[tokio::test]
async fn a_blocked_summary_route_stops_before_a_foreground_retry() {
    let model = Arc::new(Capture {
        summary_model: Some("violet meadow".into()),
        ..Default::default()
    });
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chat");
    open_live(&model, private(), 1, &path, How::Create, vec![]).await;
    model
        .replies
        .lock()
        .unwrap()
        .push_back(vec![Err(ModelError::TooLong)]);
    let events = open_live(
        &model,
        private(),
        1,
        &path,
        How::Resume,
        vec!["violet meadow".into()],
    )
    .await;
    // Just the initial answer and the length refusal reached the provider.
    model.check(2);
    assert!(events.contains("LocalPolicyBlock"));
    assert!(!events.contains(&*psyche_runtime::Module::Gateway.cause()));
    assert!(!events.contains("violet meadow"));
}

#[tokio::test]
async fn a_new_hidden_value_is_removed_from_replay_and_the_summary_request() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chat");
    let model = Arc::new(Capture::default());
    let mut original = private();
    original.input = r"before violet\u0020meadow after".into();
    open_live(&model, original, 1, &path, How::Create, vec![]).await;
    model.replies.lock().unwrap().extend([
        vec![Err(ModelError::TooLong)],
        vec![Err(ModelError::TooLong)],
    ]);
    open_live(
        &model,
        private(),
        1,
        &path,
        How::Resume,
        vec!["violet meadow".into()],
    )
    .await;
    model.check(4);
    let sends = model.sends.lock().unwrap();
    assert!(
        std::str::from_utf8(&sends[0].bytes)
            .unwrap()
            .contains("violet")
    );
    for wire in &sends[1..] {
        for payload in [&wire.bytes, &wire.plain] {
            let body = std::str::from_utf8(payload).unwrap();
            assert!(!body.contains("violet") && !body.contains("meadow"));
            assert!(body.contains("before «redacted-secret» after"));
        }
    }
}

#[tokio::test]
async fn a_number_spanning_distinct_result_slots_blocks_the_follow_up() {
    let mut run = private();
    run.looks.push(Look {
        name: "read".into(),
        about: "Read a fragment".into(),
        schema: Json(r#"{"type":"object"}"#.into()),
    });
    let step = Step {
        engine: "reader".into(),
        owner: run.owner.clone(),
        key: StepKey("step".into()),
        basis: vec![],
        seen: None,
    };
    let read = |id: &str| {
        Ok(Piece::Block(Block::Call {
            id: id.into(),
            item_id: None,
            tool: "read".into(),
            args: Json(format!(r#"{{"part":"{id}"}}"#)),
        }))
    };
    let model = Arc::new(Capture::default());
    model.replies.lock().unwrap().push_back(vec![
        read("first"),
        read("last"),
        Ok(Piece::End(Stop::Calls)),
    ]);
    let result = PrivateHost::new(model.clone(), 128)
        .private(run, Some((&step, &Reader)), &Cancel::default())
        .await;
    model.check(1);
    assert!(!matches!(result.end, PrivateEnd::Answer(_)));
}

#[tokio::test]
async fn private_hosts_apply_product_hidden_values_before_encoding() {
    let model = Arc::new(Capture::default());
    let mut run = private();
    run.input = "Keep violet meadow private.".into();
    let host = PrivateHost::new(model.clone(), 128).with_hidden(vec!["violet meadow".into()]);
    host.private(run, None, &Cancel::default()).await;
    model.check(1);
    let requests = model.requests.lock().unwrap();
    assert!(!format!("{requests:?}").contains("violet meadow"));
    assert!(
        !String::from_utf8_lossy(&model.sends.lock().unwrap()[0].bytes).contains("violet meadow")
    );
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

#[tokio::test]
async fn embedded_and_duplicate_fields_are_safe_in_previews_payloads_and_errors() {
    for raw in [
        r#"Request failed: {"account_number":"98237065432"}"#,
        r#"Request failed: {"account_numbers":["98237065432"]}"#,
        r#"{"account_number":"98237065432","account_number":null}"#,
        r#"before {"account\u005fnumber":"98237065432","account_number":null} after"#,
        "{\n  \"accountNumber\": \"98237065432\"\n}",
    ] {
        let mut stream = psyche_record::StreamingMasker::new(vec![]);
        let mut shown = String::new();
        for ch in raw.chars() {
            shown.push_str(&stream.push(&ch.to_string()));
            assert!(!shown.contains("98237"));
        }
        shown.push_str(&stream.finish());
        check_safe(&shown);
        let model = Arc::new(Capture::default());
        model
            .replies
            .lock()
            .unwrap()
            .push_back(vec![Err(ModelError::Refused(raw.into()))]);
        let mut run = private();
        run.input = raw.into();
        let result = execute(&model, run).await;
        check_safe(&format!("{:?}", result.end));
        model.check(1);
    }
}

#[tokio::test]
async fn replay_keeps_clean_thinking_and_omits_the_redacted_copy() {
    let signature = ["ghp_", "ABCDE98765abcde"].concat();
    let original =
        format!(r#"{{ "type":"thinking","thinking":"plan","signature":"{signature}" }}"#);
    for (thinking, replay) in [
        ("plan", true),
        ("violet meadow", false),
        ("password: spring882", false),
    ] {
        let model = Arc::new(Capture::default());
        let raw = original.replace("plan", thinking);
        model.replies.lock().unwrap().push_back(vec![
            Ok(Piece::Block(signed(&raw))),
            Ok(Piece::Block(Block::Text("safe answer".into()))),
            Ok(Piece::End(Stop::Done)),
        ]);
        let (events, journal) = live(&model, private(), 2).await;
        model.check(2);
        let sends = model.sends.lock().unwrap();
        let next = std::str::from_utf8(&sends[1].bytes).unwrap();
        for text in [&events[..], &journal, next] {
            assert!(!text.contains("violet") && !text.contains("spring882"));
            assert!(text.contains("safe answer"));
        }
        assert_eq!(next.contains(&original), replay);
        assert_eq!(next.contains("signature"), replay);
        assert_eq!(journal.contains("redacted-secret"), !replay);
    }
}

#[tokio::test]
async fn chat_and_model_numbers_have_different_contexts_through_replay() {
    let card = "4111111111111111";
    let model = Arc::new(Capture::default());
    let answer = format!("let n = {card};");
    model.replies.lock().unwrap().push_back(vec![
        Ok(Piece::Text(answer.clone())),
        Ok(Piece::End(Stop::Done)),
    ]);
    let mut run = private();
    run.input = card.into();
    let (events, journal) = live(&model, run, 2).await;
    let sends = model.sends.lock().unwrap();
    assert!(!std::str::from_utf8(&sends[0].bytes).unwrap().contains(card));
    for text in [
        &events[..],
        &journal,
        std::str::from_utf8(&sends[1].bytes).unwrap(),
    ] {
        assert!(text.contains(&answer));
        assert!(!text.replace(&answer, "").contains(card));
    }
    assert!(journal.contains("redacted-secret"));
    assert!(
        std::str::from_utf8(&sends[1].bytes)
            .unwrap()
            .contains("redacted-secret")
    );
}

#[tokio::test]
async fn responses_text_is_safe_in_preview_journal_and_follow_up() {
    let model = Arc::new(Capture::default());
    let raw = r#"{ "type":"message","role":"assistant","content":[{"type":"output_text","text":"visible violet\u0020meadow"},{"type":"refusal","refusal":"password: spring882"}] }"#;
    model.replies.lock().unwrap().push_back(vec![
        Ok(Piece::Text("visible violet meadow".into())),
        Ok(Piece::Block(Block::Opaque {
            provider: Format::Responses.name().into(),
            model: private().model,
            raw: Json(raw.into()),
        })),
        Ok(Piece::End(Stop::Done)),
    ]);
    let (events, journal) = live(&model, private(), 2).await;
    model.check(2);
    let sends = model.sends.lock().unwrap();
    let next = std::str::from_utf8(&sends[1].bytes).unwrap();
    for text in [&events[..], &journal, next] {
        assert!(text.contains("visible «redacted-secret»"));
        assert!(!text.contains("violet") && !text.contains("spring882"));
    }
    assert!(journal.contains("password: «redacted-secret»"));
}
