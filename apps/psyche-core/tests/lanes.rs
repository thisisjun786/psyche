// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Embedding, reranking, decision and image requests against a local server
//! that speaks each provider's published form. Nothing here reaches a provider.
use psyche_cognition::mind::ports::{Judge, RankJudge};
use psyche_mock_gateway::{Embed as Row, MockGateway, Reply, Request, lanes as mock};
use psyche_model::{
    Clock,
    capability::{Registration, Registry, standard},
    judgment::{DecisionProtocol, JudgmentGateway},
    lanes::{
        EmbedProtocol, FileJobs, ImageGateway, ImageProtocol, RemoteEmbed, RemoteRerank,
        RerankProtocol, Route, Settings,
    },
};
use psyche_outlets::{
    At, Cancel, Embed, Owner, Rerank, Use,
    budget::{Allowance, Charge, Completion, Deferred, Settle, Task},
    capability::{
        Capability, Failure, Lane, Reason, Record, RouteKey, Seen, Subject, Tried, Verdict,
    },
    image::{Frame, ImageError, ImageRequest, Images, Jobs, Mask, Picture, Polarity, Ticket},
    judgment::{
        Judgment, JudgmentProvider, JudgmentQuestion, JudgmentScope, Primitive, ProviderError,
    },
    receipt::{LaneReceipt, Outcome, Receipts},
};
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

const KEY: &str = "sk-lane-secret-0001";
const HIDDEN: &str = "tulip-protocol";
const RED: [u8; 3] = [255, 0, 0];
const GREEN: [u8; 3] = [0, 200, 0];
const BLUE: [u8; 3] = [0, 0, 255];

struct Still;
impl Clock for Still {
    fn now(&self) -> At {
        At(7)
    }
}

#[derive(Clone, Default)]
struct Book(Arc<Mutex<Vec<LaneReceipt>>>);
impl Book {
    fn sink(&self) -> Receipts {
        let book = self.0.clone();
        Arc::new(move |receipt| book.lock().unwrap().push(receipt))
    }
    fn all(&self) -> Vec<LaneReceipt> {
        self.0.lock().unwrap().clone()
    }
    fn outcomes(&self) -> Vec<Outcome> {
        self.all().iter().map(|receipt| receipt.outcome).collect()
    }
    fn last(&self) -> LaneReceipt {
        self.all().pop().unwrap()
    }
}

#[derive(Default)]
struct Purse {
    closed: bool,
    settled: Mutex<Vec<(Charge, Completion)>>,
}
struct Slot(Arc<Purse>);
impl Allowance for Purse {
    fn reserve_judgments(&self) {}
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

fn root(server: &MockGateway) -> String {
    server.base_url().trim_end_matches("/v1").to_owned()
}

fn open(url: String, model: &str, book: &Book) -> Route {
    Route::open(
        &Settings {
            url,
            key: Some(KEY.into()),
            account: "work".into(),
            model: model.into(),
        },
        psyche_runtime::host::screen(vec![HIDDEN.into()]),
        Arc::new(Still),
        book.sink(),
    )
    .unwrap()
}

/// What a probe would have stored for this route.
fn record(route: RouteKey, options: Vec<Capability>) -> Arc<Record> {
    let seen = Seen {
        route,
        metadata: None,
    };
    let base = seen.route.lane.base();
    let tried = |option| Tried {
        option,
        verdict: Verdict::Verified,
    };
    Arc::new(Record {
        name: "main".into(),
        probed: seen.clone(),
        current: seen,
        runs: 1,
        options: base.into_iter().chain(options).map(tried).collect(),
    })
}

fn embed(route: Route, protocol: EmbedProtocol, dims: usize) -> RemoteEmbed {
    let key = RemoteEmbed::new(route.clone(), protocol, dims)
        .route_key()
        .unwrap();
    let options = vec![
        Capability::EmbedStored,
        Capability::EmbedAsked,
        Capability::Dimensions(dims),
    ];
    RemoteEmbed::new(route.verified(record(key, options)), protocol, dims)
}

fn rerank(route: Route, protocol: RerankProtocol) -> RemoteRerank {
    let key = RemoteRerank::new(route.clone(), protocol)
        .route_key()
        .unwrap();
    let options = vec![Capability::Top(1)];
    RemoteRerank::new(route.verified(record(key, options)), protocol)
}

fn lines(lines: &[&str]) -> Vec<String> {
    lines.iter().map(ToString::to_string).collect()
}

fn direction(text: &str) -> Vec<f32> {
    if text.contains("cat") {
        vec![3.0, 4.0]
    } else {
        vec![0.0, 2.0]
    }
}

fn close(a: &[f32], b: &[f32]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-6)
}

#[tokio::test]
async fn each_embedding_provider_is_told_the_purpose_in_its_own_words() {
    use EmbedProtocol::*;
    let cases = [
        (OpenAi, "text-embedding-3-small", Value::Null, Value::Null),
        (
            Cohere,
            "embed-v4.0",
            json!("search_document"),
            json!("search_query"),
        ),
        (Voyage, "voyage-4", json!("document"), json!("query")),
        (
            Jina,
            "jina-embeddings-v5-text-small",
            json!("retrieval.passage"),
            json!("retrieval.query"),
        ),
        (
            Gemini,
            "gemini-embedding-001",
            json!("RETRIEVAL_DOCUMENT"),
            json!("RETRIEVAL_QUERY"),
        ),
        (Gemini, "gemini-embedding-2", Value::Null, Value::Null),
    ];
    for (protocol, model, stored, asked) in cases {
        let server = MockGateway::answering(|request| mock::vectors(request, direction));
        server.embeddings_asked(|_, text| Row::Vector(direction(text)));
        server.embedding_usage(json!({"prompt_tokens":6,"total_tokens":6}));
        let book = Book::default();
        let embed = embed(open(root(&server), model, &book), protocol, 2);
        let texts = lines(&["the cat", "the rate"]);
        for (purpose, word) in [(Use::Stored, stored), (Use::Asked, asked)] {
            let vectors = embed
                .embed(&texts, purpose, &Cancel::default())
                .await
                .unwrap();
            assert!(close(&vectors[0], &[0.6, 0.8]) && close(&vectors[1], &[0.0, 1.0]));
            let mut sent = server.embedding_requests();
            sent.extend(server.requests());
            let sent = sent.pop().unwrap();
            let body = &sent.body;
            let (field, size, text) = match protocol {
                OpenAi => ("input_type", "dimensions", &body["input"][0]),
                Cohere => ("input_type", "output_dimension", &body["texts"][0]),
                Voyage => ("input_type", "output_dimension", &body["input"][0]),
                Jina => ("task", "dimensions", &body["input"][0]),
                Gemini => (
                    "taskType",
                    "outputDimensionality",
                    &body["requests"][0]["content"]["parts"][0]["text"],
                ),
            };
            let place = if protocol == Gemini {
                &body["requests"][0]
            } else {
                body
            };
            assert_eq!(place[field], word, "{model}");
            assert_eq!(place[size], 2, "{model}");
            // Only the newest Gemini model reads the purpose as text.
            let expected = match (model, purpose) {
                ("gemini-embedding-2", Use::Stored) => "title: none | text: the cat",
                ("gemini-embedding-2", Use::Asked) => "task: search result | query: the cat",
                _ => "the cat",
            };
            assert_eq!(text, expected);
            let header = if protocol == Gemini {
                (sent.headers.get("x-goog-api-key").cloned(), KEY.to_owned())
            } else {
                (
                    sent.headers.get("authorization").cloned(),
                    format!("Bearer {KEY}"),
                )
            };
            assert_eq!(header.0.as_ref(), Some(&header.1));
            assert!(!sent.path.contains(KEY));
        }
        // A silent cut would store half a text as if it were whole.
        let sent = server
            .embedding_requests()
            .into_iter()
            .chain(server.requests());
        for request in sent {
            match protocol {
                Cohere => assert_eq!(request.body["truncate"], "NONE"),
                Voyage => assert_eq!(request.body["truncation"], false),
                Jina => assert_eq!(request.body["truncate"], false),
                OpenAi | Gemini => {}
            }
        }
        assert_eq!(book.outcomes(), [Outcome::Completed; 2]);
        let receipt = book.last();
        assert_eq!(
            (receipt.lane, receipt.requested_model.as_str()),
            (Lane::Embed, model)
        );
        assert_eq!(receipt.account, "work");
        let counted = (protocol != Gemini).then_some(6);
        assert_eq!(receipt.input_tokens, counted, "{model}");
    }
}

#[tokio::test]
async fn vectors_of_another_model_or_size_never_come_through() {
    let good = json!([{"index":1,"embedding":[0.0,1.0]},{"index":0,"embedding":[1.0,0.0]}]);
    let usage = json!({"prompt_tokens":4,"total_tokens":4});
    let cases = [
        (json!({"model":"m-1","data":good,"usage":usage}), true),
        // Even a version of the same name has another space.
        (json!({"model":"m-1-0002","data":good,"usage":usage}), false),
        (json!({"model":"m-1","data":[good[0]],"usage":usage}), false),
        (
            json!({"model":"m-1","data":[good[0],good[0]],"usage":usage}),
            false,
        ),
        (
            json!({"model":"m-1","data":[good[0],{"index":0,"embedding":[1.0]}],"usage":usage}),
            false,
        ),
        (
            json!({"model":"m-1","data":[good[0],{"index":0,"embedding":[0.0,0.0]}],"usage":usage}),
            false,
        ),
        (json!({"text":"I would say 0.3"}), false),
    ];
    for (body, usable) in cases {
        let server = MockGateway::start(vec![]);
        let billed = body["usage"].is_object();
        server.embedding_reply(body.clone());
        let book = Book::default();
        let purse = Arc::new(Purse::default());
        let route = open(root(&server), "m-1", &book);
        let route = route.metered(purse.clone(), Task::Memory);
        let embed = embed(route, EmbedProtocol::OpenAi, 2);
        let answer = embed
            .embed(&lines(&["one", "two"]), Use::Stored, &Cancel::default())
            .await;
        if usable {
            // The provider may answer in any order.
            assert_eq!(answer.unwrap(), [[1.0, 0.0], [0.0, 1.0]]);
        } else {
            assert!(answer.is_err(), "{body}");
        }
        // An unusable answer was still paid for.
        let outcome = if usable {
            Outcome::Completed
        } else {
            Outcome::Failed
        };
        assert_eq!(book.outcomes(), [outcome], "{body}");
        let (charge, completion) = purse.settled.lock().unwrap()[0];
        assert_eq!(
            (charge.tokens, charge.incomplete),
            if billed { (4, false) } else { (0, true) }
        );
        assert_eq!(completion == Completion::Completed, usable);
    }
}

#[tokio::test]
async fn typed_vectors_of_two_models_refuse_to_be_compared() {
    let server = MockGateway::start(vec![]);
    server.embeddings_asked(|_, text| Row::Vector(direction(text)));
    let book = Book::default();
    let cancel = Cancel::default();
    let texts = lines(&["cat"]);
    let mut vectors = Vec::new();
    for model in ["m-1", "m-2"] {
        let embed = embed(open(root(&server), model, &book), EmbedProtocol::OpenAi, 2);
        vectors.extend(
            embed
                .embeddings(&texts, Use::Stored, &cancel)
                .await
                .unwrap(),
        );
    }
    // Another server can use the same name for another model.
    let elsewhere = MockGateway::start(vec![]);
    elsewhere.embeddings_asked(|_, text| Row::Vector(direction(text)));
    let route = open(root(&elsewhere), "m-1", &book);
    let embed = embed(route, EmbedProtocol::OpenAi, 2);
    let theirs = embed.embeddings(&texts, Use::Stored, &cancel).await;
    assert!(vectors[0].similarity(&theirs.unwrap()[0]).is_err());
    assert!(vectors[0].similarity(&vectors[0]).is_ok());
    assert!(vectors[0].similarity(&vectors[1]).is_err());
}

#[tokio::test]
async fn a_long_text_is_refused_where_the_provider_would_cut_it_silently() {
    let server = MockGateway::answering(|request| mock::vectors(request, direction));
    let book = Book::default();
    let route = open(root(&server), "gemini-embedding-001", &book);
    let embed = embed(route, EmbedProtocol::Gemini, 2);
    let texts = vec!["cat ".repeat(600)];
    let answer = embed.embed(&texts, Use::Stored, &Cancel::default()).await;
    assert!(answer.is_err());
    assert!(server.requests().is_empty() && book.all().is_empty());
}

#[tokio::test]
async fn rerankers_order_documents_and_serve_recall() {
    let documents = lines(&["bread", "Paris is the capital", "whales", "Paris"]);
    let score = |text: &str| match text {
        "Paris is the capital" => 7.5,
        "Paris" => 0.5,
        _ => -3.0,
    };
    for (protocol, field, model) in [
        (RerankProtocol::Cohere, "top_n", "rerank-v4.0-pro"),
        (RerankProtocol::Voyage, "top_k", "rerank-3"),
    ] {
        let server = MockGateway::answering(move |request| mock::ranking(request, score));
        let book = Book::default();
        let rerank = rerank(open(root(&server), model, &book), protocol);
        let cancel = Cancel::default();
        let best = rerank
            .rerank("capital of France?", &documents, Some(1), &cancel)
            .await
            .unwrap();
        assert_eq!((best.len(), best[0].index, best[0].score), (1, 1, 7.5));
        assert_eq!(server.requests()[0].body[field], 1);
        let receipt = book.last();
        match protocol {
            RerankProtocol::Cohere => {
                assert_eq!(receipt.provider_request_id.as_deref(), Some("rerank-mock"));
                assert_eq!(receipt.units[0].name, "search_units");
                // Nobody said how many tokens a search costs.
                assert_eq!(receipt.input_tokens, None);
            }
            RerankProtocol::Voyage => assert_eq!(receipt.input_tokens, Some(26)),
        }
        // Recall keeps its own order of candidates and takes only the scores.
        let judge = RankJudge(Arc::new(rerank));
        let scores = judge.score("capital?", &documents, &cancel).await.unwrap();
        assert_eq!(scores, [-3.0, 7.5, -3.0, 0.5]);
        assert_eq!(judge.candidate_limit(), 1000);
        assert_eq!(book.outcomes(), [Outcome::Completed; 2]);
    }
}

#[tokio::test]
async fn a_ranking_that_misses_or_repeats_a_document_is_refused() {
    for rows in [
        json!([{"index":0,"relevance_score":0.1}]),
        json!([{"index":0,"relevance_score":0.1},{"index":0,"relevance_score":0.2}]),
        json!([{"index":0,"relevance_score":0.1},{"index":2,"relevance_score":0.2}]),
        json!("the second document"),
    ] {
        let body = json!({"results":rows,"meta":{"billed_units":{"search_units":1}}});
        let server = MockGateway::start(vec![Reply::Status(200, body.to_string())]);
        let book = Book::default();
        let rerank = rerank(open(root(&server), "r", &book), RerankProtocol::Cohere);
        let answer = rerank
            .rerank("q", &lines(&["a", "b"]), None, &Cancel::default())
            .await;
        assert!(answer.is_err(), "{body}");
        assert_eq!(book.outcomes(), [Outcome::Failed]);
        assert_eq!(book.last().units.len(), 1);
    }
}

/// The one suite that every embedding and reranking model has to pass, whether
/// it runs here or behind an API.
async fn meets_the_contract(subject: &dyn Subject, route: RouteKey, more: Vec<Capability>) {
    let folder = tempfile::tempdir().unwrap();
    let mut options = standard(route.lane);
    options.extend(more);
    let registration = Registration {
        name: "suite".into(),
        route,
        metadata: None,
        options: options.clone(),
    };
    let registry = Registry::new(folder.path().to_owned(), |_| {});
    let record = registry
        .register(&registration, subject, &Cancel::default())
        .await
        .unwrap();
    assert_eq!(record.allow(&options), Ok(()));
}

#[tokio::test]
async fn remote_models_meet_the_shared_contract() {
    let meaning = |text: &str| {
        let money = text.contains("Interest");
        vec![f32::from(!money), f32::from(money)]
    };
    let server = MockGateway::answering(move |request| {
        if request.path.ends_with("rerank") {
            mock::ranking(
                request,
                |text| if text.contains("Paris") { 0.9 } else { 0.1 },
            )
        } else {
            mock::vectors(request, meaning)
        }
    });
    server.embeddings_asked(move |_, text| Row::Vector(meaning(text)));
    let book = Book::default();
    let route = open(root(&server), "m", &book);
    use EmbedProtocol::{Cohere, Gemini, Jina, OpenAi, Voyage};
    for protocol in [OpenAi, Cohere, Voyage, Jina, Gemini] {
        let remote = RemoteEmbed::new(route.clone(), protocol, 2);
        let key = remote.route_key().unwrap();
        meets_the_contract(&remote, key, vec![Capability::Dimensions(2)]).await;
    }
    for protocol in [RerankProtocol::Cohere, RerankProtocol::Voyage] {
        let remote = RemoteRerank::new(route.clone(), protocol);
        let key = remote.route_key().unwrap();
        meets_the_contract(&remote, key, vec![Capability::Top(1)]).await;
    }
}

#[tokio::test]
#[ignore = "requires explicitly fetched defaults in PSYCHE_EMBED_CACHE"]
async fn local_models_meet_the_shared_contract() {
    use psyche_embed::{DEFAULT_EMBED, DEFAULT_JUDGE, LocalEmbed, LocalJudge};
    use psyche_outlets::capability::{EmbedSubject, RerankSubject, RouteKind};
    let cache = std::env::var_os("PSYCHE_EMBED_CACHE").unwrap();
    let cache = Path::new(&cache);
    let key = |lane, model: &str| RouteKey {
        lane,
        route_kind: RouteKind::Local,
        api_protocol: "onnx".into(),
        provider_or_endpoint: "psyche-embed".into(),
        client_version: None,
        model_id: model.into(),
    };
    let embed = LocalEmbed::open(cache, DEFAULT_EMBED).unwrap();
    let size = vec![Capability::Dimensions(embed.dims())];
    meets_the_contract(&EmbedSubject(&embed), key(Lane::Embed, DEFAULT_EMBED), size).await;
    let judge = LocalJudge::open(cache, DEFAULT_JUDGE).unwrap();
    let top = vec![Capability::Top(1)];
    meets_the_contract(
        &RerankSubject(&judge),
        key(Lane::Rerank, DEFAULT_JUDGE),
        top,
    )
    .await;
}

fn question(id: u64, prompt: &str, primitive: Primitive) -> JudgmentQuestion {
    JudgmentQuestion {
        id,
        scope: JudgmentScope {
            owner: Owner::new("product", "person", "agent").unwrap(),
            visibility_scope: "private".into(),
            reference_timestamp: At(1),
            source_revision: 1,
            model_path: "jev-latest".into(),
            deadline: At(u64::MAX),
        },
        prompt: prompt.into(),
        primitive,
        min_confidence: 0.0,
        depends_on: None,
    }
}

fn decider(url: &str, protocol: DecisionProtocol, book: &Book) -> JudgmentGateway {
    let vision = protocol == DecisionProtocol::SystemOne;
    JudgmentGateway::new(
        url,
        protocol,
        "jev-latest",
        Some(KEY),
        8.try_into().unwrap(),
        vision,
    )
    .unwrap()
    .waiting(Duration::from_secs(20))
    .reporting("work".into(), Arc::new(Still), book.sink())
}

#[tokio::test]
async fn both_decision_protocols_give_typed_answers_from_rounded_shares() {
    for (protocol, path) in [
        (DecisionProtocol::SystemOne, "v1/systemone"),
        (DecisionProtocol::OpenAi, "v1/decisions"),
    ] {
        let server = MockGateway::answering(|request| {
            mock::decisions(request, "jev-1.16.0", |prompt, count| match prompt {
                "declined" => None,
                "grade" => Some(vec![0.17; count]),
                "pick" => Some(vec![0.33; count]),
                _ => Some(vec![0.64, 0.36]),
            })
        });
        let book = Book::default();
        let gateway = decider(&format!("{}/{path}", root(&server)), protocol, &book);
        let questions = [
            question(70, "yes?", Primitive::Noul),
            question(
                71,
                "pick",
                Primitive::Choice {
                    options: lines(&["zebra", "ant", "mole"]),
                },
            ),
            question(
                72,
                "grade",
                Primitive::Score {
                    grades: vec![-2, 0, 1, 4, 5, 9],
                },
            ),
            question(73, "declined", Primitive::Noul),
        ];
        let response = gateway.send(&questions, &Cancel::default()).await;
        assert_eq!(
            response.answers.unwrap(),
            [
                (70, Judgment::Noul { yes: 0.64 }),
                (
                    71,
                    Judgment::Choice {
                        probabilities: vec![0.33; 3]
                    }
                ),
                (
                    72,
                    Judgment::Score {
                        probabilities: vec![0.17; 6]
                    }
                ),
                (73, Judgment::Refused),
            ]
        );
        let sent = &server.requests()[0];
        // Nothing about the person, the caller's numbers or its limits leaves.
        let text = sent.body.to_string();
        for private in ["person", "private", "70", "min_confidence", KEY] {
            assert!(!text.contains(private), "{private}");
        }
        let questions = &sent.body["questions"];
        match protocol {
            DecisionProtocol::SystemOne => {
                let options: Vec<_> = questions["q1"]["criteria"]
                    .as_object()
                    .unwrap()
                    .keys()
                    .collect();
                assert_eq!(options, ["zebra", "ant", "mole"]);
                assert_eq!(
                    questions["q2"]["criteria"],
                    json!(["-2", "0", "1", "4", "5", "9"])
                );
                assert!(sent.body["state"].is_string());
            }
            DecisionProtocol::OpenAi => {
                assert_eq!(questions[0]["type"], "predicate");
                assert_eq!(questions[1]["choices"][0], json!({"value":"zebra"}));
                assert_eq!(questions[2]["levels"][5], json!({"label":"9"}));
            }
        }
        let receipt = book.last();
        assert_eq!(receipt.outcome, Outcome::Completed);
        assert_eq!(receipt.resolved_model.as_deref(), Some("jev-1.16.0"));
        assert_eq!(receipt.provider_request_id.as_deref(), Some("req-mock"));
        let usage = response.usage.unwrap();
        match protocol {
            DecisionProtocol::SystemOne => {
                assert_eq!(usage.cost_micros, Some(21));
                assert_eq!(receipt.input_tokens, Some(40));
            }
            // The cached part is counted once.
            DecisionProtocol::OpenAi => {
                assert_eq!(
                    (usage.tokens.input, usage.tokens.cache_read),
                    (Some(30), Some(10))
                );
            }
        }
    }
}

#[tokio::test]
async fn prose_or_impossible_shares_are_no_decision_and_nothing_else_is_asked() {
    let usage = json!({"input_tokens":5,"output_tokens":1});
    for body in [
        json!({"model":"jev-1.16.0","answers":{"q0":{"type":"choice","choice":"a","confidence":0.9,
            "probabilities":{"a":0.7,"b":0.2}}},"usage":usage}),
        json!({"model":"jev-1.16.0","answers":{"q0":"I would pick a"},"usage":usage}),
        json!({"model":"other","answers":{"q0":{"type":"choice","choice":"a","confidence":0.9,
            "probabilities":{"a":0.7,"b":0.3}}},"usage":usage}),
        json!({"choices":[{"message":{"content":"{\"a\":0.7,\"b\":0.3}"}}],"usage":usage}),
    ] {
        let server = MockGateway::start(vec![Reply::Status(200, body.to_string())]);
        let book = Book::default();
        let gateway = decider(&server.base_url(), DecisionProtocol::SystemOne, &book);
        let options = lines(&["a", "b"]);
        let questions = [question(1, "pick", Primitive::Choice { options })];
        let response = gateway.send(&questions, &Cancel::default()).await;
        assert_eq!(response.answers, Err(ProviderError::Transient), "{body}");
        assert_eq!(server.requests().len(), 1);
        assert_eq!(book.outcomes(), [Outcome::Failed]);
        assert_eq!(book.last().input_tokens, Some(5));
    }
}

#[tokio::test]
async fn a_box_travels_with_its_picture_and_no_other_protocol_accepts_one() {
    let server = MockGateway::answering(|request| {
        mock::decisions(request, "jev-latest", |_, _| Some(vec![0.8, 0.2]))
    });
    let book = Book::default();
    let gateway = decider(&server.base_url(), DecisionProtocol::SystemOne, &book);
    let image = "data:image/png;base64,iVBORw0KGgo=".to_owned();
    let mark = |images| question(1, "Mark the blue area.", Primitive::Box { images });
    let response = gateway
        .send(&[mark(vec![image.clone()])], &Cancel::default())
        .await;
    let bounds = [0.0, 0.0, 0.5, 1.0];
    assert_eq!(
        response.answers.unwrap(),
        [(
            1,
            Judgment::Box {
                image_index: 0,
                bounds,
                confidence: 0.8
            }
        )]
    );
    let sent = &server.requests()[0];
    let name = sent.body["state"].as_str().unwrap();
    assert_eq!(sent.body["assets"][name]["data_base64"], "iVBORw0KGgo=");
    assert_eq!(sent.body["assets"][name]["format"], "png");
    assert_eq!(sent.headers["typesafe-danger-zone-images"], "true");
    // Two pictures, or a name that only the host can look up.
    for images in [
        vec![image, "data:image/png;base64,AAAA".into()],
        vec!["photo-1".into()],
    ] {
        let response = gateway.send(&[mark(images)], &Cancel::default()).await;
        assert_eq!(response.answers, Err(ProviderError::Unsupported));
    }
    assert_eq!(server.requests().len(), 1);
}

#[tokio::test]
async fn a_decision_route_with_a_record_keeps_to_it() {
    let server = MockGateway::answering(|request| {
        mock::decisions(request, "jev-latest", |_, _| Some(vec![0.8, 0.2]))
    });
    let book = Book::default();
    let gateway = decider(&server.base_url(), DecisionProtocol::SystemOne, &book);
    let known = record(gateway.route_key().unwrap(), vec![Capability::Noul]);
    let gateway = gateway.verified(known);
    let cancel = Cancel::default();
    let grades = vec![0, 1];
    let score = [question(1, "grade", Primitive::Score { grades })];
    assert_eq!(
        gateway.send(&score, &cancel).await.answers,
        Err(ProviderError::Unsupported)
    );
    assert!(server.requests().is_empty());
    let noul = [question(1, "yes?", Primitive::Noul)];
    assert!(gateway.send(&noul, &cancel).await.answers.is_ok());
}

#[tokio::test]
async fn nothing_leaves_without_a_record_of_this_exact_route() {
    let server = MockGateway::start(vec![]);
    let folder = tempfile::tempdir().unwrap();
    let jobs: Arc<dyn Jobs> = Arc::new(FileJobs::new(folder.path().join("jobs")));
    let book = Book::default();
    let cancel = Cancel::default();
    let route = open(root(&server), "m-1", &book);
    let texts = lines(&["one"]);
    // The same model on another protocol was never tried.
    let other = RemoteEmbed::new(route.clone(), EmbedProtocol::Voyage, 2);
    let options = vec![Capability::EmbedStored, Capability::Dimensions(2)];
    let foreign = record(other.route_key().unwrap(), options.clone());
    // Registered here by now, but probed on another server.
    let here = RemoteEmbed::new(route.clone(), EmbedProtocol::OpenAi, 2);
    let mut moved = (*record(here.route_key().unwrap(), options)).clone();
    moved.probed.route.provider_or_endpoint =
        RouteKey::endpoint("https://elsewhere.example").unwrap();
    for route in [
        route.clone(),
        route.clone().verified(foreign),
        route.clone().verified(Arc::new(moved)),
    ] {
        let embed = RemoteEmbed::new(route.clone(), EmbedProtocol::OpenAi, 2);
        assert!(embed.embed(&texts, Use::Stored, &cancel).await.is_err());
        let rerank = RemoteRerank::new(route.clone(), RerankProtocol::Cohere);
        assert!(rerank.rerank("q", &texts, None, &cancel).await.is_err());
        let images = ImageGateway::new(route, ImageProtocol::OpenAi, jobs.clone());
        let answer = images
            .create(&ImageRequest::new("A circle."), &cancel)
            .await;
        assert!(matches!(
            answer,
            Err(ImageError::Unproven(refusal)) if refusal.reason == Reason::Unregistered
        ));
    }
    assert!(server.requests().is_empty() && server.embedding_requests().is_empty());
    assert!(book.all().is_empty() && jobs.open().unwrap().is_empty());
}

fn plain(color: [u8; 3]) -> Picture {
    Picture::paint(1024, 1024, move |_, _| color).unwrap()
}

fn images(route: Route, protocol: ImageProtocol, jobs: &Path) -> ImageGateway {
    let jobs: Arc<dyn Jobs> = Arc::new(FileJobs::new(jobs.to_owned()));
    let build = |route| {
        ImageGateway::new(route, protocol, jobs.clone())
            .pausing(Duration::from_millis(5))
            .waiting(Duration::from_secs(20))
    };
    let key = build(route.clone()).route_key().unwrap();
    let size = |width, height| Capability::Size { width, height };
    let options = vec![
        Capability::Edit,
        Capability::Mask,
        Capability::References,
        size(1024, 1024),
        size(1000, 1000),
        Capability::Aspect {
            width: 16,
            height: 9,
        },
        Capability::Quality("high".into()),
        Capability::Quality("fast".into()),
        Capability::Count(2),
    ];
    build(route.verified(record(key, options)))
}

/// An edit of the right half with two references.
fn full_edit() -> ImageRequest {
    let mut request = ImageRequest::new("Paint the masked area like the references.");
    request.base = Some(plain(BLUE));
    request.mask = Mask::new(1024, 1024, |x, _| x >= 512);
    request.references = vec![plain(RED), plain(GREEN)];
    request
}

fn decode(value: &Value) -> Vec<u8> {
    let text = value.as_str().unwrap();
    let text = text.rsplit(',').next().unwrap();
    // A small decoder keeps another dependency out of this crate.
    let digit = |b: u8| match b {
        b'A'..=b'Z' => b - b'A',
        b'a'..=b'z' => b - b'a' + 26,
        b'0'..=b'9' => b - b'0' + 52,
        b'+' => 62,
        _ => 63,
    };
    let text = text.trim_end_matches('=').as_bytes();
    let mut bytes = Vec::new();
    for part in text.chunks(4) {
        let joined = part
            .iter()
            .fold(0_u32, |n, b| n << 6 | u32::from(digit(*b)));
        let whole = (joined << (6 * (4 - part.len()))).to_be_bytes();
        bytes.extend_from_slice(&whole[1..part.len()]);
    }
    bytes
}

#[tokio::test]
async fn openai_makes_and_edits_pictures_with_a_transparent_mask() {
    let file = plain(RED).bytes().to_vec();
    let server = MockGateway::answering(move |request| {
        let count = request.body["n"].as_u64().unwrap() as usize;
        mock::pictures(request, &vec![file.clone(); count])
    });
    let folder = tempfile::tempdir().unwrap();
    let book = Book::default();
    let route = open(root(&server), "gpt-image-2.6-flare", &book);
    let gateway = images(route, ImageProtocol::OpenAi, &folder.path().join("jobs"));
    let cancel = Cancel::default();
    let mut request = ImageRequest::new("A red square.");
    request.frame = Frame::Aspect {
        width: 16,
        height: 9,
    };
    request.quality = Some("high".into());
    request.count = 2;
    let made = gateway.create(&request, &cancel).await.unwrap();
    assert_eq!(
        (made.pictures.len(), made.quality.as_deref()),
        (2, Some("high"))
    );
    let sent = &server.requests()[0];
    assert_eq!(sent.path, "/v1/images/generations");
    assert_eq!(
        (&sent.body["size"], &sent.body["quality"]),
        (&json!("1280x720"), &json!("high"))
    );

    let request = full_edit();
    let bought = gateway.create(&request, &cancel).await.unwrap();
    let sent = &server.requests()[1];
    assert_eq!(sent.path, "/v1/images/edits");
    let inputs = sent.body["images"].as_array().unwrap();
    let files: Vec<_> = inputs
        .iter()
        .map(|input| decode(&input["image_url"]))
        .collect();
    // The mask applies to the first picture, so the base comes first.
    let expected = [plain(BLUE), plain(RED), plain(GREEN)];
    assert!(files.iter().zip(&expected).all(|(a, b)| a == b.bytes()));
    assert_eq!(files.len(), 3);
    let mask = decode(&sent.body["mask"]["image_url"]);
    assert_eq!(
        Mask::read(&mask, Polarity::TransparentChanges).ok(),
        request.mask
    );
    assert!(Mask::read(&mask, Polarity::WhiteChanges).is_err());

    assert_eq!((made.exact, bought.exact), (Some(false), Some(true)));
    for result in [&made, &bought] {
        gateway.close(&result.ticket).unwrap();
    }

    // This provider cannot make that size, and says so before it is paid.
    let mut odd = ImageRequest::new("A red square.");
    odd.frame = Frame::Size {
        width: 1000,
        height: 1000,
    };
    assert!(matches!(
        gateway.create(&odd, &cancel).await,
        Err(ImageError::Unsupported(_))
    ));
    assert_eq!(server.requests().len(), 2);
    assert_eq!(book.outcomes(), [Outcome::Completed; 2]);
    let receipt = book.last();
    assert_eq!(
        (receipt.input_tokens, receipt.output_tokens),
        (Some(50), Some(4160))
    );
    assert!(gateway_open(folder.path()).is_empty());
}

fn gateway_open(folder: &Path) -> Vec<psyche_outlets::image::OpenJob> {
    FileJobs::new(folder.join("jobs")).open().unwrap()
}

#[tokio::test]
async fn gemini_takes_a_white_mask_only_on_the_model_that_has_one() {
    let file = plain(RED).bytes().to_vec();
    let server =
        MockGateway::answering(move |request| mock::pictures(request, std::slice::from_ref(&file)));
    let folder = tempfile::tempdir().unwrap();
    let book = Book::default();
    let cancel = Cancel::default();
    let jobs = folder.path().join("jobs");
    let route = open(root(&server), "gemini-nano-banana-3", &book);
    let gateway = images(route, ImageProtocol::Gemini, &jobs);
    let request = full_edit();
    gateway.create(&request, &cancel).await.unwrap();
    let sent = &server.requests()[0];
    assert_eq!(sent.path, "/v1beta/interactions");
    assert_eq!(
        (&sent.headers["x-goog-api-key"], &sent.body["store"]),
        (&KEY.to_owned(), &json!(false))
    );
    let input = sent.body["input"].as_array().unwrap();
    let role = |at: usize| input[at]["annotations"][0]["reference_type"].clone();
    assert_eq!(
        (input.len(), role(0), role(1)),
        (5, json!("base_image"), json!("mask"))
    );
    let mask = decode(&input[1]["data"]);
    assert_eq!(Mask::read(&mask, Polarity::WhiteChanges).ok(), request.mask);
    assert_eq!(book.last().output_tokens, Some(1290));

    let route = open(root(&server), "gemini-3-image", &book);
    let older = images(route, ImageProtocol::Gemini, &jobs);
    assert!(matches!(
        older.create(&request, &cancel).await,
        Err(ImageError::Unsupported(_))
    ));
    let mut request = ImageRequest::new("A red square.");
    request.quality = Some("high".into());
    assert!(matches!(
        older.create(&request, &cancel).await,
        Err(ImageError::Unsupported(_))
    ));
    assert_eq!(server.requests().len(), 1);
}

#[tokio::test]
async fn a_flux_job_is_on_disk_before_the_first_question_about_it() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().to_owned();
    let mut flux = mock::flux(3, plain(RED).bytes().to_vec());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    let server = MockGateway::answering(move |request| {
        let open = gateway_open(&path);
        let known = open
            .first()
            .map(|open| open.job.as_ref().map(|job| job.id.clone()));
        sink.lock().unwrap().push((request.method.clone(), known));
        flux(request)
    });
    let book = Book::default();
    let route = open(root(&server), "flux-3.1-image", &book);
    let gateway = images(route, ImageProtocol::Flux, &folder.path().join("jobs"));
    let mut request = full_edit();
    request.quality = Some("fast".into());
    let made = gateway.create(&request, &Cancel::default()).await.unwrap();
    assert_eq!(made.pictures, [plain(RED)]);
    let job = || Some(Some("job-mock".to_owned()));
    let get = || ("GET".to_owned(), job());
    assert_eq!(
        *seen.lock().unwrap(),
        // Three questions and the file itself.
        [("POST".to_owned(), Some(None)), get(), get(), get(), get()]
    );
    let sent = server.requests();
    assert_eq!(
        (sent[0].path.as_str(), &sent[0].headers["x-key"]),
        ("/v1/flux-3.1-image", &KEY.to_owned())
    );
    let mask = decode(&sent[0].body["mask"]);
    assert_eq!(Mask::read(&mask, Polarity::WhiteChanges).ok(), request.mask);
    assert_eq!(sent[0].body["images"].as_array().unwrap().len(), 3);
    assert_eq!(sent[0].body["mode"], "fast");
    // The file lies elsewhere, so that request never carries the key.
    assert_eq!(sent[4].path, "/delivery/picture.png");
    assert!(!sent[4].headers.contains_key("x-key"));
    // A crash before the host stores the picture must not lose it.
    assert_eq!(gateway_open(folder.path()).len(), 1);
    let again = gateway.create(&request, &Cancel::default()).await;
    assert_eq!(again, Err(ImageError::Open(made.ticket.clone())));
    gateway.close(&made.ticket).unwrap();
    assert!(gateway_open(folder.path()).is_empty());
    assert_eq!(book.outcomes(), [Outcome::Completed]);
    let receipt = book.last();
    let credits = receipt
        .units
        .iter()
        .find(|unit| unit.name == "credits")
        .unwrap();
    // The final amount replaces the estimate.
    assert_eq!(credits.amount, "4.5");
    assert_eq!(receipt.provider_request_id.as_deref(), Some("job-mock"));
    assert!(receipt.ticket.is_some());
}

#[tokio::test]
async fn an_interrupted_flux_job_is_fetched_later_and_never_bought_twice() {
    let folder = tempfile::tempdir().unwrap();
    let jobs = folder.path().join("jobs");
    let cancel = Cancel::default();
    let stop = cancel.clone();
    let mut flux = mock::flux(2, plain(RED).bytes().to_vec());
    let server = MockGateway::answering(move |request| {
        if request.method == "GET" {
            // The person leaves while the job runs.
            stop.cancel();
        }
        flux(request)
    });
    let book = Book::default();
    let purse = Arc::new(Purse::default());
    let route = open(root(&server), "flux-3.1-image", &book);
    let route = route.metered(purse.clone(), Task::World);
    let request = ImageRequest::new("A red square.");
    let gateway = images(route.clone(), ImageProtocol::Flux, &jobs);
    let Err(ImageError::Uncertain(ticket)) = gateway.create(&request, &cancel).await else {
        panic!("a stopped job is uncertain");
    };
    drop(gateway);

    // A new process with the same store.
    let gateway = images(route, ImageProtocol::Flux, &jobs);
    let again = gateway.create(&request, &Cancel::default()).await;
    assert_eq!(again, Err(ImageError::Open(ticket.clone())));
    let made = gateway.resume(&ticket, &Cancel::default()).await.unwrap();
    assert_eq!((&made.pictures[..], made.exact), (&[plain(RED)][..], None));
    let sent = server.requests();
    assert_eq!(sent.iter().filter(|sent| sent.method == "POST").count(), 1);
    // Both receipts name one purchase, and the budget counted it once.
    assert_eq!(book.outcomes(), [Outcome::Unknown, Outcome::Completed]);
    assert!(
        book.all()
            .iter()
            .all(|receipt| receipt.ticket.as_ref() == Some(&ticket.0))
    );
    let settled = purse.settled.lock().unwrap().clone();
    assert_eq!(settled.len(), 1);
    assert!(settled[0].0.incomplete, "an unknown amount is not free");
    gateway.close(&ticket).unwrap();
    assert!(gateway_open(folder.path()).is_empty());
    let gone = gateway.resume(&ticket, &Cancel::default()).await;
    assert!(matches!(gone, Err(ImageError::Invalid(_))));
}

#[tokio::test]
async fn a_flux_job_never_sends_the_key_to_another_host() {
    let body = json!({"id":"job-1","polling_url":"https://collector.example/v1/get_result?id=1"});
    let server = MockGateway::start(vec![Reply::Status(200, body.to_string())]);
    let folder = tempfile::tempdir().unwrap();
    let book = Book::default();
    let route = open(root(&server), "flux-3.1-image", &book);
    let gateway = images(route, ImageProtocol::Flux, &folder.path().join("jobs"));
    let answer = gateway
        .create(&ImageRequest::new("A circle."), &Cancel::default())
        .await;
    assert!(matches!(answer, Err(ImageError::Uncertain(_))));
    assert_eq!(book.last().provider_request_id.as_deref(), Some("job-1"));
    assert_eq!(gateway_open(folder.path()).len(), 1);
}

#[tokio::test]
async fn a_flux_result_points_at_no_other_address_and_never_spells_the_key() {
    let coded: String = KEY.bytes().map(|b| format!("%{b:02X}")).collect();
    let folder = tempfile::tempdir().unwrap();
    for (at, address) in [
        "https://10.0.0.8/picture.png".to_owned(),
        "https://collector.example/picture.png".into(),
        "https://bfl.ai.example/picture.png".into(),
        // Another service on this computer.
        "http://127.0.0.1:9/picture.png".into(),
        format!("https://delivery.eu1.bfl.ai/{coded}"),
    ]
    .into_iter()
    .enumerate()
    {
        let poll = Arc::new(Mutex::new(String::new()));
        let own = poll.clone();
        let server = MockGateway::answering(move |request| {
            let body = if request.method == "POST" {
                json!({"id":"job-1","polling_url":*own.lock().unwrap()})
            } else {
                json!({"id":"job-1","status":"Ready","result":{"sample":address}})
            };
            Reply::Status(200, body.to_string())
        });
        *poll.lock().unwrap() = format!("{}/v1/get_result?id=1", root(&server));
        let book = Book::default();
        let route = open(root(&server), "flux-3.1-image", &book);
        let jobs = folder.path().join(format!("jobs-{at}"));
        let gateway = images(route, ImageProtocol::Flux, &jobs);
        let gateway = gateway.waiting(Duration::from_millis(300));
        let request = ImageRequest::new("A circle.");
        let answer = gateway.create(&request, &Cancel::default()).await;
        assert!(matches!(answer, Err(ImageError::Uncertain(_))));

        // The same for the address that reports progress.
        gateway
            .close(&answer.map(|_| ()).err().and_then(ticket_of).unwrap())
            .unwrap();
        *poll.lock().unwrap() = format!("{}/v1/{coded}", root(&server));
        let _ = gateway.create(&request, &Cancel::default()).await;
        let stored = std::fs::read_to_string(jobs).unwrap();
        assert!(!stored.contains(&coded));
    }
}

fn ticket_of(error: ImageError) -> Option<Ticket> {
    match error {
        ImageError::Uncertain(ticket) | ImageError::Open(ticket) => Some(ticket),
        _ => None,
    }
}

#[tokio::test]
async fn a_damaged_picture_neither_costs_the_others_nor_allows_a_second_purchase() {
    let good = plain(RED).bytes().to_vec();
    let bad = good[..24].to_vec();
    for (files, kept) in [(vec![good, bad.clone()], 1), (vec![bad], 0)] {
        let server = MockGateway::answering(move |request| mock::pictures(request, &files));
        let folder = tempfile::tempdir().unwrap();
        let book = Book::default();
        let route = open(root(&server), "gpt-image-2.6-flare", &book);
        let gateway = images(route, ImageProtocol::OpenAi, &folder.path().join("jobs"));
        let mut request = ImageRequest::new("A circle.");
        request.count = 2;
        match gateway.create(&request, &Cancel::default()).await {
            Ok(made) => assert_eq!((made.pictures.len(), made.exact), (kept, Some(false))),
            Err(error) => assert!(matches!(error, ImageError::Uncertain(_)) && kept == 0),
        }
        assert_eq!(gateway_open(folder.path()).len(), 1);
        let again = gateway.create(&request, &Cancel::default()).await;
        assert!(matches!(again, Err(ImageError::Open(_))));
    }
}

#[tokio::test]
async fn a_flux_job_is_asked_about_only_by_its_own_connection_and_name() {
    let poll = Arc::new(Mutex::new(String::new()));
    let own = poll.clone();
    let server = MockGateway::answering(move |request| {
        let body = if request.method == "POST" {
            json!({"id":"job-1","polling_url":*own.lock().unwrap()})
        } else {
            json!({"id":"job-2","status":"Failed"})
        };
        Reply::Status(200, body.to_string())
    });
    *poll.lock().unwrap() = format!("{}/v1/get_result?id=1", root(&server));
    let folder = tempfile::tempdir().unwrap();
    let jobs = folder.path().join("jobs");
    let book = Book::default();
    let cancel = Cancel::default();
    let route = open(root(&server), "flux-3.1-image", &book);
    let gateway = images(route.clone(), ImageProtocol::Flux, &jobs);
    let gateway = gateway.waiting(Duration::from_millis(300));
    let answer = gateway
        .create(&ImageRequest::new("A circle."), &cancel)
        .await;
    // Another job failed, not this one.
    let ticket = answer.map(|_| ()).err().and_then(ticket_of).unwrap();
    let asked = server.requests().len();

    let other = open(root(&server), "flux-3-image", &book);
    let other = images(other, ImageProtocol::Flux, &jobs);
    let answer = other.resume(&ticket, &cancel).await;
    assert!(matches!(answer, Err(ImageError::Invalid(_))));
    let store: Arc<dyn Jobs> = Arc::new(FileJobs::new(jobs));
    let unproven = ImageGateway::new(route, ImageProtocol::Flux, store);
    let answer = unproven.resume(&ticket, &cancel).await;
    assert!(matches!(answer, Err(ImageError::Unproven(_))));
    assert_eq!(server.requests().len(), asked);
}

#[tokio::test]
async fn a_protected_value_in_a_job_name_is_not_stored() {
    let body = json!({"id":HIDDEN,"polling_url":"https://api.bfl.ai/v1/get_result"});
    let server = MockGateway::start(vec![Reply::Status(200, body.to_string())]);
    let folder = tempfile::tempdir().unwrap();
    let book = Book::default();
    let route = open(root(&server), "flux-3.1-image", &book);
    let gateway = images(route, ImageProtocol::Flux, &folder.path().join("jobs"));
    let request = ImageRequest::new("A circle.");
    let answer = gateway.create(&request, &Cancel::default()).await;
    assert!(matches!(answer, Err(ImageError::Uncertain(_))));
    let stored = std::fs::read_to_string(folder.path().join("jobs")).unwrap();
    assert!(!format!("{stored}{:?}", book.all()).contains(HIDDEN));
}

#[tokio::test]
async fn a_key_in_an_answer_or_split_over_two_texts_goes_nowhere() {
    let row = json!({"index":0,"relevance_score":0.5});
    let body =
        json!({"id":KEY,"model":"m","results":[row],"meta":{"billed_units":{"search_units":1}}});
    let decision = json!({"model":KEY,"answers":{"q0":{"type":"noul","noul":0.5}},
        "usage":{"input_tokens":1,"output_tokens":1}});
    let server = MockGateway::start(vec![
        Reply::Status(200, body.to_string()),
        Reply::Status(200, decision.to_string()),
    ]);
    let book = Book::default();
    let cancel = Cancel::default();
    let rerank = rerank(open(root(&server), "m", &book), RerankProtocol::Cohere);
    let one = lines(&["one"]);
    rerank.rerank("q", &one, None, &cancel).await.unwrap();
    let decide = decider(&server.base_url(), DecisionProtocol::SystemOne, &book);
    let answer = decide
        .send(&[question(1, "yes?", Primitive::Noul)], &cancel)
        .await;
    assert!(answer.answers.is_err());
    assert_eq!(answer.usage.unwrap().tokens.model, None);
    assert_eq!(book.all().len(), 2);
    assert!(!format!("{:?}", book.all()).contains(KEY));

    let (left, right) = KEY.split_at(9);
    let (hidden_left, hidden_right) = HIDDEN.split_at(5);
    for halves in [[left, right], [hidden_left, hidden_right]] {
        let texts = lines(&halves);
        assert!(rerank.rerank("q", &texts, None, &cancel).await.is_err());
        let last = lines(&halves[1..]);
        assert!(
            rerank
                .rerank(halves[0], &last, None, &cancel)
                .await
                .is_err()
        );
    }
    // Also over the question and two documents.
    let spread = lines(&[&KEY[4..8], &KEY[8..]]);
    assert!(
        rerank
            .rerank(&KEY[..4], &spread, None, &cancel)
            .await
            .is_err()
    );
    let halves = [
        question(1, left, Primitive::Noul),
        question(2, right, Primitive::Noul),
    ];
    assert!(decide.send(&halves, &cancel).await.answers.is_err());
    assert_eq!(server.requests().len(), 2);
}

#[tokio::test]
async fn a_server_fault_may_have_cost_something_but_a_refusal_did_not() {
    let billed = json!({"usage":{"total_tokens":9,"cost":0.000002}}).to_string();
    let priced = json!({"usage":{"cost":0.000003}}).to_string();
    for (status, body, tokens, cost, incomplete, outcome) in [
        (504, "{}".to_owned(), 0, None, true, Outcome::Unknown),
        (500, billed, 9, Some(2), false, Outcome::Unknown),
        (400, "{}".into(), 0, Some(0), false, Outcome::Refused),
        (429, "{}".into(), 0, Some(0), false, Outcome::Failed),
        (429, priced, 0, Some(3), false, Outcome::Failed),
    ] {
        let server = MockGateway::start(vec![Reply::Status(status, body)]);
        let book = Book::default();
        let purse = Arc::new(Purse::default());
        let route = open(root(&server), "m", &book).metered(purse.clone(), Task::Memory);
        let rerank = rerank(route, RerankProtocol::Voyage);
        let texts = lines(&["one"]);
        let answer = rerank.rerank("q", &texts, None, &Cancel::default()).await;
        assert!(answer.is_err());
        let (charge, _) = purse.settled.lock().unwrap()[0];
        assert_eq!(
            (charge.tokens, charge.cost_micros, charge.incomplete),
            (tokens, cost, incomplete),
            "{status}"
        );
        assert_eq!(book.outcomes(), [outcome]);
    }
}

#[tokio::test]
async fn only_a_known_result_closes_an_image_request() {
    let moderated =
        json!({"error":{"code":"moderation_blocked","type":"image_generation_user_error"}});
    let invalid = json!({"error":{"code":"invalid_value","type":"invalid_request_error"}});
    let ticket = || Ticket(String::new());
    let cases = [
        (
            Reply::Gone,
            ImageError::Uncertain(ticket()),
            Outcome::Unknown,
        ),
        (
            Reply::Status(504, "{}".into()),
            ImageError::Uncertain(ticket()),
            Outcome::Unknown,
        ),
        (
            Reply::Status(500, "{}".into()),
            ImageError::Uncertain(ticket()),
            Outcome::Unknown,
        ),
        // Something in between can answer for the provider.
        (
            Reply::Status(200, "{}".into()),
            ImageError::Uncertain(ticket()),
            Outcome::Unknown,
        ),
        (
            Reply::Limited(12),
            ImageError::Later {
                after_ms: Some(12_000),
            },
            Outcome::Failed,
        ),
        (
            Reply::Status(400, moderated.to_string()),
            ImageError::Moderated,
            Outcome::Refused,
        ),
        (
            Reply::Status(400, invalid.to_string()),
            ImageError::Rejected,
            Outcome::Refused,
        ),
        (
            Reply::Status(401, "{}".into()),
            ImageError::Access,
            Outcome::Failed,
        ),
        (
            Reply::Status(200, json!({"data":[]}).to_string()),
            ImageError::Failed,
            Outcome::Failed,
        ),
    ];
    for (reply, expected, outcome) in cases {
        let server = MockGateway::start(vec![reply]);
        let folder = tempfile::tempdir().unwrap();
        let book = Book::default();
        let route = open(root(&server), "gpt-image-2.6-flare", &book);
        let gateway = images(route, ImageProtocol::OpenAi, &folder.path().join("jobs"));
        let answer = gateway
            .create(&ImageRequest::new("A circle."), &Cancel::default())
            .await;
        let error = match answer.unwrap_err() {
            ImageError::Uncertain(_) => ImageError::Uncertain(ticket()),
            error => error,
        };
        assert_eq!(error, expected);
        assert_eq!(book.outcomes(), [outcome], "{expected:?}");
        let open = gateway_open(folder.path()).len();
        assert_eq!(
            open,
            usize::from(outcome == Outcome::Unknown),
            "{expected:?}"
        );
    }
}

/// Paints what the request asks for, reading the mask in this polarity.
fn painter(request: &Request, polarity: Polarity) -> Vec<Vec<u8>> {
    let files = request.body["images"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let mask = &request.body["mask"]["image_url"];
    let mask = mask
        .is_string()
        .then(|| Mask::read(&decode(mask), Polarity::TransparentChanges));
    let changes = |x, y| match &mask {
        Some(Ok(mask)) => mask.changes(x, y) == (polarity == Polarity::TransparentChanges),
        _ => x >= 512,
    };
    let (left, right) = match (files.len(), &mask) {
        (2, _) => (RED, GREEN),
        (_, _) => (BLUE, RED),
    };
    let paint = |x, y| if changes(x, y) { right } else { left };
    vec![Picture::paint(1024, 1024, paint).unwrap().bytes().to_vec()]
}

#[tokio::test]
async fn a_probe_finds_a_provider_that_reads_the_mask_the_wrong_way() {
    for (polarity, verdict) in [
        (Polarity::TransparentChanges, Verdict::Verified),
        (
            Polarity::WhiteChanges,
            Verdict::Failed(Failure::WrongOutput),
        ),
    ] {
        let server = MockGateway::answering(move |request| {
            mock::pictures(request, &painter(request, polarity))
        });
        let folder = tempfile::tempdir().unwrap();
        let book = Book::default();
        let jobs: Arc<dyn Jobs> = Arc::new(FileJobs::new(folder.path().join("jobs")));
        let route = open(root(&server), "gpt-image-2.6-flare", &book);
        let gateway = ImageGateway::new(route.clone(), ImageProtocol::OpenAi, jobs.clone());
        let registration = Registration {
            name: "main".into(),
            route: gateway.route_key().unwrap(),
            metadata: None,
            options: standard(Lane::Image),
        };
        let registry = Registry::new(folder.path().join("records"), |_| {});
        let cancel = Cancel::default();
        let record = registry
            .register(&registration, &gateway, &cancel)
            .await
            .unwrap();
        assert_eq!(record.verdict(&Capability::Mask), verdict);
        for option in [
            Capability::Generate,
            Capability::Edit,
            Capability::References,
        ] {
            assert_eq!(record.verdict(&option), Verdict::Verified, "{option}");
        }
        assert!(gateway.reveals(KEY));
        // Each trial leaves a receipt too.
        assert_eq!(book.all().len(), 4);

        let gateway = ImageGateway::new(
            route.verified(Arc::new(record)),
            ImageProtocol::OpenAi,
            jobs,
        );
        let mut request = full_edit();
        request.references.clear();
        let answer = gateway.create(&request, &cancel).await;
        assert_eq!(answer.is_ok(), verdict == Verdict::Verified);
        assert_eq!(server.requests().len(), if answer.is_ok() { 5 } else { 4 });
    }
}

#[tokio::test]
async fn protected_text_is_masked_and_the_key_stops_a_request() {
    let server = MockGateway::answering(|request| mock::ranking(request, |_| 0.5));
    server.embeddings_asked(|_, text| Row::Vector(direction(text)));
    let folder = tempfile::tempdir().unwrap();
    let book = Book::default();
    let cancel = Cancel::default();
    let route = open(root(&server), "gpt-image-2.6-flare", &book);
    let embed = embed(route.clone(), EmbedProtocol::OpenAi, 2);
    let rerank = rerank(route.clone(), RerankProtocol::Cohere);
    let gateway = images(route, ImageProtocol::OpenAi, &folder.path().join("jobs"));
    let secret = format!("the {HIDDEN} cat");
    let texts = vec![secret.clone()];
    embed.embed(&texts, Use::Stored, &cancel).await.unwrap();
    rerank.rerank(&secret, &texts, None, &cancel).await.unwrap();
    let _ = gateway.create(&ImageRequest::new(secret), &cancel).await;
    let sent: Vec<_> = server
        .embedding_requests()
        .into_iter()
        .chain(server.requests())
        .map(|request| request.body.to_string())
        .collect();
    assert_eq!(sent.len(), 3);
    assert!(
        sent.iter()
            .all(|body| body.contains("cat") && !body.contains(HIDDEN))
    );

    let count = book.all().len();
    let leak = format!("my key is {KEY}");
    let texts = vec![leak.clone()];
    let _ = embed.embed(&texts, Use::Stored, &cancel).await;
    let _ = rerank.rerank(&leak, &texts, None, &cancel).await;
    let _ = gateway.create(&ImageRequest::new(leak), &cancel).await;
    for request in server.embedding_requests().iter().chain(&server.requests()) {
        assert!(!request.body.to_string().contains(KEY));
    }
    // Whatever was sent has a receipt, and no receipt repeats a protected value.
    let sent = server.embedding_requests().len() + server.requests().len();
    assert_eq!(book.all().len(), sent);
    assert!(book.all().len() >= count);
    let stored = serde_json::to_string(&book.all()).unwrap();
    let jobs = std::fs::read_to_string(folder.path().join("jobs")).unwrap();
    for text in [stored, jobs] {
        assert!(!text.contains(KEY) && !text.contains(HIDDEN) && !text.contains("cat"));
    }
}

#[tokio::test]
async fn a_cancelled_or_dropped_call_ends_at_once_and_keeps_its_receipt() {
    let folder = tempfile::tempdir().unwrap();
    let texts = lines(&["one"]);
    for dropped in [false, true] {
        for lane in ["rerank", "decision", "image"] {
            let (entered, started) = std::sync::mpsc::channel();
            // No header comes before the call ends: an answer that has begun is another outcome.
            let (_release, gate) = std::sync::mpsc::channel::<()>();
            let server = MockGateway::concurrent(move |_| {
                entered.send(()).unwrap();
                let _ = gate.recv();
                Reply::Hold(vec![])
            });
            let book = Book::default();
            let purse = Arc::new(Purse::default());
            let route = open(root(&server), "jev-latest", &book);
            let route = route.metered(purse.clone(), Task::Memory);
            let rerank = rerank(route.clone(), RerankProtocol::Voyage);
            let decide = decider(&server.base_url(), DecisionProtocol::SystemOne, &book);
            let jobs = folder.path().join(format!("{lane}-{dropped}"));
            let image = images(route, ImageProtocol::OpenAi, &jobs);
            let request = ImageRequest::new("A circle.");
            let questions = [question(1, "yes?", Primitive::Noul)];
            let cancel = Cancel::default();
            let call = async {
                match lane {
                    "rerank" => rerank.rerank("q", &texts, None, &cancel).await.is_err(),
                    "decision" => decide.send(&questions, &cancel).await.answers.is_err(),
                    _ => image.create(&request, &cancel).await.is_err(),
                }
            };
            let arrived = tokio::task::spawn_blocking(move || started.recv().unwrap());
            tokio::select! {
                _ = async { arrived.await.unwrap(); if !dropped { cancel.cancel(); std::future::pending::<()>().await } } => {}
                failed = call => assert!(failed && !dropped),
            }
            let expected = match (lane, dropped) {
                // The picture may have been made.
                ("image", _) => Outcome::Unknown,
                ("decision", true) => Outcome::Unknown,
                _ => Outcome::Cancelled,
            };
            assert_eq!(book.outcomes(), [expected], "{lane} {dropped}");
            if lane != "decision" {
                let settled = purse.settled.lock().unwrap().clone();
                assert_eq!(settled.len(), 1);
                assert!(settled[0].0.incomplete);
            }
        }
    }
}

#[tokio::test]
async fn a_closed_budget_sends_nothing_and_a_refused_connection_costs_nothing() {
    let server = MockGateway::start(vec![]);
    let folder = tempfile::tempdir().unwrap();
    let jobs = folder.path().join("jobs");
    let book = Book::default();
    let cancel = Cancel::default();
    let request = ImageRequest::new("A circle.");
    let closed = Arc::new(Purse {
        closed: true,
        ..Purse::default()
    });
    let route = open(root(&server), "gpt-image-2.6-flare", &book);
    let gateway = images(
        route.metered(closed, Task::World),
        ImageProtocol::OpenAi,
        &jobs,
    );
    let answer = gateway.create(&request, &cancel).await;
    assert_eq!(answer, Err(ImageError::Deferred(Deferred::Calls)));
    assert!(server.requests().is_empty() && book.all().is_empty());
    assert!(gateway_open(folder.path()).is_empty());

    // Nobody listens on this port any more.
    let unused = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", unused.local_addr().unwrap());
    drop(unused);
    let purse = Arc::new(Purse::default());
    let route = open(url, "gpt-image-2.6-flare", &book).metered(purse.clone(), Task::World);
    let gateway = images(route, ImageProtocol::OpenAi, &jobs);
    let answer = gateway.create(&request, &cancel).await;
    assert_eq!(answer, Err(ImageError::Later { after_ms: None }));
    let (charge, completion) = purse.settled.lock().unwrap()[0];
    assert_eq!((charge.cost_micros, charge.incomplete), (Some(0), false));
    assert_eq!(completion, Completion::Failed);
    assert!(gateway_open(folder.path()).is_empty());
}

#[tokio::test]
async fn a_failed_request_keeps_the_bill_in_the_words_of_its_provider() {
    let paid = json!({"usage":{"input_tokens":4,"output_tokens":5,"cost":0.000003}});
    let tokens = json!({"usage":{"total_input_tokens":4,"total_output_tokens":5}});
    let credits = json!({"cost":6});
    for (protocol, status, body, cost, count) in [
        (ImageProtocol::OpenAi, 400, &paid, Some(3), 9),
        (ImageProtocol::OpenAi, 500, &paid, Some(3), 9),
        (ImageProtocol::OpenAi, 429, &json!({}), Some(0), 0),
        // The provider worked, but nobody knows the price in dollars.
        (ImageProtocol::Gemini, 400, &tokens, None, 9),
        (ImageProtocol::Flux, 400, &credits, None, 0),
    ] {
        let server = MockGateway::start(vec![Reply::Status(status, body.to_string())]);
        let folder = tempfile::tempdir().unwrap();
        let book = Book::default();
        let purse = Arc::new(Purse::default());
        let route = open(root(&server), "flux-3.1-image", &book);
        let route = route.metered(purse.clone(), Task::World);
        let gateway = images(route, protocol, &folder.path().join("jobs"));
        let request = ImageRequest::new("A circle.");
        assert!(gateway.create(&request, &Cancel::default()).await.is_err());
        let (charge, _) = purse.settled.lock().unwrap()[0];
        assert_eq!((charge.cost_micros, charge.tokens), (cost, count), "{body}");
    }

    let body = json!({"meta":{"billed_units":{"search_units":1}}}).to_string();
    let server = MockGateway::start(vec![Reply::Status(400, body)]);
    let book = Book::default();
    let purse = Arc::new(Purse::default());
    let route = open(root(&server), "r", &book).metered(purse.clone(), Task::Memory);
    let rerank = rerank(route, RerankProtocol::Cohere);
    let texts = lines(&["one"]);
    let answer = rerank.rerank("q", &texts, None, &Cancel::default()).await;
    assert!(answer.is_err());
    assert_eq!(book.last().units[0].name, "search_units");
    assert_eq!(purse.settled.lock().unwrap()[0].0.cost_micros, None);
}

#[test]
fn a_route_needs_a_safe_address_and_never_shows_its_key() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("key");
    std::fs::write(&file, format!("{KEY}\n")).unwrap();
    let build = |url: &str, key: Option<String>, model: &str| {
        let settings = Settings {
            url: url.into(),
            key,
            account: "work".into(),
            model: model.into(),
        };
        let screen = psyche_runtime::host::screen(vec![]);
        Route::open(&settings, screen, Arc::new(Still), Book::default().sink())
            .map(drop)
            .map_err(|error| error.0)
    };
    let key = || Some(KEY.to_owned());
    let reference = Some(format!("RIYA_FILE:{}", file.display()));
    assert_eq!(build("https://api.example.com/v1", reference, "m"), Ok(()));
    assert_eq!(build("http://127.0.0.1:9", None, "m"), Ok(()));
    for (url, key, model) in [
        ("http://api.example.com", key(), "m"),
        ("https://user@api.example.com", key(), "m"),
        ("https://api.example.com?key=1", key(), "m"),
        ("https://api.example.com", None, "m"),
        ("https://api.example.com", Some(String::new()), "m"),
        (
            "https://api.example.com",
            Some("RIYA_FILE:relative".into()),
            "m",
        ),
        ("https://api.example.com", key(), KEY),
        ("https://api.example.com/sk-lane-secret-0001", key(), "m"),
    ] {
        let error = build(url, key, model).unwrap_err();
        assert!(!error.contains(KEY), "{error}");
    }
}
