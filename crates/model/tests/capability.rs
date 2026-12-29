// SPDX-License-Identifier: MIT
//! Probe models over a local server, a scripted client and counting stand-ins.
//! Nothing here reaches a provider.
use psyche_model::{
    Clock, Connection, Gateway,
    capability::{Registration, Registry, RegistryError, Stale, standard},
};
use psyche_outlets::{
    BoxFuture, Cancel, Embed, PortError, Use,
    capability::{
        Answered, Capability, Change, Failure, Gate, Lane, Output, Reason, Record, RouteKey,
        RouteKind, Subject, Trial, Trouble, Verdict,
    },
    image::{ImageRequest, Picture},
    judgment::{Judgment, Primitive},
    model::{Model, ModelError, Request},
    thinking::Protocol,
};
use psyche_types::{At, Json};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

const KEY: &str = "sk-test-only-credential";
const MODEL: &str = "example-model";

struct Still;
impl Clock for Still {
    fn now(&self) -> At {
        At(1)
    }
}

type Alter = fn(&mut Registration);
type Reply = fn(&Value) -> Result<Value, u16>;
type Warnings = Arc<Mutex<Vec<Stale>>>;

fn registry(folder: &Path) -> (Registry, Warnings) {
    let heard = Warnings::default();
    let sink = heard.clone();
    let registry = Registry::new(folder.to_owned(), move |stale| {
        sink.lock().unwrap().push(stale.clone());
    });
    (registry, heard)
}

fn route(lane: Lane) -> RouteKey {
    RouteKey {
        lane,
        route_kind: RouteKind::Cli,
        api_protocol: "example-protocol".into(),
        provider_or_endpoint: "example".into(),
        client_version: Some("1.0.0".into()),
        model_id: MODEL.into(),
    }
}

fn registration(route: RouteKey, options: Vec<Capability>) -> Registration {
    Registration {
        name: "main".into(),
        route,
        metadata: Some(r#"{"context":200000}"#.into()),
        options,
    }
}

/// Answers every trial the way a model that supports everything would.
#[derive(Default)]
struct Able {
    asked: AtomicUsize,
    down: AtomicBool,
}

impl Able {
    fn asked(&self) -> usize {
        self.asked.load(Ordering::Relaxed)
    }
}

/// Follows the request like a model would, reading colors from the inputs.
fn painted(request: &ImageRequest) -> Vec<u8> {
    let (red, blue, green) = ([255, 0, 0], [0, 0, 255], [0, 200, 0]);
    let paint = |x, y| match (&request.mask, request.references.len()) {
        (Some(mask), _) if mask.changes(x, y) => red,
        (Some(_), _) => blue,
        (None, 2) if x >= 512 => green,
        (None, 0) if request.base.is_some() && x < 512 => blue,
        _ => red,
    };
    let picture = Picture::paint(1024, 1024, paint).unwrap();
    picture.bytes().to_vec()
}

fn able(trial: &Trial) -> Output {
    match trial {
        Trial::Text(request) => {
            let thinks = request.effort != "none" && !request.effort.is_empty();
            Output::Text(Answered {
                text: if request.shape.is_some() {
                    r#"{"place":"Paris","bridges":37}"#.into()
                } else {
                    "391 blue yellow".into()
                },
                calls: request
                    .tools
                    .iter()
                    .map(|tool| (tool.name.clone(), Json(r#"{"code":"K7Q2"}"#.into())))
                    .collect(),
                thinking: thinks,
                thinking_tokens: Some(if thinks { 50 } else { 0 }),
                output_tokens: Some(if thinks { 55 } else { 5 }),
            })
        }
        Trial::Embed { dimensions, .. } => {
            let vector = |x: f32, y: f32| {
                let mut vector = vec![0.0; dimensions.unwrap_or(4)];
                (vector[0], vector[1]) = (x, y);
                vector
            };
            Output::Vectors(vec![vector(1.0, 0.0), vector(0.9, 0.1), vector(0.0, 1.0)])
        }
        Trial::Rerank { documents, top, .. } => {
            let mut ranking = vec![(1, 0.9), (0, 0.1)];
            ranking.extend((2..documents.len()).map(|at| (at, 0.0)));
            ranking.truncate(top.unwrap_or(documents.len()));
            Output::Ranking(ranking)
        }
        Trial::Decision { primitive, .. } => Output::Decision(match primitive {
            Primitive::Noul => Judgment::Noul { yes: 0.9 },
            Primitive::Choice { .. } => Judgment::Choice {
                probabilities: vec![0.1, 0.8, 0.1],
            },
            Primitive::Score { .. } => Judgment::Score {
                probabilities: vec![0.1, 0.1, 0.8],
            },
            Primitive::Box { .. } => Judgment::Box {
                image_index: 0,
                bounds: [0.0, 0.0, 0.5, 1.0],
                confidence: 0.9,
            },
        }),
        Trial::Image(request) => Output::Images {
            // It accepts a size and returns its usual one.
            files: vec![painted(request)],
            quality: request.quality.clone(),
        },
    }
}

impl Subject for Able {
    fn ask<'a>(
        &'a self,
        trial: &'a Trial,
        _cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Output, Trouble>> {
        Box::pin(async move {
            self.asked.fetch_add(1, Ordering::Relaxed);
            if self.down.load(Ordering::Relaxed) {
                return Err(Trouble::Inconclusive);
            }
            Ok(able(trial))
        })
    }
}

#[tokio::test]
async fn unproven_options_reach_no_implementation_in_any_lane() {
    let failing = [
        (Lane::Text, Capability::ThinkingBudget(2048)),
        (Lane::Embed, Capability::Dimensions(256)),
        (Lane::Rerank, Capability::Top(1)),
        (Lane::Decision, Capability::Box),
        (
            Lane::Image,
            Capability::Size {
                width: 512,
                height: 512,
            },
        ),
    ];
    for (lane, option) in failing {
        let folder = tempfile::tempdir().unwrap();
        let (registry, _) = registry(folder.path());
        let mut options = standard(lane);
        options.retain(|known| *known != option);
        let subject = Able::default();
        let record = registry
            .register(
                &registration(route(lane), options.clone()),
                &subject,
                &Cancel::default(),
            )
            .await
            .unwrap();
        assert_eq!(subject.asked(), options.len());
        for known in &options {
            assert_eq!(record.verdict(known), Verdict::Verified, "{known:?}");
        }
        let sends = AtomicUsize::new(0);
        let send = |sends: &AtomicUsize| sends.fetch_add(1, Ordering::Relaxed);
        let mut failed = record.clone();
        failed.options.push(psyche_outlets::capability::Tried {
            option: option.clone(),
            verdict: Verdict::Failed(Failure::WrongOutput),
        });
        for (record, reason) in [
            (record.clone(), Reason::Unverified),
            (failed, Reason::Failed(Failure::WrongOutput)),
        ] {
            let gate = Gate::new(&sends, Arc::new(record));
            let refusal = gate
                .admit(std::slice::from_ref(&option))
                .map(|sends| send(sends))
                .unwrap_err();
            assert_eq!((refusal.lane, &refusal.option), (lane, &option));
            assert_eq!(refusal.reason, reason);
            assert_eq!(sends.load(Ordering::Relaxed), 0);
            gate.admit(&options).map(|sends| send(sends)).unwrap();
            assert_eq!(sends.swap(0, Ordering::Relaxed), 1);
        }
    }
}

struct Vectors(AtomicUsize);
impl Embed for Vectors {
    fn name(&self) -> &str {
        MODEL
    }
    fn dims(&self) -> usize {
        4
    }
    fn embed<'a>(
        &'a self,
        texts: &'a [String],
        _purpose: Use,
        _cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, PortError>> {
        self.0.fetch_add(1, Ordering::Relaxed);
        Box::pin(async { Ok(vec![vec![0.5; 4]; texts.len()]) })
    }
}

#[tokio::test]
async fn an_embedding_model_behind_a_gate_keeps_to_its_record() {
    let folder = tempfile::tempdir().unwrap();
    let (registry, _) = registry(folder.path());
    let options = vec![Capability::EmbedStored, Capability::Dimensions(4)];
    let record = registry
        .register(
            &registration(route(Lane::Embed), options),
            &Able::default(),
            &Cancel::default(),
        )
        .await
        .unwrap();
    let gate = Gate::new(Vectors(AtomicUsize::new(0)), Arc::new(record));
    let (texts, cancel) = (["one".to_owned()], Cancel::default());
    assert!(gate.embed(&texts, Use::Asked, &cancel).await.is_err());
    let inner = |gate: &Gate<Vectors>| gate.admit(&[]).unwrap().0.load(Ordering::Relaxed);
    assert_eq!(inner(&gate), 0);
    assert!(gate.embed(&texts, Use::Stored, &cancel).await.is_ok());
    assert_eq!(inner(&gate), 1);
}

#[tokio::test]
async fn an_accepted_option_that_the_output_ignores_has_failed() {
    let folder = tempfile::tempdir().unwrap();
    let (registry, _) = registry(folder.path());
    let size = |width| Capability::Size {
        width,
        height: 1024,
    };
    let quality = Capability::Quality("high".into());
    let options = vec![
        size(1024),
        size(512),
        Capability::Count(2),
        quality.clone(),
        Capability::Edit,
        Capability::Mask,
        Capability::References,
    ];
    let subject = Able::default();
    let record = registry
        .register(
            &registration(route(Lane::Image), options),
            &subject,
            &Cancel::default(),
        )
        .await
        .unwrap();
    let wrong = Verdict::Failed(Failure::WrongOutput);
    assert_eq!(record.verdict(&size(1024)), Verdict::Verified);
    assert_eq!(record.verdict(&size(512)), wrong);
    assert_eq!(record.verdict(&Capability::Count(2)), wrong);
    assert_eq!(record.verdict(&quality), Verdict::Verified);
    for option in [Capability::Edit, Capability::Mask, Capability::References] {
        assert_eq!(record.verdict(&option), Verdict::Verified, "{option}");
    }
    assert_eq!(subject.asked(), 8);
}

#[tokio::test]
async fn only_the_first_registration_and_a_request_send_trials() {
    let folder = tempfile::tempdir().unwrap();
    let subject = Able::default();
    let cancel = Cancel::default();
    let mut model = registration(route(Lane::Text), vec![Capability::ThinkingOff]);
    let (first, _) = registry(folder.path());
    let record = first.register(&model, &subject, &cancel).await.unwrap();
    assert_eq!((subject.asked(), record.runs), (2, 1));

    // A new process, any time later.
    let (reopened, warnings) = registry(folder.path());
    for _ in 0..3 {
        let again = reopened.register(&model, &subject, &cancel).await.unwrap();
        assert_eq!(again, record);
    }
    assert_eq!(reopened.records().unwrap(), std::slice::from_ref(&record));
    assert!(warnings.lock().unwrap().is_empty());
    assert_eq!(subject.asked(), 2);

    let changes: [(Alter, Change); 4] = [
        (
            |m| m.route.client_version = Some("1.0.1".into()),
            Change::ClientVersion,
        ),
        (
            |m| m.route.provider_or_endpoint = "other".into(),
            Change::Endpoint,
        ),
        (
            |m| m.route.api_protocol = "other-protocol".into(),
            Change::ApiProtocol,
        ),
        (|m| m.metadata = None, Change::Metadata),
    ];
    let mut expected = Vec::new();
    for (change, name) in changes {
        change(&mut model);
        expected.push(name);
        let stale = reopened.register(&model, &subject, &cancel).await.unwrap();
        assert_eq!(stale.stale(), expected);
        let warning = warnings.lock().unwrap().pop().unwrap();
        assert_eq!(warning.changes, expected);
        assert_eq!(warning.model, MODEL);
        // Calls continue on the last verdicts.
        assert_eq!(stale.allow(&[Capability::ThinkingOff]), Ok(()));
        assert_eq!(stale.probed, record.probed);
    }
    assert_eq!(subject.asked(), 2);
    // The mark is stored, so a settings screen sees it too.
    assert_eq!(reopened.records().unwrap()[0].stale(), expected);

    // Without a usable answer the record keeps its verdicts and its mark.
    subject.down.store(true, Ordering::Relaxed);
    let kept = reopened.reprobe(&model, &subject, &cancel).await.unwrap();
    assert_eq!((kept.stale(), kept.runs), (expected, 2));
    assert_eq!(kept.allow(&[Capability::ThinkingOff]), Ok(()));
    subject.down.store(false, Ordering::Relaxed);
    let before = subject.asked();
    let fresh = reopened.reprobe(&model, &subject, &cancel).await.unwrap();
    assert_eq!(subject.asked(), before + 2);
    assert_eq!((fresh.stale(), fresh.runs), (vec![], 3));
}

#[tokio::test]
async fn a_failed_or_damaged_first_probe_is_not_repeated_by_itself() {
    let folder = tempfile::tempdir().unwrap();
    let (registry, _) = registry(folder.path());
    let subject = Able::default();
    let cancel = Cancel::default();
    let model = registration(route(Lane::Text), standard(Lane::Text));
    assert!(matches!(
        registry.reprobe(&model, &subject, &cancel).await,
        Err(RegistryError::Unregistered)
    ));
    subject.down.store(true, Ordering::Relaxed);
    let record = registry.register(&model, &subject, &cancel).await.unwrap();
    // The first trial already showed that the model does not answer.
    assert_eq!(subject.asked(), 1);
    let refusal = record.allow(&[]).unwrap_err();
    assert_eq!(refusal.option, Capability::Answer);
    subject.down.store(false, Ordering::Relaxed);
    assert_eq!(
        registry.register(&model, &subject, &cancel).await.unwrap(),
        record
    );
    assert_eq!(subject.asked(), 1);

    let files = || {
        let entries = std::fs::read_dir(folder.path()).unwrap();
        let paths = entries.map(|entry| entry.unwrap().path());
        paths.filter(|path| path.extension().is_some_and(|kind| kind == "json"))
    };
    std::fs::write(files().next().unwrap(), "{").unwrap();
    assert!(matches!(
        registry.register(&model, &subject, &cancel).await,
        Err(RegistryError::Damaged)
    ));
    assert_eq!(subject.asked(), 1);
    let fresh = registry.reprobe(&model, &subject, &cancel).await.unwrap();
    assert_eq!(fresh.allow(&standard(Lane::Text)), Ok(()));
    assert_eq!(files().count(), 1);
}

/// Holds its answers back until the test lets them go.
struct Slow {
    able: Able,
    started: tokio::sync::Notify,
    release: tokio::sync::Semaphore,
}

impl Slow {
    fn new() -> Self {
        Self {
            able: Able::default(),
            started: tokio::sync::Notify::new(),
            release: tokio::sync::Semaphore::new(0),
        }
    }
}

impl Subject for Slow {
    fn ask<'a>(
        &'a self,
        trial: &'a Trial,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Output, Trouble>> {
        Box::pin(async move {
            self.started.notify_one();
            let _permit = self.release.acquire().await.unwrap();
            self.able.ask(trial, cancel).await
        })
    }
}

#[tokio::test]
async fn a_registration_waits_for_the_first_probe_of_another() {
    let folder = tempfile::tempdir().unwrap();
    let model = registration(route(Lane::Text), standard(Lane::Text));
    let (subject, idle) = (Slow::new(), Able::default());
    let (first, _) = registry(folder.path());
    let (second, _) = registry(folder.path());
    let cancel = Cancel::default();
    let others = async {
        subject.started.notified().await;
        let stop = Cancel::default();
        let mut waiting = Box::pin(second.register(&model, &idle, &stop));
        let short = std::time::Duration::from_millis(120);
        assert!(tokio::time::timeout(short, &mut waiting).await.is_err());
        stop.cancel();
        assert!(matches!(waiting.await, Err(RegistryError::Cancelled)));
        let waiting = second.register(&model, &idle, &cancel);
        subject.release.add_permits(1);
        waiting.await.unwrap()
    };
    let (probed, waited) = tokio::join!(first.register(&model, &subject, &cancel), others);
    assert_eq!(probed.unwrap(), waited);
    assert_eq!(waited.allow(&standard(Lane::Text)), Ok(()));
    assert_eq!(idle.asked(), 0);
}

#[tokio::test]
async fn a_probe_that_measured_nothing_leaves_a_changed_route_stale() {
    let folder = tempfile::tempdir().unwrap();
    let (registry, warnings) = registry(folder.path());
    let (subject, cancel) = (Able::default(), Cancel::default());
    subject.down.store(true, Ordering::Relaxed);
    let mut model = registration(route(Lane::Text), standard(Lane::Text));
    registry.register(&model, &subject, &cancel).await.unwrap();
    model.route.provider_or_endpoint = "other".into();
    let record = registry.reprobe(&model, &subject, &cancel).await.unwrap();
    assert_eq!(record.stale(), [Change::Endpoint]);
    registry.register(&model, &subject, &cancel).await.unwrap();
    assert_eq!(warnings.lock().unwrap().len(), 2);
    subject.down.store(false, Ordering::Relaxed);
    let record = registry.reprobe(&model, &subject, &cancel).await.unwrap();
    assert!(record.stale().is_empty());
}

#[tokio::test]
async fn verdicts_of_two_addresses_never_mix() {
    let folder = tempfile::tempdir().unwrap();
    let (registry, _) = registry(folder.path());
    let (able, cancel) = (Able::default(), Cancel::default());
    /// Answers only the base trial.
    struct Partly<'a>(&'a Able, AtomicUsize);
    impl Subject for Partly<'_> {
        fn ask<'a>(
            &'a self,
            trial: &'a Trial,
            cancel: &'a Cancel,
        ) -> BoxFuture<'a, Result<Output, Trouble>> {
            if self.1.fetch_add(1, Ordering::Relaxed) == 0 {
                return self.0.ask(trial, cancel);
            }
            Box::pin(async { Err(Trouble::Inconclusive) })
        }
    }
    let mut model = registration(route(Lane::Rerank), vec![Capability::Top(1)]);
    let first = registry.register(&model, &able, &cancel).await.unwrap();
    assert_eq!(first.verdict(&Capability::Top(1)), Verdict::Verified);
    model.route.provider_or_endpoint = "other".into();
    let partly = Partly(&able, AtomicUsize::new(0));
    let moved = registry.reprobe(&model, &partly, &cancel).await.unwrap();
    assert_eq!(moved.verdict(&Capability::Rank), Verdict::Verified);
    assert_eq!(moved.verdict(&Capability::Top(1)), Verdict::Unverified);
    assert!(moved.stale().is_empty());
}

/// A Chat Completions provider that answers from the request it reads.
struct Provider {
    url: String,
    seen: Arc<Mutex<Vec<Value>>>,
}

impl Provider {
    fn start(answer: Reply) -> Self {
        let socket = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", socket.local_addr().unwrap());
        let seen = Arc::<Mutex<Vec<Value>>>::default();
        let log = seen.clone();
        std::thread::spawn(move || {
            for stream in socket.incoming() {
                let mut reader = BufReader::new(stream.unwrap());
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    if let Some(n) = line.to_lowercase().strip_prefix("content-length:") {
                        length = n.trim().parse().unwrap();
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let body: Value = serde_json::from_slice(&body).unwrap();
                log.lock().unwrap().push(body.clone());
                let reply = match answer(&body) {
                    Ok(message) => {
                        let first = json!({"model": body["model"], "choices":[{"index":0,
                            "delta": message["delta"], "finish_reason": message["finish"]}]});
                        let last = json!({"choices":[], "usage": message["usage"]});
                        format!(
                            "HTTP/1.1 200 OK\r\nconnection: close\r\n\r\ndata: {first}\n\ndata: {last}\n\ndata: [DONE]\n\n"
                        )
                    }
                    Err(status) => {
                        let error =
                            json!({"error":{"type":"invalid_request_error","message":"no"}})
                                .to_string();
                        format!(
                            "HTTP/1.1 {status} No\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{error}",
                            error.len()
                        )
                    }
                };
                let _ = reader.into_inner().write_all(reply.as_bytes());
            }
        });
        Self { url, seen }
    }

    fn open(&self) -> Gateway {
        let connection = Connection {
            protocol: Protocol::Chat,
            url: self.url.clone(),
            key: KEY.into(),
            account: "private-account".into(),
        };
        Gateway::open_connection(&connection, "same".into(), Arc::new(Still), |_| {}).unwrap()
    }

    fn requests(&self) -> usize {
        self.seen.lock().unwrap().len()
    }
}

fn said(text: &str, output: u64, thinking: Option<u64>) -> Value {
    let mut usage = json!({"prompt_tokens":9,"completion_tokens":output});
    if let Some(tokens) = thinking {
        usage["completion_tokens_details"] = json!({"reasoning_tokens":tokens});
    }
    json!({"delta":{"content":text},"finish":"stop","usage":usage})
}

fn request(effort: &str) -> Request {
    Request {
        model: MODEL.into(),
        thinking: None,
        effort: effort.into(),
        max_output: 256,
        affinity: psyche_types::Affinity::Lane(psyche_types::Lane("test".into())),
        lane: psyche_types::Lane("test".into()),
        tools: vec![],
        instructions: psyche_types::Instructions::default(),
        messages: vec![psyche_types::ConversationItem {
            role: psyche_types::Role::User,
            blocks: vec![psyche_types::Block::Text("Hello".into())],
        }],
        shape: None,
    }
}

async fn probed(gateway: &Gateway, folder: &Path) -> Record {
    let route = gateway.route_key(MODEL).await.unwrap();
    let model = registration(route, standard(Lane::Text));
    registry(folder)
        .0
        .register(&model, gateway, &Cancel::default())
        .await
        .unwrap()
}

#[tokio::test]
async fn accepted_thinking_off_that_still_thinks_fails_and_is_never_sent() {
    let providers: [Reply; 3] = [
        // Counted, only billed, and streamed under another name.
        |_| Ok(said("391", 90, Some(80))),
        |_| Ok(said("391", 90, None)),
        |_| {
            let mut reply = said("391", 3, Some(0));
            reply["delta"]["reasoning"] = json!("Let me think");
            Ok(reply)
        },
    ];
    for provider in providers {
        let provider = Provider::start(provider);
        let folder = tempfile::tempdir().unwrap();
        let gateway = provider.open();
        let record = probed(&gateway, folder.path()).await;
        assert_eq!(
            record.verdict(&Capability::ThinkingOff),
            Verdict::Failed(Failure::StillThinking)
        );
        let off = provider.seen.lock().unwrap()[1].clone();
        assert_eq!(off["thinking"], json!({"type":"disabled"}));

        let before = provider.requests();
        let bound = gateway.verified(vec![Arc::new(record)]);
        let error = bound.wire(&request("none")).unwrap_err();
        assert!(bound.diagnostic(&error).is_some());
        // Bytes that another encoder made meet the same check.
        let wire = gateway.wire(&request("none")).unwrap();
        let cancel = Cancel::default();
        assert_eq!(bound.send(&wire, &cancel).await.err(), Some(error));
        let refusal = bound.permits(&wire).unwrap_err();
        assert_eq!(refusal.option, Capability::ThinkingOff);
        assert_eq!(refusal.reason, Reason::Failed(Failure::StillThinking));
        let mut other = request("");
        other.model = "another-model".into();
        let refusal = bound.permits(&gateway.wire(&other).unwrap()).unwrap_err();
        assert_eq!(refusal.reason, Reason::Unregistered);
        assert_eq!(provider.requests(), before);

        let wire = bound.wire(&request("high")).unwrap();
        assert!(bound.send(&wire, &cancel).await.is_ok());
        assert_eq!(provider.requests(), before + 1);
    }
}

#[tokio::test]
async fn a_capable_provider_passes_and_a_refused_option_fails() {
    let provider = Provider::start(|body| {
        if !body["tools"].is_null() {
            return Ok(
                json!({"delta":{"tool_calls":[{"index":0,"id":"a","type":"function",
                "function":{"name":"record_code","arguments":"{\"code\":\"K7Q2\"}"}}]},
                "finish":"tool_calls","usage":{"completion_tokens":9}}),
            );
        }
        if !body["response_format"].is_null() {
            return Ok(said("{\"place\":\"Paris\",\"bridges\":37}", 12, Some(0)));
        }
        if body["messages"][0]["content"].is_array() {
            return Err(400);
        }
        let thinks = body["reasoning_effort"].is_string();
        let (output, thinking) = if thinks { (70, 60) } else { (3, 0) };
        Ok(said("391", output, Some(thinking)))
    });
    let folder = tempfile::tempdir().unwrap();
    let gateway = provider.open();
    let record = probed(&gateway, folder.path()).await;
    assert_eq!(
        record.verdict(&Capability::Vision),
        Verdict::Failed(Failure::Rejected)
    );
    let mut options = standard(Lane::Text);
    options.retain(|option| *option != Capability::Vision);
    assert_eq!(record.allow(&options), Ok(()));
    assert_eq!(record.current.route.api_protocol, "openai-chat");

    // The file names neither the key, the account nor the address.
    for entry in std::fs::read_dir(folder.path()).unwrap() {
        let path = entry.unwrap().path();
        let text = std::fs::read_to_string(&path).unwrap() + &path.display().to_string();
        let host = provider.url.trim_start_matches("http://");
        for private in [KEY, "private-account", host, "127.0.0.1"] {
            assert!(!text.contains(private));
        }
    }
    let route = gateway.route_key(MODEL).await.unwrap();
    assert!(gateway.route_key(KEY).await.is_err());
    let mut leaking = registration(route, vec![]);
    leaking.name = format!("main-{KEY}");
    let before = std::fs::read_dir(folder.path()).unwrap().count();
    assert!(matches!(
        registry(folder.path())
            .0
            .register(&leaking, &gateway, &Cancel::default())
            .await,
        Err(RegistryError::Secret)
    ));
    assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), before);
}

#[tokio::test]
async fn a_documented_claude_refusal_is_local_until_a_probe_asks() {
    let provider = Provider::start(|_| Err(400));
    let connection = Connection {
        protocol: Protocol::Messages,
        url: provider.url.clone(),
        key: KEY.into(),
        account: "private-account".into(),
    };
    let gateway =
        Gateway::open_connection(&connection, "same".into(), Arc::new(Still), |_| {}).unwrap();
    let mut off = request("none");
    off.model = "claude-opus-5-6".into();
    let mut budget = off.clone();
    budget.effort = String::new();
    budget.thinking = Some(Json(
        json!({"type":"enabled","budget_tokens":2048}).to_string(),
    ));
    for refused in [&off, &budget] {
        let error = gateway.wire(refused).unwrap_err();
        assert!(gateway.diagnostic(&error).is_some());
    }
    // Bytes that another encoder made meet the same rule.
    let mut wire = gateway.wire(&{
        let mut plain = off.clone();
        plain.effort = "low".into();
        plain
    });
    let wire = wire.as_mut().unwrap();
    let mut body: Value = serde_json::from_slice(&wire.bytes).unwrap();
    body["thinking"] = json!({"type":"disabled"});
    wire.bytes = body.to_string().into_bytes();
    let cancel = Cancel::default();
    let sent = gateway.send(wire, &cancel).await;
    assert!(matches!(sent.err(), Some(ModelError::Fatal(_))));
    assert_eq!(provider.requests(), 0);

    // Only a probe takes the question to the provider.
    let trial = Trial::Text(Box::new(off));
    let answer = gateway.ask(&trial, &Cancel::default()).await;
    assert!(matches!(answer, Err(Trouble::Refused)));
    let sent = provider.seen.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["thinking"], json!({"type":"disabled"}));
}

#[tokio::test]
async fn a_record_counts_only_on_its_own_route() {
    let provider = Provider::start(|_| Ok(said("391", 3, Some(0))));
    let folder = tempfile::tempdir().unwrap();
    let gateway = provider.open();
    let here = Arc::new(probed(&gateway, folder.path()).await);
    assert_eq!(here.verdict(&Capability::ThinkingOff), Verdict::Verified);
    let changes: [Alter; 3] = [
        |m| m.route.route_kind = RouteKind::Cli,
        |m| m.route.api_protocol = "anthropic-messages".into(),
        |m| m.route.provider_or_endpoint = "other".into(),
    ];
    let wire = gateway.wire(&request("none")).unwrap();
    for change in changes {
        let mut model = registration(here.current.route.clone(), vec![]);
        change(&mut model);
        let mut elsewhere = (*here).clone();
        elsewhere.current.route = model.route;
        let elsewhere = Arc::new(elsewhere);
        let bound = gateway.verified(vec![elsewhere.clone()]);
        let refusal = bound.permits(&wire).unwrap_err();
        assert_eq!(refusal.reason, Reason::Unregistered);

        // The other route comes first and proves less.
        let mut failed = (*elsewhere).clone();
        for tried in &mut failed.options {
            tried.verdict = Verdict::Failed(Failure::Rejected);
        }
        let both = gateway.verified(vec![Arc::new(failed), here.clone()]);
        assert_eq!(both.permits(&wire), Ok(()));
    }
    // A client update changes no route.
    let mut updated = (*here).clone();
    updated.current.route.client_version = Some("2.0.0".into());
    let bound = gateway.verified(vec![Arc::new(updated)]);
    assert_eq!(bound.permits(&wire), Ok(()));
}

#[test]
fn an_address_is_stored_only_as_a_digest() {
    let stored = RouteKey::endpoint("https://models.example.invalid/v1/").unwrap();
    assert!(stored.starts_with("endpoint:") && !stored.contains("example"));
    assert_eq!(
        stored,
        RouteKey::endpoint("https://models.example.invalid/v1").unwrap()
    );
    for url in ["https://key@host/v1", "https://host/v1?key=1", ""] {
        assert!(RouteKey::endpoint(url).is_err());
    }
    let mut route = route(Lane::Text);
    route.provider_or_endpoint = "https://host".into();
    assert!(route.check().is_err());
}

#[cfg(unix)]
mod client {
    use super::*;
    use psyche_model::{Provider, SignIn, Subscription};
    use std::os::unix::fs::PermissionsExt;

    struct Client(tempfile::TempDir);

    impl Client {
        fn new(replies: &Value) -> Self {
            let client = Self(tempfile::tempdir().unwrap());
            client.script("2.1.358", replies);
            let program = client.0.path().join("claude");
            let script = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/claude_cli.py");
            let folder = client.0.path().display();
            let text = format!("#!/bin/sh\nexec python3 -I '{script}' '{folder}' \"$@\"\n");
            std::fs::write(&program, text).unwrap();
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
            client
        }

        fn script(&self, version: &str, replies: &Value) {
            let script = json!({"version":version,"accounts":{"first":{"replies":replies}}});
            std::fs::write(self.0.path().join("script.json"), script.to_string()).unwrap();
        }

        fn open(&self) -> Gateway {
            let settings = Subscription {
                provider: Provider::Claude,
                sign_ins: vec![SignIn {
                    account: "private-account".into(),
                    directory: Some(self.0.path().join("first")),
                    managed: false,
                }],
                pin: None,
                order: vec![],
                program: Some(self.0.path().join("claude")),
                state: None,
                oauth: None,
            };
            Gateway::open_subscription(&settings, "same".into(), Arc::new(Still), |_| {}).unwrap()
        }

        fn launches(&self) -> Vec<Value> {
            std::fs::read_to_string(self.0.path().join("log.jsonl"))
                .unwrap_or_default()
                .lines()
                .map(|line| serde_json::from_str::<Value>(line).unwrap())
                .filter(|entry| entry["kind"] == "launch")
                .filter(|entry| entry["args"].to_string().contains("--include-partial"))
                .collect()
        }
    }

    #[tokio::test]
    async fn a_client_is_judged_by_its_answers_and_an_update_only_warns() {
        let answer = json!({"type":"text","text":"391"});
        let thought = json!({"type":"thinking","signature":"signed"});
        let done = |content: Value, output: u64| json!({"content":content,"stop":"end_turn","output":output});
        let replies = json!([
            done(json!([answer]), 3),
            done(json!([thought, answer]), 80), // Off, and it thinks anyway.
            done(json!([thought, answer]), 80), // A budget.
            done(json!([answer]), 3)            // An ordinary request.
        ]);
        let client = Client::new(&replies);
        let gateway = client.open();
        let route = gateway.route_key(MODEL).await.unwrap();
        assert_eq!(route.client_version.as_deref(), Some("2.1.358"));
        assert_eq!(route.route_kind, RouteKind::Cli);
        let budget = Capability::ThinkingBudget(2048);
        let options = vec![Capability::ThinkingOff, budget.clone()];
        let model = registration(route, options);
        let folder = tempfile::tempdir().unwrap();
        let (registry, warnings) = registry(folder.path());
        let cancel = Cancel::default();
        let record = registry.register(&model, &gateway, &cancel).await.unwrap();
        assert_eq!(
            record.verdict(&Capability::ThinkingOff),
            Verdict::Failed(Failure::StillThinking)
        );
        assert_eq!(record.verdict(&budget), Verdict::Verified);
        let launches = client.launches();
        assert_eq!(launches.len(), 3);
        assert!(launches[0]["env"]["MAX_THINKING_TOKENS"].is_null());
        assert_eq!(launches[1]["env"]["MAX_THINKING_TOKENS"], "0");
        assert_eq!(launches[2]["env"]["MAX_THINKING_TOKENS"], "2048");
        for launch in &launches {
            assert!(!launch["args"].to_string().contains("thinking-tokens"));
        }

        client.script("2.1.400", &replies);
        let mut updated = model.clone();
        updated.route = gateway.route_key(MODEL).await.unwrap();
        let stale = registry
            .register(&updated, &gateway, &cancel)
            .await
            .unwrap();
        assert_eq!(stale.stale(), [Change::ClientVersion]);
        assert_eq!(warnings.lock().unwrap().len(), 1);
        assert_eq!(client.launches().len(), 3);

        let bound = gateway.verified(vec![Arc::new(stale)]);
        assert!(matches!(
            bound.wire(&request("none")),
            Err(ModelError::Fatal(_))
        ));
        assert_eq!(client.launches().len(), 3);
        let wire = bound.wire(&request("")).unwrap();
        assert!(bound.send(&wire, &cancel).await.is_ok());
        assert_eq!(client.launches().len(), 4);
    }

    #[tokio::test]
    async fn a_budget_that_the_client_would_adjust_starts_no_client() {
        let client = Client::new(&json!([]));
        let gateway = client.open();
        for tokens in [100, 256] {
            let mut request = request("");
            let object = json!({"type":"enabled","budget_tokens":tokens});
            request.thinking = Some(Json(object.to_string()));
            let wire = gateway.wire(&request).unwrap();
            let cancel = Cancel::default();
            assert!(matches!(
                gateway.send(&wire, &cancel).await.err(),
                Some(ModelError::Refused(_))
            ));
        }
        assert!(client.launches().is_empty());
    }
}
