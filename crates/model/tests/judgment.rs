// SPDX-License-Identifier: AGPL-3.0-only
use psys_model::judgment::{DecisionProtocol::SystemOne, JudgmentGateway};
use psys_outlets::{At, Cancel, Owner, judgment::*};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
};

async fn gateway(vision: bool) -> (JudgmentGateway, TcpListener) {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1/systemone", server.local_addr().unwrap());
    let gateway = JudgmentGateway::new(
        &url,
        SystemOne,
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
        inputs: vec![],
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
    assert!(headers.starts_with("POST /v1/systemone HTTP/1.1"));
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

const IMAGE: &str = "data:image/png;base64,iVBORw0KGgo=";

fn reply() -> Value {
    json!({"model":"Jev-Omni","usage":{"input_tokens":7,"output_tokens":2,"cost":0.000009},
    "answers":{"q1":{"type":"noul","noul":0.64},"q0":{"type":"noul","noul":0.13}}})
}

#[tokio::test]
async fn sends_only_typed_inputs_and_returns_real_distributions_by_id() {
    let (gateway, server) = gateway(true).await;
    let mut questions = [
        question(11, Primitive::Noul),
        question(
            12,
            Primitive::Score {
                grades: vec![-2, 4],
            },
        ),
        question(
            13,
            Primitive::Choice {
                options: vec!["B".into(), "A".into()],
            },
        ),
        question(
            14,
            Primitive::Box {
                images: vec![IMAGE.into()],
            },
        ),
    ];
    questions[3].prompt = format!("Find the cat in {IMAGE}.");
    let body = json!({"model":"Jev-Omni","usage":{"input_tokens":12,"output_tokens":4},"answers":{
        "q1":{"type":"score","score":0.6,"confidence":0.2,"legend":{"0":"-2","1":"4"},
            "probabilities":{"1":0.6,"0":0.4}},
        "q3":{"type":"box","box":{"left":0.1,"top":0.2,"right":0.8,"bottom":1.0},"confidence":null},
        "q0":{"type":"noul","noul":0.51},
        "q2":{"type":"choice","choice":"A","confidence":0.4,"probabilities":{"A":0.69,"B":0.31}}
    }});
    let (response, request) = exchange(&gateway, &server, &questions, 200, body).await;
    let place = "{{image}}";
    assert_eq!(
        request,
        json!({"model":"Jev-Omni","state":place,"questions":{
            "q0":{"type":"noul","instructions":"grounded?"},
            "q1":{"type":"score","instructions":"grounded?","criteria":["-2","4"]},
            "q2":{"type":"choice","instructions":"grounded?","criteria":{"B":null,"A":null}},
            "q3":{"type":"box","instructions":format!("Find the cat in {place}.")}
        },"assets":{place:{"type":"image","format":"png","data_base64":"iVBORw0KGgo="}}})
    );
    assert_eq!(
        response.answers.unwrap(),
        vec![
            (11, Judgment::Noul { yes: 0.51 }),
            (
                12,
                Judgment::Score {
                    probabilities: vec![0.4, 0.6]
                }
            ),
            (
                13,
                Judgment::Choice {
                    probabilities: vec![0.31, 0.69]
                }
            ),
            (
                14,
                Judgment::Box {
                    image_index: 0,
                    bounds: [0.1, 0.2, 0.8, 1.0],
                    // The model did not say how sure it is.
                    confidence: 0.0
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
async fn rejects_invalid_answers_but_keeps_the_bill() {
    let questions = [question(1, Primitive::Noul), question(2, Primitive::Noul)];
    for case in [
        "missing",
        "extra",
        "alien",
        "prose",
        "kind",
        "probability",
        "model",
        "no_model",
    ] {
        let (gateway, server) = gateway(false).await;
        let mut body = reply();
        let answers = body["answers"].as_object_mut().unwrap();
        let first = answers["q0"].clone();
        match case {
            "missing" => drop(answers.remove("q0")),
            "extra" => drop(answers.insert("q2".into(), first)),
            "alien" => {
                answers.remove("q0");
                answers.insert("q7".into(), first);
            }
            "prose" => answers["q0"] = json!("yes"),
            "kind" => {
                answers["q0"] = json!({"type":"choice","choice":"a","confidence":1,
                    "probabilities":{"a":1.0}});
            }
            "probability" => answers["q0"]["noul"] = json!(1.2),
            "model" => body["model"] = json!("other"),
            _ => body["model"] = Value::Null,
        }
        let (response, _) = exchange(&gateway, &server, &questions, 200, body).await;
        assert_eq!(response.answers, Err(ProviderError::Transient), "{case}");
        let usage = response.usage.unwrap();
        assert_eq!(usage.tokens.input, Some(7));
        assert_eq!(usage.cost_micros, Some(9));
    }
}

#[tokio::test]
async fn an_answer_inside_the_hosts_own_envelope_is_read_like_any_other() {
    let (gateway, server) = gateway(false).await;
    let questions = [question(1, Primitive::Noul), question(2, Primitive::Noul)];
    let body = json!({"success":true,"errors":[],"result":reply()});
    let (response, _) = exchange(&gateway, &server, &questions, 200, body).await;
    assert_eq!(response.answers.unwrap().len(), 2);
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
        let expected = match case {
            0 => ProviderError::Unsupported,
            _ => ProviderError::Transient,
        };
        assert_eq!(response.answers, Err(expected));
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
    let gateway = gateway.waiting(Duration::from_millis(100));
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
    for model in ["Clef", "Jev", "Jev-Omni", "pplx-decider-flash-v1.3"] {
        let gateway = JudgmentGateway::new(
            "https://gateway.invalid/judge",
            SystemOne,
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
        assert!(
            JudgmentGateway::new(url, SystemOne, "Clef", None, 2.try_into().unwrap(), false)
                .is_err()
        );
    }
}

#[tokio::test]
async fn an_invalid_token_field_cannot_erase_a_known_charge() {
    let (gateway, server) = gateway(false).await;
    let questions = [question(1, Primitive::Noul), question(2, Primitive::Noul)];
    let mut body = reply();
    body["usage"]["input_tokens"] = json!(-1);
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
    for field in ["input_tokens", "output_tokens"] {
        let (gateway, server) = gateway(false).await;
        let mut body = reply();
        body["usage"][field] = Value::Null;
        let (response, _) = exchange(&gateway, &server, &questions, 200, body).await;
        assert_eq!(
            response.answers,
            Err(ProviderError::Transient),
            "missing {field}"
        );
    }
}

#[tokio::test]
async fn a_short_key_that_is_part_of_the_route_changes_nothing() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1/systemone", server.local_addr().unwrap());
    let gateway = JudgmentGateway::new(
        &url,
        SystemOne,
        "fixture-judge",
        Some("fixture"),
        2.try_into().unwrap(),
        false,
    )
    .unwrap();
    let mut asked = question(1, Primitive::Noul);
    asked.scope.model_path = "fixture-judge".into();
    asked.prompt = "Is this a fixture?".into();
    let body = json!({"model":"fixture-judge","usage":{"input_tokens":7,"output_tokens":2},
        "answers":{"q0":{"type":"noul","noul":0.64}}});
    let (response, _) = exchange(&gateway, &server, &[asked], 200, body).await;
    assert!(response.answers.is_ok());
    let usage = response.usage.unwrap().tokens;
    assert_eq!(usage.model.as_deref(), Some("fixture-judge"));
}
