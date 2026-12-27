// SPDX-License-Identifier: MIT
use psyche_model::judgment::JudgmentGateway;
use psyche_outlets::{At, Cancel, Owner, judgment::*};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
};

async fn gateway(vision: bool) -> (JudgmentGateway, TcpListener) {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1/judgments", server.local_addr().unwrap());
    let gateway = JudgmentGateway::new(
        &url,
        "Jev-Omni",
        Some("fixture"),
        4.try_into().unwrap(),
        vision,
    )
    .unwrap();
    (gateway, server)
}

fn question(id: u64, primitive: Primitive) -> JudgmentQuestion {
    JudgmentQuestion {
        id,
        scope: JudgmentScope {
            owner: Owner::new("product", "person", "agent").unwrap(),
            visibility_scope: "private".into(),
            reference_timestamp: At(42),
            source_revision: 6,
            model_path: "Jev-Omni".into(),
            deadline: At(u64::MAX),
        },
        prompt: "grounded?".into(),
        primitive,
        min_confidence: 0.9,
        depends_on: None,
    }
}

async fn receive(server: &TcpListener) -> (TcpStream, Value) {
    let mut reader = BufReader::new(server.accept().await.unwrap().0);
    let mut headers = String::new();
    while !headers.ends_with("\r\n\r\n") {
        assert_ne!(reader.read_line(&mut headers).await.unwrap(), 0);
    }
    assert!(headers.starts_with("POST /v1/judgments HTTP/1.1"));
    assert!(headers.contains("authorization: Bearer fixture\r\n"));
    assert!(headers.contains("content-type: application/json\r\n"));
    let length = headers
        .lines()
        .find_map(|h| h.strip_prefix("content-length: "))
        .unwrap();
    let mut bytes = vec![0; length.parse().unwrap()];
    reader.read_exact(&mut bytes).await.unwrap();
    (reader.into_inner(), serde_json::from_slice(&bytes).unwrap())
}

async fn exchange(
    gateway: &JudgmentGateway,
    server: &TcpListener,
    questions: &[JudgmentQuestion],
    status: u16,
    body: Value,
) -> (JudgmentResponse, Value) {
    let cancel = Cancel::default();
    tokio::time::timeout(Duration::from_secs(3), async {
        tokio::join!(gateway.send(questions, &cancel), async {
            let (mut stream, request) = receive(server).await;
            let response =
                format!("HTTP/1.0 {status} Reply\r\nContent-Type: application/json\r\n\r\n{body}");
            stream.write_all(response.as_bytes()).await.unwrap();
            request
        })
    })
    .await
    .unwrap()
}

fn reply() -> Value {
    json!({"model":"Jev-Omni", "usage":{"input":7,"output":2,"cache_read":4,"cache_write":2,"cost_micros":9},
    "results":[
        {"id":2,"answer":{"noul":{"yes":0.64}},"usage":{"input":5,"output":1,"cache_read":3,"cache_write":2,"cost_micros":6}},
        {"id":1,"answer":{"noul":{"yes":0.13}},"usage":{"input":2,"output":1,"cache_read":1,"cache_write":0,"cost_micros":3}}
    ]})
}

#[tokio::test]
async fn sends_only_typed_inputs_and_returns_real_distributions_by_id() {
    let (gateway, server) = gateway(true).await;
    let questions = [
        question(1, Primitive::Noul),
        question(
            2,
            Primitive::Score {
                grades: vec![-2, 4],
            },
        ),
        question(
            3,
            Primitive::Choice {
                options: vec!["A".into(), "B".into()],
            },
        ),
        question(
            4,
            Primitive::Box {
                images: vec!["ref".into()],
            },
        ),
    ];
    let usage = json!({"input":3,"output":1});
    let body = json!({"model":"Jev-Omni","usage":{"input":12,"output":4},"results":[
        {"id":2,"answer":{"score":{"probabilities":[0.4,0.6]}},"usage":usage},
        {"id":4,"answer":{"box":{"image_index":0,"bounds":[0.1,0.2,0.8,1.0],"confidence":0.77}},"usage":usage},
        {"id":1,"answer":{"noul":{"yes":0.51}},"usage":usage},
        {"id":3,"answer":{"choice":{"probabilities":[0.31,0.69]}},"usage":usage}
    ]});
    let (response, request) = exchange(&gateway, &server, &questions, 200, body).await;
    assert_eq!(
        request,
        json!({"model":"Jev-Omni","questions":[
            {"id":1,"prompt":"grounded?","primitive":"noul"},
            {"id":2,"prompt":"grounded?","primitive":{"score":{"grades":[-2,4]}}},
            {"id":3,"prompt":"grounded?","primitive":{"choice":{"options":["A","B"]}}},
            {"id":4,"prompt":"grounded?","primitive":{"box":{"images":["ref"]}}}
        ]})
    );
    let mut answers = response.answers.unwrap();
    answers.sort_by_key(|a| a.0);
    assert_eq!(
        answers,
        vec![
            (1, Judgment::Noul { yes: 0.51 }),
            (
                2,
                Judgment::Score {
                    probabilities: vec![0.4, 0.6]
                }
            ),
            (
                3,
                Judgment::Choice {
                    probabilities: vec![0.31, 0.69]
                }
            ),
            (
                4,
                Judgment::Box {
                    image_index: 0,
                    bounds: [0.1, 0.2, 0.8, 1.0],
                    confidence: 0.77
                }
            ),
        ]
    );
    let usage = response.usage.unwrap();
    assert_eq!(usage.tokens.input, Some(12));
    assert_eq!(usage.tokens.cache_read, None);
    assert_eq!(usage.cost_micros, None);
}

#[tokio::test]
async fn rejects_invalid_answers_and_unreconciled_charges_but_keeps_the_bill() {
    let questions = [question(1, Primitive::Noul), question(2, Primitive::Noul)];
    for case in [
        "duplicate",
        "missing",
        "alien",
        "prose",
        "kind",
        "probability",
        "model",
        "missing_usage",
        "mixed_unknown",
        "overflow",
        "cost_overflow",
        "input",
        "cache_read",
        "cache_write",
        "output",
        "cost_micros",
    ] {
        let (gateway, server) = gateway(false).await;
        let mut body = reply();
        let first = &mut body["results"][0];
        match case {
            "duplicate" => first["id"] = json!(1),
            "missing" => {
                body["results"].as_array_mut().unwrap().pop();
            }
            "alien" => first["id"] = json!(3),
            "prose" => first["answer"] = json!("yes"),
            "kind" => first["answer"] = json!({"choice":{"probabilities":[0.01,0.99]}}),
            "probability" => first["answer"]["noul"]["yes"] = json!(1.2),
            "model" => body["model"] = json!("other"),
            "missing_usage" => first["usage"] = Value::Null,
            "mixed_unknown" => first["usage"]["cache_write"] = Value::Null,
            "overflow" => {
                first["usage"]["input"] = json!(u64::MAX);
                body["results"][1]["usage"]["input"] = json!(8);
            }
            "cost_overflow" => {
                first["usage"]["cost_micros"] = json!(u64::MAX);
                body["results"][1]["usage"]["cost_micros"] = json!(10);
            }
            field => first["usage"][field] = json!(0),
        }
        let (response, _) = exchange(&gateway, &server, &questions, 200, body).await;
        assert_eq!(response.answers, Err(ProviderError::Transient), "{case}");
        let usage = response.usage.unwrap();
        assert_eq!(usage.tokens.input, Some(7));
        assert_eq!(usage.cost_micros, Some(9));
    }
}

#[tokio::test]
async fn repeated_failures_span_clones_and_a_good_reply_resets_health() {
    use ProviderError::*;
    let (gateway, server) = gateway(false).await;
    let questions = [question(1, Primitive::Noul), question(2, Primitive::Noul)];
    for status in [503, 503, 200, 503, 503, 502] {
        let (response, _) = exchange(&gateway.clone(), &server, &questions, status, reply()).await;
        match status {
            200 => assert_eq!(response.answers.unwrap().len(), 2),
            502 => assert_eq!(response.answers, Err(GatewayOutage)),
            _ => assert_eq!(response.answers, Err(Transient)),
        }
        let usage = response.usage.unwrap();
        assert_eq!(usage.tokens.output, Some(2));
        assert_eq!(usage.tokens.cache_read, Some(4));
        assert_eq!(usage.tokens.cache_write, Some(2));
        assert_eq!(usage.cost_micros, Some(9));
    }
}

#[tokio::test]
async fn rejects_unsupported_mixed_dependent_expired_and_oversized_batches_locally() {
    let (gateway, server) = gateway(false).await;
    assert!(!gateway.supports_box());
    assert_eq!(gateway.batch_cap().get(), 4);
    assert_eq!(gateway.model_path(), "Jev-Omni");
    let cancel = Cancel::default();
    for case in 0..8 {
        let mut batch = vec![question(1, Primitive::Noul), question(2, Primitive::Noul)];
        match case {
            0 => {
                batch[0].primitive = Primitive::Box {
                    images: vec!["img".into()],
                }
            }
            1 => batch[0].scope.visibility_scope = "other".into(),
            2 => batch[1].depends_on = Some(1),
            3 => batch.iter_mut().for_each(|q| q.scope.deadline = At(0)),
            4 => batch[0].prompt = "x".repeat(1 << 20),
            5 => batch.extend((3..=5).map(|id| question(id, Primitive::Noul))),
            6 => batch
                .iter_mut()
                .for_each(|q| q.scope.model_path = "other".into()),
            _ => cancel.cancel(),
        }
        let response = gateway.send(&batch, &cancel).await;
        assert_eq!(response.answers, Err(ProviderError::Transient));
        assert_eq!(response.usage, None);
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(20), server.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn cancelled_reads_stop_without_counting_as_outages_but_dropped_sends_count() {
    let (gateway, server) = gateway(false).await;
    let questions = [question(1, Primitive::Noul)];
    for cancel_read in [true, true, true, false, false, false] {
        let cancel = Cancel::default();
        let mut send = gateway.send(&questions, &cancel);
        let (mut stream, _) = tokio::select! {
            request = receive(&server) => request,
            _ = &mut send => panic!("send ended before the server read the request"),
        };
        if cancel_read {
            cancel.cancel();
            let response = tokio::time::timeout(Duration::from_millis(100), send)
                .await
                .unwrap();
            assert_eq!(response.answers, Err(ProviderError::Transient));
        } else {
            drop(send);
        }
        let mut byte = [0];
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(1), stream.read(&mut byte))
                .await
                .unwrap()
                .unwrap(),
            0
        );
    }
    assert_eq!(
        gateway.send(&questions, &Cancel::default()).await.answers,
        Err(ProviderError::GatewayOutage)
    );
}

#[tokio::test]
async fn unanswered_requests_time_out_and_escalate() {
    let (gateway, _server) = gateway(false).await;
    let questions = [question(1, Primitive::Noul)];
    for expected in [
        ProviderError::Transient,
        ProviderError::Transient,
        ProviderError::GatewayOutage,
    ] {
        let result = tokio::time::timeout(
            Duration::from_secs(1),
            gateway.send(&questions, &Cancel::default()),
        )
        .await
        .unwrap();
        assert_eq!(result.answers, Err(expected));
    }
}

#[test]
fn explicit_configuration_pins_a_product_route_and_rejects_unsafe_urls() {
    for model in ["Clef", "Jev", "Jev-Omni", "Decider-4B"] {
        let gateway = JudgmentGateway::new(
            "https://gateway.invalid/judge",
            model,
            None,
            2.try_into().unwrap(),
            false,
        )
        .unwrap();
        assert_eq!(gateway.model_path(), model);
    }
    for url in [
        "http://remote.invalid",
        "https://user@host",
        "https://host/?query",
        "https://host/#fragment",
        "file:///tmp/gateway",
    ] {
        assert!(JudgmentGateway::new(url, "Clef", None, 2.try_into().unwrap(), false).is_err());
    }
}

#[tokio::test]
async fn an_invalid_token_field_cannot_erase_a_known_charge() {
    let (gateway, server) = gateway(false).await;
    let questions = [question(1, Primitive::Noul), question(2, Primitive::Noul)];
    let mut body = reply();
    body["usage"]["input"] = json!(-1);
    let (response, _) = exchange(&gateway, &server, &questions, 200, body).await;
    assert_eq!(response.answers, Err(ProviderError::Transient));
    let usage = response.usage.unwrap();
    assert_eq!(usage.tokens.input, None);
    assert_eq!(usage.tokens.output, Some(2));
    assert_eq!(usage.cost_micros, Some(9));
}

#[tokio::test]
async fn rejects_oversized_replies_without_a_declared_length() {
    let (gateway, server) = gateway(false).await;
    let questions = [question(1, Primitive::Noul), question(2, Primitive::Noul)];
    let mut body = reply();
    body["padding"] = json!("x".repeat(1 << 20));
    let (response, _) = exchange(&gateway, &server, &questions, 200, body).await;
    assert_eq!(response.answers, Err(ProviderError::Transient));
    assert_eq!(response.usage, None);
}

fn soon(ms: u64) -> At {
    use std::time::{SystemTime, UNIX_EPOCH};
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    At(now.as_millis() as u64 + ms)
}

#[tokio::test]
async fn a_callers_short_deadline_is_not_an_outage() {
    let (gateway, _server) = gateway(false).await;
    for _ in 0..4 {
        let mut q = question(1, Primitive::Noul);
        q.scope.deadline = soon(20);
        let response = gateway.send(&[q], &Cancel::default()).await;
        assert_eq!(response.answers, Err(ProviderError::Transient));
    }
    for _ in 0..4 {
        let mut q = [question(1, Primitive::Noul)];
        q[0].scope.deadline = soon(200);
        let cancel = Cancel::default();
        let dropped =
            tokio::time::timeout(Duration::from_millis(20), gateway.send(&q, &cancel)).await;
        assert!(dropped.is_err());
    }
}

#[tokio::test]
async fn token_counts_are_required_even_when_unknown_everywhere() {
    let questions = [question(1, Primitive::Noul), question(2, Primitive::Noul)];
    for field in ["input", "output"] {
        let (gateway, server) = gateway(false).await;
        let mut body = reply();
        body["usage"][field] = Value::Null;
        for row in body["results"].as_array_mut().unwrap() {
            row["usage"][field] = Value::Null;
        }
        let (response, _) = exchange(&gateway, &server, &questions, 200, body).await;
        assert_eq!(
            response.answers,
            Err(ProviderError::Transient),
            "missing {field}"
        );
    }
}

#[test]
fn a_key_visible_in_the_route_is_rejected() {
    let build = |url, model| {
        JudgmentGateway::new(url, model, Some("hunter2"), 2.try_into().unwrap(), false)
    };
    assert!(build("https://gateway.invalid/judge", "Clef").is_ok());
    assert!(build("https://gateway.invalid/hunter2", "Clef").is_err());
    assert!(build("https://gateway.invalid/judge", "Clef-hunter2").is_err());
}
