// SPDX-License-Identifier: AGPL-3.0-only
//! The optional Stencil Cloud pass against a local server that refuses what
//! the service refuses. Whatever goes wrong there, the usual path answers.
use base64::{Engine, prelude::BASE64_STANDARD};
use psys_mock_gateway::{MockGateway, Reply, Request, lanes as mock};
use psys_model::{
    Clock,
    judgment::{DecisionProtocol, FailoverJudge, JudgmentGateway},
    stencil::{CHAT_MODELS, Cloud, GEMINI_DECISION, JEV, WHISKERS},
};
use psys_outlets::{
    At, BoxFuture, Cancel, Focus, Owner, Relevance, RelevanceRequest,
    budget::{Allowance, Charge, Completion, Deferred, Settle, Task},
    image::Picture,
    judgment::{
        Judgment, JudgmentProvider, JudgmentQuestion, JudgmentResponse, JudgmentScope,
        JudgmentUsage, Primitive, Provenance, ProviderError, SourceCheck,
    },
    model::{Model, Piece},
    receipt::{LaneReceipt, Outcome},
};
use psys_types::{Affinity, Block, ConversationItem, Lane, Request as Prompt, Role, Usage};
use serde_json::json;
use std::{
    num::NonZeroUsize,
    sync::{Arc, Mutex},
    time::Duration,
};

const KEY: &str = "stencil-secret-0001";

struct Still;
impl Clock for Still {
    fn now(&self) -> At {
        At(7)
    }
}

/// The judge that the product already had.
struct Usual {
    boxes: bool,
    provenance: Provenance,
    answers: Result<f32, ProviderError>,
    asked: Mutex<Vec<Vec<JudgmentQuestion>>>,
}

impl Usual {
    fn new() -> Arc<Self> {
        Self::with(false, Ok(0.25))
    }
    fn with(boxes: bool, answers: Result<f32, ProviderError>) -> Arc<Self> {
        let asked = Mutex::default();
        Arc::new(Self {
            provenance: Provenance::Text,
            boxes,
            answers,
            asked,
        })
    }
    fn count(&self) -> usize {
        self.asked.lock().unwrap().len()
    }
}

impl JudgmentProvider for Usual {
    fn model_path(&self) -> &str {
        "Clef"
    }
    fn batch_cap(&self) -> NonZeroUsize {
        NonZeroUsize::new(64).unwrap()
    }
    fn supports_box(&self) -> bool {
        self.boxes
    }
    fn send<'a>(
        &'a self,
        questions: &'a [JudgmentQuestion],
        _: &'a Cancel,
    ) -> BoxFuture<'a, JudgmentResponse> {
        self.asked.lock().unwrap().push(questions.to_vec());
        let answer = |q: &JudgmentQuestion, yes| (q.id, Judgment::Noul { yes });
        let tokens = Usage {
            input: Some(5),
            output: Some(1),
            model: Some("Clef".into()),
            ..Usage::default()
        };
        let answers = self
            .answers
            .map(|yes| questions.iter().map(|q| answer(q, yes)).collect());
        Box::pin(async move {
            JudgmentResponse {
                answers,
                provenance: self.provenance,
                usage: Some(JudgmentUsage {
                    tokens,
                    cost_micros: Some(2),
                }),
            }
        })
    }
}

fn server() -> MockGateway {
    MockGateway::answering(answer)
}

fn answer(request: &Request) -> Reply {
    let score = |line: &str| if line.contains("error") { 1.0 } else { 0.1 };
    mock::stencil(request, |_, _| Some(vec![0.75, 0.25]), score)
}

fn cloud(server: &MockGateway) -> Cloud {
    Cloud::new(KEY).unwrap().at(&server.base_url()).unwrap()
}

fn judge(server: &MockGateway, usual: &Arc<Usual>) -> FailoverJudge {
    cloud(server).judge(usual.clone()).unwrap()
}

fn question(id: u64, prompt: &str, primitive: Primitive) -> JudgmentQuestion {
    JudgmentQuestion {
        id,
        scope: JudgmentScope {
            owner: Owner::new("product", "person", "agent").unwrap(),
            visibility_scope: "private".into(),
            reference_timestamp: At(1),
            source_revision: 1,
            model_path: "stencil-failover+Clef".into(),
            deadline: At(u64::MAX),
        },
        prompt: prompt.into(),
        inputs: vec![],
        primitive,
        min_confidence: 0.0,
        depends_on: None,
    }
}

fn noul(id: u64) -> JudgmentQuestion {
    question(id, "Is it so?", Primitive::Noul)
}

fn shown(kind: &str, bytes: &[u8]) -> JudgmentQuestion {
    let data = BASE64_STANDARD.encode(bytes);
    let images = vec![format!("data:image/{kind};base64,{data}")];
    question(1, "Mark the cat.", Primitive::Box { images })
}

fn yes(response: &JudgmentResponse) -> f32 {
    match response.answers.as_ref().unwrap()[..] {
        [(_, Judgment::Noul { yes })] => yes,
        ref other => panic!("{other:?}"),
    }
}

fn model(response: &JudgmentResponse) -> Option<&str> {
    response.usage.as_ref()?.tokens.model.as_deref()
}

#[tokio::test]
async fn the_mock_refuses_what_the_service_refuses() {
    let request = |headers: &[(&str, &str)]| Request {
        method: "POST".into(),
        path: "/v1/systemone".into(),
        headers: (headers.iter())
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect(),
        body: json!({"model":JEV,"questions":{"q0":{"type":"noul","instructions":"?"}}}),
    };
    let good = [
        ("authorization", "Bearer k"),
        ("accept", "application/json"),
        ("x-stencil-client", "psyche"),
        ("user-agent", "psyche"),
    ];
    let status = |request: &Request| match answer(request) {
        Reply::Status(status, _) | Reply::Headed(status, _, _) => status,
        _ => panic!("another kind of reply"),
    };
    assert_eq!(status(&request(&good)), 200);
    assert_eq!(status(&request(&good[..3])), 403);
    assert_eq!(status(&request(&good[1..])), 401);
    let danger = [&good[..], &[("typesafe-danger-zone-images", "true")]].concat();
    assert_eq!(status(&request(&danger)), 422);
}

#[tokio::test]
async fn each_question_goes_to_the_model_that_can_read_it() {
    let paint = |side| Picture::paint(side, side, |_, _| [0, 0, 255]).unwrap();
    let (small, fits, large) = (paint(100), paint(300), paint(1600));
    let long = "Eine lange Akte. ".repeat(6000);
    let korean = "긴 기록이다. ".repeat(3000);
    let many = (0..33).map(noul).collect();
    for (questions, expected) in [
        (vec![noul(1)], JEV),
        ((0..32).map(noul).collect(), JEV),
        (many, GEMINI_DECISION),
        (vec![question(1, &long, Primitive::Noul)], GEMINI_DECISION),
        (vec![question(1, &korean, Primitive::Noul)], GEMINI_DECISION),
        (vec![shown("png", fits.bytes())], JEV),
        (vec![shown("png", small.bytes())], GEMINI_DECISION),
        (vec![shown("png", large.bytes())], GEMINI_DECISION),
        (vec![shown("webp", b"RIFF....WEBP")], GEMINI_DECISION),
        (vec![shown("gif", b"GIF89a")], GEMINI_DECISION),
    ] {
        let (server, usual) = (server(), Usual::new());
        let judge = judge(&server, &usual);
        let response = judge.send(&questions, &Cancel::default()).await;
        assert_eq!(response.answers.as_ref().unwrap().len(), questions.len());
        assert_eq!(model(&response), Some(expected));
        assert_eq!(usual.count(), 0);
        let sent = server.requests();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].path, "/v1/systemone");
        assert_eq!(sent[0].body["model"], expected);
        let headers = &sent[0].headers;
        assert_eq!(headers["authorization"], format!("Bearer {KEY}"));
        assert!(!headers.contains_key("typesafe-danger-zone-images"));
        assert!(headers["user-agent"].starts_with("psyche/0"));
        assert_eq!(headers["user-agent"], headers["x-stencil-client"]);
    }
    // Neither model reads these, so they never leave.
    for kind in ["avif", "png+x"] {
        let (server, usual) = (server(), Usual::with(true, Ok(0.5)));
        let questions = [shown(kind, b"data")];
        let judge = judge(&server, &usual);
        judge.send(&questions, &Cancel::default()).await;
        assert_eq!((server.requests().len(), usual.count()), (0, 1), "{kind}");
    }
}

#[tokio::test]
async fn any_failure_ends_with_the_usual_judge_and_a_pause() {
    let usage = json!({"input_tokens":40,"output_tokens":1});
    let wrong = json!({"model":"other","answers":{"q0":{"type":"noul","noul":0.9}},"usage":usage});
    let flat = json!({"error":"insufficient_credits","message":"empty"});
    let denied = r#"{"error":{"type":"authentication_error"}}"#.to_owned();
    for (status, body) in [
        (401, denied),
        (402, flat.to_string()),
        (403, "error code: 1010".into()),
        (429, "{}".into()),
        (503, "{}".into()),
        (200, wrong.to_string()),
        (200, "prose".into()),
    ] {
        let server = MockGateway::answering(move |_| match status {
            429 => Reply::Limited(30),
            503 => Reply::Busy(30),
            _ => Reply::Status(status, body.clone()),
        });
        let usual = Usual::new();
        let judge = judge(&server, &usual);
        for round in 1..=4 {
            let response = judge.send(&[noul(9)], &Cancel::default()).await;
            assert_eq!(yes(&response), 0.25);
            assert_eq!(model(&response), Some("Clef"));
            assert_eq!(usual.count(), round);
        }
        // One try, and then the service is left alone.
        assert_eq!(server.requests().len(), 1);
        let asked = &usual.asked.lock().unwrap()[0][0];
        assert_eq!(asked.scope.model_path, "Clef");
        assert_eq!(asked.scope.deadline, At(u64::MAX));
    }
}

#[tokio::test]
async fn an_answer_says_whether_the_service_or_a_stand_in_gave_it() {
    let send = async |server: &MockGateway, usual: &Arc<Usual>| {
        let judge = judge(server, usual);
        let response = judge.send(&[noul(1)], &Cancel::default()).await;
        (yes(&response), response.provenance)
    };
    let up = server();
    assert_eq!(
        send(&up, &Usual::new()).await,
        (0.75, Provenance::Dedicated)
    );
    let down = MockGateway::answering(|_| Reply::Limited(30));
    assert_eq!(
        send(&down, &Usual::new()).await,
        (0.25, Provenance::StandIn)
    );
    // Another dedicated judge behind the pass keeps its own word.
    let mut clef = Arc::into_inner(Usual::new()).unwrap();
    clef.provenance = Provenance::Dedicated;
    assert_eq!(
        send(&down, &Arc::new(clef)).await,
        (0.25, Provenance::Dedicated)
    );
}

#[tokio::test]
async fn a_paid_failure_stays_on_the_bill_and_an_outage_never_reaches_the_session() {
    let body = json!({"model":JEV,"answers":{},"usage":{"input_tokens":40,"output_tokens":1,"cost":0.00001}});
    let server = MockGateway::answering(move |_| Reply::Status(200, body.to_string()));
    let usual = Usual::with(false, Err(ProviderError::GatewayOutage));
    let judge = judge(&server, &usual);
    // A screen names the model that is asked first, not the chain.
    assert_eq!(judge.model(), JEV);
    let response = judge.send(&[noul(1)], &Cancel::default()).await;
    assert_eq!(response.answers, Err(ProviderError::Transient));
    let bill = response.usage.unwrap();
    assert_eq!((bill.tokens.input, bill.tokens.output), (Some(45), Some(2)));
    assert_eq!(bill.cost_micros, Some(12));
}

#[tokio::test]
async fn a_passing_fault_is_tried_again_and_another_request_is_not_punished() {
    let mut count = 0;
    let server = MockGateway::answering(move |request| {
        count += 1;
        match count {
            1 => Reply::Status(500, "{}".into()),
            2 => Reply::Gone,
            4 => Reply::Status(422, "{}".into()),
            _ => answer(request),
        }
    });
    let usual = Usual::new();
    let judge = judge(&server, &usual);
    let response = judge.send(&[noul(1)], &Cancel::default()).await;
    assert_eq!((yes(&response), server.requests().len()), (0.75, 3));
    // Two sends may have been charged, and nobody knows how much.
    assert_eq!(response.usage.unwrap().tokens.input, None);
    let other = |prompt| [question(1, prompt, Primitive::Noul)];
    let refused = judge.send(&other("And so?"), &Cancel::default()).await;
    assert_eq!((yes(&refused), server.requests().len()), (0.25, 4));
    let next = judge.send(&other("Or so?"), &Cancel::default()).await;
    assert_eq!((yes(&next), server.requests().len()), (0.75, 5));
}

#[tokio::test]
async fn silence_leaves_the_usual_judge_its_time() {
    let server = MockGateway::answering(|_| Reply::Hold(vec![]));
    let usual = Usual::new();
    let judge = judge(&server, &usual);
    let mut asked = noul(1);
    let now = std::time::SystemTime::now();
    let now = now.duration_since(std::time::UNIX_EPOCH).unwrap();
    asked.scope.deadline = At(now.as_millis() as u64 + 2400);
    let started = std::time::Instant::now();
    let response = judge.send(&[asked], &Cancel::default()).await;
    assert_eq!(yes(&response), 0.25);
    assert!(started.elapsed() < Duration::from_millis(2300));
    // It was silent for long enough to be left alone.
    judge.send(&[noul(1)], &Cancel::default()).await;
    assert_eq!((server.requests().len(), usual.count()), (1, 2));
}

#[tokio::test]
async fn nobody_is_asked_after_a_withdrawal_or_a_cancellation() {
    let server = MockGateway::answering(|_| Reply::Limited(30));
    let usual = Usual::new();
    let withdrawn: &SourceCheck<'_> = &|| Box::pin(async { false });
    let questions = [noul(1)];
    let cancel = Cancel::default();
    let judged = judge(&server, &usual);
    let response = judged.send_while(&questions, withdrawn, &cancel).await;
    assert_eq!(response.answers, Err(ProviderError::Transient));
    assert_eq!((server.requests().len(), usual.count()), (1, 0));

    let server = MockGateway::answering(|_| Reply::Hold(vec![]));
    let judged = judge(&server, &usual);
    let (response, ()) = tokio::join!(judged.send(&questions, &cancel), async {
        while server.requests().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        cancel.cancel();
    });
    assert_eq!(response.answers, Err(ProviderError::Transient));
    assert_eq!(usual.count(), 0);
}

#[tokio::test]
async fn a_box_that_only_the_service_finds_costs_no_other_answer() {
    let server = MockGateway::answering(|_| Reply::Limited(30));
    let usual = Usual::new();
    let judge = judge(&server, &usual);
    assert!(judge.supports_box());
    let mut mixed = [shown("webp", b"RIFF"), noul(2)];
    mixed[0].id = 1;
    let response = judge.send(&mixed, &Cancel::default()).await;
    let answers = response.answers.unwrap();
    assert_eq!(answers.len(), 2);
    assert!(answers.contains(&(1, Judgment::Refused)));
    assert!(answers.contains(&(2, Judgment::Noul { yes: 0.25 })));
    let alone = judge.send(&mixed[..1], &Cancel::default()).await;
    assert_eq!(alone.answers, Err(ProviderError::Unsupported));
}

#[derive(Default)]
struct Purse {
    closed: bool,
    settled: Mutex<Vec<(Charge, Completion)>>,
}
struct Slot(Arc<Purse>);
impl Allowance for Purse {
    fn admit(self: Arc<Self>, _: Task) -> Result<Box<dyn Settle>, Deferred> {
        if self.closed {
            return Err(Deferred::Calls);
        }
        Ok(Box::new(Slot(self)))
    }
}
impl Settle for Slot {
    fn settle(self: Box<Self>, charge: Charge, completion: Completion) {
        self.0.settled.lock().unwrap().push((charge, completion));
    }
}

#[tokio::test]
async fn every_send_to_the_service_is_metered_and_reported_once() {
    let mut first = true;
    let server = MockGateway::answering(move |request| {
        if std::mem::take(&mut first) {
            return Reply::Status(400, "{}".into());
        }
        answer(request)
    });
    let (usual, purse) = (Usual::new(), Arc::new(Purse::default()));
    let book: Arc<Mutex<Vec<LaneReceipt>>> = Arc::default();
    let sink = book.clone();
    let judge = judge(&server, &usual).metered(purse.clone()).reporting(
        "pass",
        Arc::new(Still),
        Arc::new(move |receipt| sink.lock().unwrap().push(receipt)),
    );
    for _ in 0..2 {
        judge.send(&[noul(1)], &Cancel::default()).await;
    }
    let settled = purse.settled.lock().unwrap().clone();
    assert_eq!(settled.len(), 2);
    // A refusal cost nothing, and only the usual judge reports its own work.
    assert_eq!((settled[0].0.tokens, settled[0].0.incomplete), (0, false));
    assert_eq!(settled[0].1, Completion::Failed);
    assert_eq!(
        (settled[1].0.tokens, settled[1].1),
        (41, Completion::Completed)
    );
    {
        let book = book.lock().unwrap();
        assert_eq!(book.len(), 2);
        assert_eq!(book[1].resolved_model.as_deref(), Some(JEV));
    }

    // A closed budget sends nothing there. The usual judge has its own.
    let closed = Arc::new(Purse {
        closed: true,
        ..Purse::default()
    });
    let judge = cloud(&server).judge(usual.clone()).unwrap().metered(closed);
    assert_eq!(yes(&judge.send(&[noul(1)], &Cancel::default()).await), 0.25);
    assert_eq!(server.requests().len(), 2);
}

#[tokio::test]
async fn a_known_question_is_not_sent_again_even_while_the_service_rests() {
    let mut count = 0;
    let server = MockGateway::answering(move |request| {
        count += 1;
        if count == 1 {
            answer(request)
        } else {
            Reply::Limited(30)
        }
    });
    let (usual, pass) = (Usual::new(), cloud(&server));
    let judge = pass.judge(usual.clone()).unwrap();
    let cancel = Cancel::default();
    judge.send(&[noul(1)], &cancel).await;
    let other = question(2, "Is it otherwise?", Primitive::Noul);
    assert_eq!(
        yes(&judge.send(std::slice::from_ref(&other), &cancel).await),
        0.25
    );
    // Another session of the same pass knows both the answer and the pause.
    let later = pass.judge(usual.clone()).unwrap();
    let known = later.send(&[noul(8)], &cancel).await;
    assert_eq!(known.answers, Ok(vec![(8, Judgment::Noul { yes: 0.75 })]));
    let bill = known.usage.unwrap();
    assert_eq!((bill.tokens.input, bill.cost_micros), (Some(0), Some(0)));
    later.send(&[other], &cancel).await;
    assert_eq!((server.requests().len(), usual.count()), (2, 2));
    // Someone else's question is not known.
    let mut theirs = noul(1);
    theirs.scope.owner = Owner::new("product", "another", "agent").unwrap();
    assert_eq!(yes(&later.send(&[theirs], &cancel).await), 0.25);
}

#[tokio::test]
async fn independent_questions_travel_together_and_keep_their_order() {
    let yes = |prompt: &str| if prompt.contains("odd") { 0.9 } else { 0.1 };
    let server = MockGateway::answering(move |request| {
        let questions = request.body["questions"].as_object().unwrap();
        let answers: serde_json::Map<_, _> = (questions.iter())
            .map(|(name, q)| {
                let noul = yes(q["instructions"].as_str().unwrap());
                (name.clone(), json!({"type":"noul","noul":noul}))
            })
            .collect();
        let usage = json!({"input_tokens":4,"output_tokens":1});
        Reply::Status(
            200,
            json!({"model":JEV,"answers":answers,"usage":usage}).to_string(),
        )
    });
    let (usual, owner) = (Usual::new(), Owner::new("p", "q", "r").unwrap());
    let judge = judge(&server, &usual);
    let asked: Vec<_> = (0..40)
        .map(|n| {
            let kind = if n % 2 == 1 { "odd" } else { "even" };
            (format!("{n} is {kind}"), vec![], Primitive::Noul)
        })
        .collect();
    let standing: &SourceCheck<'_> = &|| Box::pin(async { true });
    let (within, cancel) = (Duration::from_secs(20), Cancel::default());
    let ask = |judge: FailoverJudge, standing| {
        let (owner, asked, cancel) = (&owner, &asked, &cancel);
        async move {
            let reader = (owner, "x");
            let answers = judge
                .batch_judge(reader, asked, within, standing, cancel)
                .await?
                .into_iter();
            let owned = answers.map(|(answer, model)| (answer, model.to_owned()));
            Some(owned.collect::<Vec<_>>())
        }
    };
    let answers = ask(judge, standing).await.unwrap();
    assert_eq!(answers.len(), 40);
    for (n, (answer, model)) in answers.iter().enumerate() {
        assert_eq!(model, JEV);
        let expected = if n % 2 == 1 { 0.9 } else { 0.1 };
        assert_eq!(*answer, Judgment::Noul { yes: expected });
    }
    let sizes: Vec<_> = (server.requests().iter())
        .map(|r| r.body["questions"].as_object().unwrap().len())
        .collect();
    assert_eq!(sizes, [32, 8]);
    // A withdrawn passage stays here, and nobody else is asked in its place.
    let gone: &SourceCheck<'_> = &|| Box::pin(async { false });
    let fresh = cloud(&server).judge(usual.clone()).unwrap();
    assert_eq!(ask(fresh, gone).await, None);
    let down = MockGateway::answering(|_| Reply::Limited(30));
    let fresh = cloud(&down).judge(usual.clone()).unwrap();
    assert_eq!(ask(fresh, standing).await, None);
    assert_eq!((server.requests().len(), usual.count()), (2, 0));
}

#[tokio::test]
async fn a_send_that_nobody_is_billed_for_leaves_the_budget_alone() {
    let mut count = 0;
    let server = MockGateway::answering(move |request| {
        let Reply::Headed(status, mut headers, body) = answer(request) else {
            panic!("another kind of reply")
        };
        count += 1;
        let to = if count == 3 { "credits" } else { "exempt" };
        headers.push(("stencil-billed-to".into(), to.into()));
        Reply::Headed(status, headers, body)
    });
    let (usual, purse) = (Usual::new(), Arc::new(Purse::default()));
    let judge = judge(&server, &usual).metered(purse.clone());
    let mut settled = vec![];
    for n in 0..5 {
        let asked = question(n, &format!("Is it {n}?"), Primitive::Noul);
        judge.send(&[asked], &Cancel::default()).await;
        settled.push(purse.settled.lock().unwrap().len());
    }
    // The first send cannot know yet. The third says that it was billed.
    assert_eq!(settled, [1, 1, 1, 2, 2]);
    for (charge, completion) in purse.settled.lock().unwrap().iter() {
        assert_eq!((charge.tokens, charge.cost_micros), (0, Some(0)));
        assert_eq!(
            (charge.incomplete, *completion),
            (false, Completion::Completed)
        );
    }
}

/// Every reply that can go wrong, in an order that a failure repeats.
#[tokio::test]
async fn no_reply_of_the_service_stops_a_session() {
    const STATUSES: [u16; 14] = [
        200, 204, 302, 400, 401, 402, 403, 404, 408, 422, 429, 500, 503, 529,
    ];
    let long = "x".repeat(4000);
    let bodies = [
        "",
        "{",
        "null",
        "[]",
        "<html>",
        "\u{0}",
        r#"{"model":"jev-1.16.0","answers":{"q0":{"type":"noul","noul":7}}}"#,
        r#"{"model":"whiskers-1.0.0","answers":{"line":{"scores":[0.1,null]}}}"#,
        r#"{"error":{"type":"rate_limit_error"}}"#,
        r#"{"error":"insufficient_credits"}"#,
        long.as_str(),
    ];
    let waits = ["0", "-1", "NaN", "soon", "999999999999999999999", ""];
    let mut dice = 0x51_7c_c1_b7_u64;
    let mut roll = |sides: usize| {
        dice = dice.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        (dice >> 33) as usize % sides
    };
    for round in 0..60 {
        let status = STATUSES[roll(STATUSES.len())];
        let body = bodies[roll(bodies.len())].to_owned();
        let headers = vec![
            // A named wait also spares this test the pauses between tries.
            ("retry-after".into(), waits[roll(waits.len())].into()),
            ("x-ratelimit-reset-ms".into(), "1".into()),
        ];
        let seen = format!("{round}: {status} {headers:?} {body}");
        let server =
            MockGateway::answering(move |_| Reply::Headed(status, headers.clone(), body.clone()));
        let outage = Usual::with(false, Err(ProviderError::GatewayOutage));
        let (usual, pass, cancel) = (Usual::new(), cloud(&server), Cancel::default());
        let answered = pass.judge(usual.clone()).unwrap();
        let answered = answered.send(&[noul(1)], &cancel).await;
        assert_eq!(yes(&answered), 0.25, "{seen}");
        let down = pass.judge(outage).unwrap().send(&[noul(1)], &cancel).await;
        assert_eq!(down.answers, Err(ProviderError::Transient), "{seen}");
        let spotlight = pass.spotlight(Arc::new(Still), Arc::new(|_| {})).unwrap();
        let scores = spotlight.score(&log(&["a", "b"]), &cancel).await;
        assert_eq!(scores, None, "{seen}");
    }
}

/// Admits a number of sends and refuses the rest.
struct Few(Mutex<u32>);
struct Done;
impl Settle for Done {
    fn settle(self: Box<Self>, _: Charge, _: Completion) {}
}
impl Allowance for Few {
    fn admit(self: Arc<Self>, _: Task) -> Result<Box<dyn Settle>, Deferred> {
        let mut left = self.0.lock().unwrap();
        *left = left.checked_sub(1).ok_or(Deferred::Calls)?;
        Ok(Box::new(Done))
    }
}

#[tokio::test]
async fn retries_and_the_usual_judge_stay_within_the_calls_that_are_left() {
    for (calls, pass, clef) in [(1, 1, 0), (3, 3, 0), (4, 3, 1)] {
        let down = |_: &_| Reply::Status(503, "{}".into());
        let (server, usual) = (MockGateway::answering(down), MockGateway::answering(down));
        let few: Arc<dyn Allowance> = Arc::new(Few(Mutex::new(calls)));
        let own = JudgmentGateway::new(
            &format!("{}/v1/systemone", usual.base_url()),
            DecisionProtocol::SystemOne,
            "Clef",
            None,
            NonZeroUsize::new(16).unwrap(),
            false,
        );
        let own = Arc::new(own.unwrap().metered(few.clone()));
        let judge = cloud(&server).judge(own).unwrap().metered(few);
        let answers = judge.send(&[noul(1)], &Cancel::default()).await.answers;
        assert!(answers.is_err());
        let sent = (server.requests().len(), usual.requests().len());
        assert_eq!(sent, (pass, clef), "{calls}");
    }
}

fn log(items: &[&str]) -> RelevanceRequest {
    RelevanceRequest {
        focus: Focus {
            task: "Fix the build".into(),
            commands: vec!["cargo build".into()],
            said: "It still fails.".into(),
            intent: "Find the first error".into(),
        },
        source: "cargo build".into(),
        items: items.iter().map(|item| (*item).to_owned()).collect(),
        probe: "Is this line needed to fix it? \n".into(),
    }
}

#[tokio::test]
async fn spotlight_scores_every_line_of_one_request() {
    let server = server();
    let book: Arc<Mutex<Vec<LaneReceipt>>> = Arc::default();
    let sink = book.clone();
    let receipts = Arc::new(move |receipt| sink.lock().unwrap().push(receipt));
    let spotlight = cloud(&server).spotlight(Arc::new(Still), receipts).unwrap();
    assert_eq!(spotlight.name(), WHISKERS);
    let lines = log(&["Compiling a", "error[E0308]", "Compiling b"]);
    let cancel = Cancel::default();
    let scores = spotlight.score(&lines, &cancel).await;
    assert_eq!(scores, Some(vec![0.1, 1.0, 0.1]));
    let sent = &server.requests()[0];
    assert_eq!(sent.path, "/v1/spotlight");
    assert_eq!(
        sent.body,
        json!({
            "model":"whiskers-1.0.0",
            "state":{"task":"Fix the build","commands":["cargo build"],
                "said":"It still fails.","intent":"Find the first error"},
            "source":"cargo build","items":["Compiling a","error[E0308]","Compiling b"],
            "questions":{"line":{"probe":"Is this line needed to fix it?"}},"thinking":"med",
        })
    );
    {
        let book = book.lock().unwrap();
        assert_eq!((book.len(), book[0].outcome), (1, Outcome::Completed));
        assert_eq!(
            (book[0].input_tokens, book[0].output_tokens),
            (Some(31), Some(0))
        );
    }
    // Neither of these is worth a request.
    assert_eq!(spotlight.score(&log(&[]), &cancel).await, Some(vec![]));
    let huge = "x".repeat(1 << 20);
    assert_eq!(spotlight.score(&log(&[&huge]), &cancel).await, None);
    cancel.cancel();
    assert_eq!(spotlight.score(&lines, &cancel).await, None);
    assert_eq!(server.requests().len(), 1);
}

#[tokio::test]
async fn spotlight_learns_nothing_from_a_failure_and_rests() {
    let scores = |scores: serde_json::Value| {
        let model = "whiskers-1.0.0";
        json!({"model":model,"answers":{"line":{"scores":scores}},"usage":{"input_tokens":1}})
            .to_string()
    };
    for (status, body, sends) in [
        (402, "{}".to_owned(), 1),
        (403, "error code: 1010".into(), 1),
        (429, "{}".into(), 1),
        (503, "{}".into(), 1),
        (200, scores(json!([0.5])), 1),
        (200, scores(json!([0.5, 1.5])), 1),
        // Only this request was wrong.
        (422, "{}".into(), 2),
    ] {
        let server = MockGateway::answering(move |_| Reply::Status(status, body.clone()));
        let spotlight = cloud(&server)
            .spotlight(Arc::new(Still), Arc::new(|_| {}))
            .unwrap();
        for _ in 0..2 {
            let learned = spotlight.score(&log(&["a", "b"]), &Cancel::default()).await;
            assert_eq!(learned, None, "{status}");
        }
        assert_eq!(server.requests().len(), sends, "{status}");
    }
}

#[tokio::test]
async fn spotlight_can_have_an_address_of_its_own() {
    let (server, other) = (server(), MockGateway::start(vec![]));
    let own = format!("{}/spotlight", server.base_url());
    let cloud = cloud(&other).spotlight_at(&own).unwrap();
    let spotlight = cloud.spotlight(Arc::new(Still), Arc::new(|_| {})).unwrap();
    assert!(
        spotlight
            .score(&log(&["a"]), &Cancel::default())
            .await
            .is_some()
    );
    assert!(other.requests().is_empty());
}

fn prompt(model: &str, text: &str, max_output: u32) -> Prompt {
    let lane = Lane("chat".into());
    Prompt {
        model: model.into(),
        effort: String::new(),
        thinking: None,
        max_output,
        affinity: Affinity::Lane(lane.clone()),
        lane,
        tools: vec![],
        instructions: Default::default(),
        messages: vec![ConversationItem {
            role: Role::User,
            blocks: vec![Block::Text(text.into())],
        }],
        shape: None,
    }
}

#[tokio::test]
async fn the_three_writing_models_answer_a_client_that_names_itself() {
    let server = server();
    let gateway = cloud(&server)
        .chat("same".into(), Arc::new(Still), |_| {})
        .unwrap();
    for model in CHAT_MODELS {
        let wire = gateway.wire(&prompt(model, "Hi.", 256)).unwrap();
        let cancel = Cancel::default();
        let mut stream = gateway.send(&wire, &cancel).await.unwrap();
        let pieces = psys_model::collect(stream.as_mut(), &cancel, |_| Ok(()))
            .await
            .unwrap();
        assert!(!pieces.is_empty());
    }
    let sent = server.requests();
    let models: Vec<_> = sent.iter().map(|r| r.body["model"].clone()).collect();
    assert_eq!(models, CHAT_MODELS);
    for request in sent {
        assert_eq!(request.path, "/v1/chat/completions");
        assert!(request.headers["user-agent"].starts_with("psyche/"));
        assert_eq!(request.headers["authorization"], format!("Bearer {KEY}"));
    }
}

/// Every part once against the real service. It prints what each send used and
/// never the key.
#[tokio::test]
#[ignore = "sends six requests to Stencil Cloud with the key in STENCIL_API_KEY"]
async fn the_real_pass_answers_with_every_part_and_reports_its_use() {
    let real = Cloud::from_env().unwrap().expect("STENCIL_API_KEY");
    let cancel = Cancel::default();
    let book: Arc<Mutex<Vec<LaneReceipt>>> = Arc::default();
    let sink = book.clone();
    let receipts = Arc::new(move |receipt| sink.lock().unwrap().push(receipt));

    // More questions than Jev takes at once go to Gemini Decision.
    let usual = Usual::new();
    let judge = real.judge(usual.clone()).unwrap();
    let judge = judge.reporting("pass", Arc::new(Still), receipts.clone());
    let ask = |id| match id % 2 {
        0 => question(id, "Is seven a prime number?", Primitive::Noul),
        _ => question(id, "Is eight a prime number?", Primitive::Noul),
    };
    for (count, expected) in [(2, JEV), (33, GEMINI_DECISION)] {
        let asked: Vec<_> = (0..count).map(ask).collect();
        let response = judge.send(&asked, &cancel).await;
        assert_eq!(model(&response), Some(expected));
        let answers = response.answers.unwrap();
        assert_eq!(answers.len(), asked.len());
        for (id, answer) in answers {
            let Judgment::Noul { yes } = answer else {
                panic!("{answer:?}")
            };
            assert_eq!(yes > 0.5, id % 2 == 0, "{expected} {id}: {yes}");
        }
    }
    assert_eq!(usual.count(), 0, "the usual judge had to answer");

    let spotlight = real.spotlight(Arc::new(Still), receipts).unwrap();
    let lines = log(&[
        "Compiling a",
        "error[E0308]: mismatched types",
        "Compiling b",
    ]);
    let scores = spotlight.score(&lines, &cancel).await.unwrap();
    assert!(scores[1] > scores[0] && scores[1] > scores[2], "{scores:?}");
    for receipt in book.lock().unwrap().iter() {
        assert_eq!(receipt.outcome, Outcome::Completed);
        assert!(receipt.input_tokens.is_some_and(|tokens| tokens > 0));
        println!(
            "{} input {:?} output {:?} cost {:?}",
            receipt.requested_model, receipt.input_tokens, receipt.output_tokens, receipt.cost_usd
        );
    }

    let chat = real.chat("smoke".into(), Arc::new(Still), |_| {}).unwrap();
    for name in CHAT_MODELS {
        let wire = chat.wire(&prompt(name, "Reply with the word ready.", 2048));
        let wire = wire.unwrap();
        let mut stream = chat.send(&wire, &cancel).await.unwrap();
        let pieces = psys_model::collect(stream.as_mut(), &cancel, |_| Ok(()));
        let pieces = pieces.await.unwrap();
        let text = pieces.iter().filter_map(|piece| match piece {
            Piece::Text(text) => Some(text.as_str()),
            _ => None,
        });
        let text = text.collect::<String>();
        assert!(text.to_lowercase().contains("ready"), "{name}: {text}");
        let used = pieces.iter().rev().find_map(|piece| match piece {
            Piece::Usage(usage) => Some(usage),
            _ => None,
        });
        let used = used.expect(name);
        assert!(used.output.is_some_and(|tokens| tokens > 0), "{name}");
        println!("{name} input {:?} output {:?}", used.input, used.output);
    }
}
