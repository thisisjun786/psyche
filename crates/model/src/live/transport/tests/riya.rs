// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::budget::{Budget, Limits};
use psys_outlets::budget::Deferred;
use psys_types::{Block, Stop, Usage};
use serde_json::json;
use tokio::{net::TcpListener, sync::mpsc};

const MODEL: &str = "deepseek-flash-latest";
const ACCOUNT: &str = "research";
const SECRET: &str = "test-only-credential";
const HEAD: &str = "HTTP/1.0 200 OK\r\nContent-Type: text/event-stream\r\n\r\n";
const DONE: &str = "data: [DONE]\n\n";

fn selected(
    root: &str,
    gateway: Option<&str>,
    account: Option<&str>,
    key: &str,
) -> Result<Gateway, ModelError> {
    Gateway::from_settings(
        Format::Responses,
        "same".into(),
        Recorder {
            witness: None,
            clock: Arc::new(Ticks(AtomicU64::new(1))),
            emit: Arc::new(|_| {}),
        },
        |name| {
            match name {
                "PSYCHE_GATEWAY" => gateway,
                "RIYA_ACCOUNT" => account,
                "ICARUS_BASE_URL" => Some(root),
                "ICARUS_API_KEY" => Some(key),
                _ => None,
            }
            .map(Into::into)
        },
    )
}

fn configured(root: &str, account: Option<&str>) -> Result<Gateway, ModelError> {
    with_key(root, account, SECRET)
}

fn with_key(root: &str, account: Option<&str>, key: &str) -> Result<Gateway, ModelError> {
    use std::io::Write;
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let path = env::temp_dir().join(format!(
        "riya-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = std::fs::File::create_new(&path).unwrap();
    writeln!(file, "{key}").unwrap();
    drop(file);
    let result = selected(
        root,
        Some("RIYA"),
        account,
        &format!("RIYA_FILE:{}", path.display()),
    );
    std::fs::remove_file(path).unwrap();
    result
}

struct Fixture {
    key: String,
    peer: TcpListener,
    gateway: Gateway,
    wire: Wire,
    bills: mpsc::UnboundedReceiver<RiyaReceipt>,
    samples: mpsc::UnboundedReceiver<Measurement>,
}

struct Attempt {
    result: Result<Vec<Piece>, ModelError>,
    bill: RiyaReceipt,
    journal: Receipt,
    body: Vec<u8>,
    observed: Vec<Piece>,
}

impl Fixture {
    async fn new() -> Self {
        Self::with_key(SECRET).await
    }

    async fn with_key(key: &str) -> Self {
        let peer = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let root = format!("http://{}/v1/", peer.local_addr().unwrap());
        let (tx, bills) = mpsc::unbounded_channel();
        let (record, samples) = mpsc::unbounded_channel();
        let gateway = with_key(&root, Some(ACCOUNT), key)
            .unwrap()
            .with_riya_receipts(move |m| tx.send(m).unwrap())
            .with_observer(move |m| record.send(m).unwrap());
        let mut call = request();
        call.model = MODEL.into();
        call.effort = "high".into();
        let wire = gateway.wire(&call).unwrap();
        Self {
            key: key.into(),
            peer,
            gateway,
            wire,
            bills,
            samples,
        }
    }

    fn receipt(&mut self) -> RiyaReceipt {
        let bill = self.bills.try_recv().unwrap();
        let sample = self.samples.try_recv().unwrap();
        assert_eq!(bill.measurement.usage, sample.usage);
        assert_eq!(bill.measurement.model, MODEL);
        assert_eq!(bill.measurement.usage.account.as_deref(), Some(ACCOUNT));
        assert!(self.bills.try_recv().is_err() && self.samples.try_recv().is_err());
        bill
    }

    async fn exchange(&mut self, reply: &str) -> Attempt {
        let cancel = Cancel::default();
        let mut counts = Usage::default();
        let mut observed = vec![];
        let client = async {
            let mut stream = self.gateway.send(&self.wire, &cancel).await?;
            crate::collect(&mut *stream, &cancel, |p| {
                if let Piece::Usage(update) = p {
                    psys_outlets::usage::merge(&mut counts, update.clone());
                }
                observed.push(p.clone());
                Ok(())
            })
            .await
        };
        let server = async {
            let (mut conn, headers, body) = broken::receive_request(&self.peer).await;
            assert!(headers.starts_with("POST /v1/chat/completions HTTP/1.1\r\n"));
            assert!(headers.contains(&format!("authorization: Bearer {}\r\n", self.key)));
            assert!(!headers.contains("session_id") && !headers.contains("x-api-key"));
            let request: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(request["model"], MODEL);
            assert_eq!(request["reasoning_effort"], "high");
            assert_eq!(request["stream_options"]["include_usage"], true);
            conn.write_all(reply.as_bytes()).await.unwrap();
            body
        };
        let (result, body) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(client, server)
        })
        .await
        .unwrap();
        let bill = self.receipt();
        assert_eq!(counts, bill.measurement.usage);
        let journal = bill
            .measurement
            .clone()
            .receipt((1, 1), &self.wire, None, None);
        Attempt {
            result,
            bill,
            journal,
            body,
            observed,
        }
    }
}

fn metered(f: &mut Fixture, tokens: u64, cost: u64) -> Arc<Budget> {
    metered_with_ledger(f, tokens, cost, b"")
}

fn metered_with_ledger(f: &mut Fixture, tokens: u64, cost: u64, ledger: &[u8]) -> Arc<Budget> {
    use std::io::Write;
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let path = env::temp_dir().join(format!(
        "riya-budget-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::File::create_new(&path)
        .unwrap()
        .write_all(ledger)
        .unwrap();
    let budget = Arc::new(
        Budget::open(
            &path,
            Limits {
                window_seconds: None,
                tokens,
                cost_micros: Some(cost),
                calls: 8,
                retries: 2,
            },
        )
        .unwrap(),
    );
    std::fs::remove_file(path).unwrap();
    f.gateway = f.gateway.metered(budget.clone(), Task::World, MODEL);
    budget
}

#[tokio::test]
async fn an_unconfirmed_world_budget_blocks_the_gateway_before_connecting() {
    let mut f = Fixture::new().await;
    metered_with_ledger(&mut f, 100, 10, b"{");
    assert!(matches!(
        f.gateway.send(&f.wire, &Cancel::default()).await,
        Err(ModelError::BudgetDeferred(Deferred::Unconfirmed))
    ));
    assert!(f.bills.try_recv().is_err());
    assert!(
        tokio::time::timeout(Duration::from_millis(20), f.peer.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn a_failed_send_and_a_completed_retry_share_the_cost_cap_without_a_route_change() {
    let mut f = Fixture::new().await;
    let budget = metered(&mut f, 100, 10);
    let mut expensive = request();
    expensive.model = "interactive".into();
    let wrong = f.gateway.wire(&expensive).unwrap();
    let cancel = Cancel::default();
    assert!(matches!(
        f.gateway.send(&wrong, &cancel).await,
        Err(ModelError::Fatal(_))
    ));
    let error =
        json!({"error":{"code":"server_error","usage":{"completion_tokens":2,"cost":0.0000015}}});
    assert!(
        f.exchange(&format!("{HEAD}data: {error}\n\n"))
            .await
            .result
            .is_err()
    );
    assert!(f.exchange(&(chat() + DONE)).await.result.is_ok());
    let totals = budget.totals(Task::World);
    assert_eq!(
        (totals.calls, totals.tokens, totals.cost_micros),
        (2, 18, 10)
    );
    assert!(matches!(
        f.gateway.send(&f.wire, &cancel).await,
        Err(ModelError::BudgetDeferred(Deferred::Cost))
    ));
    assert!(f.bills.try_recv().is_err());
    assert!(
        tokio::time::timeout(Duration::from_millis(20), f.peer.accept())
            .await
            .is_err()
    );
}

fn chat() -> String {
    let part = json!({"model":MODEL,"choices":[{"index":0,"delta":{"content":"ok"},"finish_reason":"stop"}]});
    let usage = json!({"model":MODEL,"choices":[],"usage":{"prompt_tokens":12,"prompt_tokens_details":{"cached_tokens":3},"completion_tokens":4,"cost":"0.000007000000000001"}});
    format!("{HEAD}data: {part}\n\ndata: {usage}\n\n")
}

#[test]
fn selection_fails_closed_and_preserves_the_external_default() {
    let root = "https://host.invalid";
    for mode in [None, Some("external")] {
        let mut gateway = selected(root, mode, None, SECRET).unwrap();
        assert_eq!(gateway.http().url, "https://host.invalid/v1/responses");
    }
    for invalid in [
        selected(root, Some("riya"), Some(ACCOUNT), SECRET),
        selected(root, None, Some(ACCOUNT), "riya-file:/private"),
        selected(root, Some("RIYA"), Some(ACCOUNT), SECRET),
        selected(root, None, Some(ACCOUNT), "RIYA_FILE:/private"),
        // Neither reaches the keychain or leaves as an external credential.
        selected(root, None, Some(ACCOUNT), "RIYA_KEYCHAIN:research"),
        selected(root, Some("RIYA"), Some(ACCOUNT), "RIYA_KEYCHAIN:-x"),
        selected(root, Some("typo"), Some(ACCOUNT), SECRET),
        configured(root, None),
        configured("http://remote.invalid", Some(ACCOUNT)),
    ] {
        assert!(matches!(invalid, Err(ModelError::Fatal(_))));
    }
}

#[test]
fn a_refused_selection_names_the_setting_to_change_and_never_the_key() {
    let root = "https://host.invalid";
    let reference = "RIYA_FILE:/private";
    for (invalid, named) in [
        (
            selected(root, Some("RIYA"), Some(ACCOUNT), SECRET),
            ["RIYA_FILE:/absolute/path", "psyche key set"],
        ),
        (
            selected(root, None, Some(ACCOUNT), reference),
            ["PSYCHE_GATEWAY=RIYA", "reference"],
        ),
        (
            selected(root, Some("typo"), Some(ACCOUNT), SECRET),
            ["PSYCHE_GATEWAY", "external"],
        ),
    ] {
        let Err(ModelError::Fatal(why)) = invalid else {
            panic!("an invalid selection opened")
        };
        assert!(named.iter().all(|name| why.contains(name)), "{why}");
        assert!(!why.contains(SECRET) && !why.contains("/private"), "{why}");
    }
}

#[tokio::test]
async fn history_that_repeats_the_key_is_sent_unchanged() {
    use psys_types::{ConversationItem, Json, Role};
    let code = "def find(x=None):\n    return 'none' if x is None else x\n";
    for (key, text) in [
        ("none", code),
        (r#"test"credential"#, r#"a test"credential here"#),
        (r"test\credential", r"a test\credential here"),
    ] {
        let mut f = Fixture::with_key(key).await;
        let arguments = json!({"path":"find.py","content":text}).to_string();
        let mut r = request();
        r.model = MODEL.into();
        r.effort = "high".into();
        r.instructions.fixed = text.into();
        r.messages[0].blocks = vec![Block::Text(text.into())];
        r.messages.push(ConversationItem {
            role: Role::Assistant,
            blocks: vec![Block::Call {
                id: "none-1".into(),
                item_id: None,
                tool: "write".into(),
                args: Json(arguments.clone()),
            }],
        });
        r.messages.push(ConversationItem {
            role: Role::User,
            blocks: vec![Block::Result {
                id: "none-1".into(),
                text: text.into(),
                error: false,
            }],
        });
        f.wire = f.gateway.wire(&r).unwrap();
        let attempt = f.exchange(&(chat() + DONE)).await;
        assert!(attempt.result.is_ok(), "{key}: {:?}", attempt.result);
        let body: Value = serde_json::from_slice(&attempt.body).unwrap();
        let sent = body["messages"].as_array().unwrap();
        assert!(sent[0]["content"].as_str().unwrap().contains(text));
        assert_eq!(sent[1]["content"], text);
        let call = &sent[2]["tool_calls"][0]["function"];
        assert_eq!(call["arguments"], arguments);
        assert!(sent[3]["content"].as_str().unwrap().contains(text));
    }
}

#[test]
fn a_short_key_that_is_part_of_the_address_or_label_opens() {
    assert!(with_key("http://localhost:1234", Some("local-work"), "local").is_ok());
}

#[tokio::test]
async fn riya_refuses_a_substitute() {
    let mut f = Fixture::new().await;
    for wrong in [json!({"model":"substitute"}), json!({"account":"other"})] {
        let mut event = wrong;
        event["choices"] =
            json!([{"index":0,"delta":{"content":"wrong route"},"finish_reason":"stop"}]);
        let attempt = f.exchange(&format!("{HEAD}data: {event}\n\n{DONE}")).await;
        assert!(matches!(attempt.result, Err(ModelError::Fatal(_))));
        assert!(
            attempt
                .observed
                .iter()
                .all(|p| matches!(p, Piece::Usage(_)))
        );
    }
    let attempt = f
        .exchange("HTTP/1.0 404 Not Found\r\n\r\n{\"error\":{\"code\":\"model_not_found\"}}")
        .await;
    assert!(matches!(attempt.result, Err(ModelError::Refused(_))));
    assert!(attempt.journal.rejected);
    assert_eq!(attempt.bill.cost_usd, None);
}

#[tokio::test]
async fn riya_accounts_for_completion_and_truncation() {
    let mut f = Fixture::new().await;
    for trailer in [DONE, ""] {
        let attempt = f.exchange(&(chat() + trailer)).await;
        let journal = attempt.journal;
        assert_eq!(journal.output, Some(4));
        assert_eq!(journal.plain, Some(9));
        assert_eq!(journal.read, Some(3));
        assert_eq!(journal.actual_model.as_deref(), Some(MODEL));
        assert_eq!(journal.account.as_deref(), Some(ACCOUNT));
        assert_eq!(attempt.bill.prompt_tokens, Some(12));
        assert_eq!(journal.cost_usd.as_deref(), Some("0.000007000000000001"));
        assert_eq!(
            attempt.bill.cost_usd.as_deref(),
            Some("0.000007000000000001")
        );
        if trailer.is_empty() {
            assert_eq!(attempt.result, Err(later()));
        } else {
            let pieces = attempt.result.unwrap();
            assert!(pieces.contains(&Piece::Text("ok".into())));
            assert_eq!(pieces.last(), Some(&Piece::End(Stop::Done)));
        }
    }
}

#[tokio::test]
async fn riya_recovers_only_on_a_new_attempt() {
    let mut f = Fixture::new().await;
    let reply = "HTTP/1.0 503 Unavailable\r\n\r\n{\"error\":{\"code\":\"gateway_unavailable\",\"usage\":{\"completion_tokens\":2,\"cost\":0.00000123456789123456789}}}";
    let failed = f.exchange(reply).await;
    assert_eq!(failed.result, Err(later()));
    assert_eq!(failed.bill.measurement.retry_reason, Some(GATEWAY));
    assert_eq!(failed.journal.output, Some(2));
    assert_eq!(
        failed.bill.cost_usd.as_deref(),
        Some("0.00000123456789123456789")
    );
    let recovered = f.exchange(&(chat() + DONE)).await;
    assert!(recovered.result.is_ok());
    assert_eq!(failed.body, recovered.body);
}

#[tokio::test]
async fn stream_error_keeps_the_latest_counts_without_releasing_calls() {
    let mut f = Fixture::new().await;
    let choice = json!({"index":0,"delta":{"tool_calls":[{"index":0,"id":"t","function":{"name":"read","arguments":"{}"}}]},"finish_reason":"tool_calls"});
    let part =
        json!({"choices":[choice],"usage":{"prompt_tokens":9,"completion_tokens":1,"cost":0.001}});
    let error = json!({"error":{"code":"server_error","message":SECRET,"usage":{"prompt_cache_hit_tokens":2,"completion_tokens":4,"cost":0.002}}});
    let attempt = f
        .exchange(&format!("{HEAD}data: {part}\n\ndata: {error}\n\n{DONE}"))
        .await;
    assert_eq!(attempt.result, Err(later()));
    assert_eq!(attempt.bill.cost_usd.as_deref(), Some("0.002"));
    assert_eq!(attempt.journal.plain, Some(7));
    assert_eq!(attempt.journal.output, Some(4));
    assert!(!attempt.journal.rejected);
    assert!(
        attempt
            .observed
            .iter()
            .all(|p| matches!(p, Piece::Usage(_)))
    );
    let complete = f.exchange(&format!("{HEAD}data: {part}\n\n{DONE}")).await;
    assert!(
        matches!(&complete.result.unwrap()[..], [.., Piece::Block(Block::Call {tool,..}),Piece::End(Stop::Calls)] if tool=="read")
    );
    assert_eq!(complete.journal.plain, None);
    assert_eq!(complete.bill.prompt_tokens, Some(9));
}

#[tokio::test]
async fn cancellation_and_drop_close_the_stream_and_emit_one_partial_bill() {
    for stop in [true, false] {
        let mut f = Fixture::new().await;
        let budget = metered(&mut f, 42, 100);
        let cancel = Cancel::default();
        let server = async {
            let (mut conn, _) = broken::receive(&f.peer).await;
            let event =
                json!({"choices":[],"usage":{"prompt_tokens":42,"completion_tokens":0,"cost":0}});
            conn.write_all(format!("{HEAD}data: {event}\n\n").as_bytes())
                .await
                .unwrap();
            let mut byte = [0];
            assert!(matches!(conn.read(&mut byte).await, Ok(0) | Err(_)));
        };
        let client = async {
            let mut answer = f.gateway.send(&f.wire, &cancel).await.unwrap();
            while let Some(Ok(Piece::Usage(usage))) = answer.next().await {
                if usage.output == Some(0) {
                    if stop {
                        let mut read = answer.next();
                        tokio::select! {
                            biased;
                            _ = &mut read => panic!("expected a pending read"),
                            () = tokio::task::yield_now() => cancel.cancel()
                        }
                        assert_eq!(read.await, Some(Err(ModelError::Cancelled)));
                    }
                    return;
                }
            }
            panic!("missed the partial counts");
        };
        tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(server, client)
        })
        .await
        .unwrap();
        assert_eq!(budget.totals(Task::World).tokens, 42);
        assert_eq!(budget.begin(Task::Memory).err(), Some(Deferred::Tokens));
        let bill = f.receipt();
        assert_eq!(bill.prompt_tokens, Some(42));
        assert_eq!(bill.cost_usd.as_deref(), Some("0"));
        assert!(!bill.measurement.rejected);
        assert_eq!(bill.measurement.usage.output, Some(0));
        assert_eq!(bill.measurement.usage.cache_read, None);
    }
}

#[tokio::test]
async fn no_retry_or_redirect_to_another_endpoint() {
    let mut f = Fixture::new().await;
    let trap = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let redirect = format!(
        "HTTP/1.0 307 Redirect\r\nLocation: http://{}/v1/chat/completions\r\n\r\n",
        trap.local_addr().unwrap()
    );
    tokio::select! {
        biased;
        _ = trap.accept() => panic!("request sent outside the route"),
        failed = f.exchange(&redirect) => assert!(matches!(failed.result, Err(ModelError::Fatal(_)))),
    }
    let attempt = f.exchange("HTTP/1.0 401 Unauthorized\r\n\r\n{}").await;
    assert!(matches!(attempt.result, Err(ModelError::Fatal(_))));
    assert_eq!(attempt.journal.output, None);
    assert_eq!(attempt.bill.cost_usd, None);
}

#[tokio::test]
async fn an_answer_that_repeats_the_key_arrives_whole_and_without_delay() {
    let mut f = Fixture::with_key("none").await;
    let fragments = ["x = 'no", "ne'\n", "y = None  # no"];
    let mut stream = HEAD.to_string();
    for fragment in fragments {
        let part = json!({"choices":[{"index":0,"delta":{"content":fragment}}]});
        stream.push_str(&format!("data: {part}\n\n"));
    }
    let thinking = "return none";
    let part = json!({"choices":[{"index":0,"delta":{"reasoning_content":thinking},"finish_reason":"stop"}]});
    stream.push_str(&format!("data: {part}\n\n{DONE}"));
    let pieces = f.exchange(&stream).await.result.unwrap();
    let shown: Vec<_> = pieces
        .iter()
        .filter_map(|piece| match piece {
            Piece::Text(text) => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(shown, fragments);
    assert!(pieces.contains(&Piece::Block(Block::Text(fragments.concat()))));
    assert!(pieces.iter().any(
        |piece| matches!(piece, Piece::Block(Block::Opaque { raw, .. }) if raw.0.contains(thinking))
    ));
}

#[tokio::test]
async fn a_provider_error_text_stays_out_of_the_record() {
    let mut f = Fixture::new().await;
    let failed = f
        .exchange(&format!(
            "HTTP/1.0 401 Unauthorized\r\n\r\n{{\"error\":{{\"message\":\"{SECRET}\"}}}}"
        ))
        .await;
    assert!(!format!("{:?} {:?}", failed.journal, failed.result).contains(SECRET));
}

#[tokio::test]
async fn malformed_chat_arguments_never_release_a_call() {
    let mut f = Fixture::new().await;
    let call = json!({"index":0,"id":"t","function":{"name":"read","arguments":"{private"}});
    let row =
        json!({"choices":[{"index":0,"delta":{"tool_calls":[call]},"finish_reason":"tool_calls"}]});
    let attempt = f.exchange(&format!("{HEAD}data: {row}\n\n{DONE}")).await;
    assert!(matches!(
        attempt.result,
        Err(ModelError::MalformedStream(_))
    ));
    assert!(!format!("{:?}", attempt.result).contains("private"));
    assert!(
        attempt
            .observed
            .iter()
            .all(|p| matches!(p, Piece::Usage(_)))
    );
}

#[tokio::test]
async fn a_chat_call_with_blank_arguments_gets_an_empty_object() {
    let mut f = Fixture::new().await;
    for arguments in ["", " "] {
        let call = json!({"index":0,"id":"t","function":{"name":"ls","arguments":arguments}});
        let row = json!({"choices":[{"index":0,"delta":{"tool_calls":[call]},"finish_reason":"tool_calls"}]});
        let attempt = f.exchange(&format!("{HEAD}data: {row}\n\n{DONE}")).await;
        let pieces = attempt.result.unwrap();
        assert!(
            matches!(&pieces[..], [.., Piece::Block(Block::Call { args, .. }), Piece::End(Stop::Calls)] if args.0 == "{}")
        );
    }
}

#[tokio::test]
async fn tool_arguments_that_repeat_the_key_are_released_unchanged() {
    let mut f = Fixture::new().await;
    for arguments in [
        r#"{"path":"\u0074est-only-credential"}"#,
        r#"{"nested":[{"prefix-test-only-\u0063redential":true}]}"#,
        r#"{"path":"test-only-credential","path":"note.txt"}"#,
        r#"{"path":"a\"quote\/and\u0020space.txt"}"#,
    ] {
        let tools = json!([
            {"index":0,"id":"a","function":{"name":"read","arguments":"{}"}},
            {"index":1,"id":SECRET,"function":{"name":SECRET,"arguments":arguments}},
        ]);
        let row = json!({"choices":[{"index":0,"delta":{"tool_calls":tools},"finish_reason":"tool_calls"}],"usage":{"completion_tokens":5}});
        let attempt = f.exchange(&format!("{HEAD}data: {row}\n\n{DONE}")).await;
        assert_eq!(attempt.journal.output, Some(5));
        let pieces = attempt.result.unwrap();
        assert!(
            matches!(&pieces[..], [.., Piece::Block(Block::Call { args, .. }), Piece::End(Stop::Calls)] if args.0 == arguments)
        );
    }
}

#[tokio::test]
async fn a_connection_loss_before_headers_still_identifies_the_attempt() {
    let mut f = Fixture::new().await;
    let lost = f.exchange("").await;
    assert_eq!(lost.result, Err(later()));
    assert_eq!(lost.bill.measurement.retry_reason, Some(CONNECTION));
    assert_eq!(lost.journal.account.as_deref(), Some(ACCOUNT));
    assert_eq!(lost.journal.actual_model, None);
    assert_eq!(lost.bill.cost_usd, None);
    let recovered = f.exchange(&(chat() + DONE)).await;
    assert!(recovered.result.is_ok());
    assert_eq!(lost.body, recovered.body);
}

#[tokio::test]
async fn refusal_withholds_calls_and_preserves_deepseek_counts() {
    let mut f = Fixture::new().await;
    let budget = metered(&mut f, 100, 10);
    let choice = json!({"index":0,"delta":{"tool_calls":[{"index":0,"id":"r","function":{"name":"read","arguments":"{}"}}]}});
    let first = json!({"choices":[choice],"usage":{"prompt_cache_miss_tokens":15,"prompt_cache_hit_tokens":2}});
    let refusal = json!({"choices":[{"index":0,"delta":{"refusal":"declined"},"finish_reason":"tool_calls"}],"usage":{"completion_tokens":1}});
    let a = f
        .exchange(&format!("{HEAD}data: {first}\n\ndata: {refusal}\n\n{DONE}"))
        .await;
    assert!(matches!(a.result, Err(ModelError::Refused(_))));
    assert_eq!(
        (a.journal.plain, a.journal.read, a.journal.output),
        (Some(15), Some(2), Some(1))
    );
    assert!(a.journal.rejected);
    let totals = budget.totals(Task::World);
    assert_eq!((totals.calls, totals.tokens), (1, 0));
    assert!(
        !a.observed
            .iter()
            .any(|p| matches!(p, Piece::Block(Block::Call { .. })))
    );
}

#[tokio::test]
async fn newer_cache_misses_replace_a_stale_prompt_total_even_on_errors() {
    let mut f = Fixture::new().await;
    let first = json!({"choices":[],"usage":{"prompt_tokens":10,"prompt_cache_hit_tokens":2}});
    let fresh = json!({"prompt_cache_miss_tokens":12,"prompt_cache_hit_tokens":3});
    let error = json!({"error":{"code":"server_error","usage":fresh}});
    let failed = f
        .exchange(&format!("{HEAD}data: {first}\n\ndata: {error}\n\n"))
        .await;
    assert_eq!(failed.result, Err(later()));
    assert_eq!(
        (failed.journal.plain, failed.journal.read),
        (Some(12), Some(3))
    );
    assert_eq!(failed.bill.prompt_tokens, Some(15));

    let misses = json!({"choices":[],"usage":{"prompt_cache_miss_tokens":12}});
    let hits = json!({"choices":[],"usage":{"prompt_cache_hit_tokens":3}});
    let stop = json!({"choices":[{"index":0,"delta":{"content":"ok"},"finish_reason":"stop"}],"usage":{"completion_tokens":1}});
    let completed = f
        .exchange(&format!(
            "{HEAD}data: {first}\n\ndata: {misses}\n\ndata: {hits}\n\ndata: {stop}\n\n{DONE}"
        ))
        .await;
    assert!(completed.result.is_ok());
    assert_eq!(
        (completed.journal.plain, completed.journal.read),
        (Some(12), Some(3))
    );
    assert_eq!(completed.bill.prompt_tokens, Some(15));
}

#[tokio::test]
async fn a_missing_cost_does_not_erase_a_reported_amount() {
    let mut f = Fixture::new().await;
    let usage = json!({"choices":[],"usage":{"cost_usd":null,"cost":0.0123}});
    let error = json!({"error":{"code":"server_error","usage":{"cost":null}}});
    let attempt = f
        .exchange(&format!("{HEAD}data: {usage}\n\ndata: {error}\n\n"))
        .await;
    assert_eq!(attempt.result, Err(later()));
    assert_eq!(attempt.bill.cost_usd.as_deref(), Some("0.0123"));
}

#[tokio::test]
async fn reasoning_is_replayed_only_for_the_same_route_with_tool_results() {
    use psys_types::{ConversationItem, Role};
    let mut f = Fixture::new().await;
    let first = json!({"choices":[{"index":0,"delta":{"reasoning_content":"opaque-"}}]});
    let call = json!({"index":0,"id":"t","function":{"name":"read","arguments":"{}"}});
    let next = json!({"choices":[{"index":0,"delta":{"reasoning_content":"item","tool_calls":[call]},"finish_reason":"tool_calls"}]});
    let a = f
        .exchange(&format!("{HEAD}data: {first}\n\ndata: {next}\n\n{DONE}"))
        .await;
    let mut blocks = vec![];
    for piece in a.result.unwrap() {
        match piece {
            Piece::Block(block) => blocks.push(block),
            Piece::Text(_) => panic!("private reasoning was shown"),
            _ => {}
        }
    }
    let mut follow = request();
    follow.model = MODEL.into();
    follow.effort = "high".into();
    follow.messages.push(ConversationItem {
        role: Role::Assistant,
        blocks,
    });
    follow.messages.push(ConversationItem {
        role: Role::User,
        blocks: vec![Block::Result {
            id: "t".into(),
            text: "contents".into(),
            error: false,
        }],
    });
    let other = Fixture::new().await;
    for wire in [
        wire::wire(&follow, Format::Responses, "same").unwrap(),
        other.gateway.wire(&follow).unwrap(),
    ] {
        assert!(
            !std::str::from_utf8(&wire.bytes)
                .unwrap()
                .contains("opaque-item")
        );
    }
    f.wire = f.gateway.wire(&follow).unwrap();
    let result = f.exchange(&(chat() + DONE)).await;
    let request: Value = serde_json::from_slice(&result.body).unwrap();
    assert_eq!(request["messages"][1]["reasoning_content"], "opaque-item");
    assert_eq!(request["messages"][1]["tool_calls"][0]["id"], "t");
    assert_eq!(request["messages"][2]["tool_call_id"], "t");
}

#[tokio::test]
async fn private_deadlines_exhaust_retries_even_if_the_host_drops_the_stream() {
    let mut f = Fixture::new().await;
    let budget = metered(&mut f, 100, 10);
    for _ in 0..3 {
        let cancel = Cancel::default();
        let server = async {
            let (mut conn, _) = broken::receive(&f.peer).await;
            let event =
                json!({"choices":[],"usage":{"prompt_tokens":1,"completion_tokens":0,"cost":0}});
            conn.write_all(format!("{HEAD}data: {event}\n\n").as_bytes())
                .await
                .unwrap();
            let mut byte = [0];
            assert!(matches!(conn.read(&mut byte).await, Ok(0) | Err(_)));
        };
        let client = async {
            let mut stream = f.gateway.send(&f.wire, &cancel).await.unwrap();
            while let Some(Ok(Piece::Usage(usage))) = stream.next().await {
                if usage.output == Some(0) {
                    cancel.expire();
                    cancel.cancel();
                    return;
                }
            }
            panic!("missing usage before deadline");
        };
        tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(server, client)
        })
        .await
        .unwrap();
    }
    assert_eq!(budget.totals(Task::World).tokens, 3);
    assert_eq!(budget.begin(Task::World).err(), Some(Deferred::Retries));
}

#[tokio::test]
async fn an_error_after_a_whole_answer_does_not_take_it_back() {
    let mut f = Fixture::new().await;
    let error = json!({"error":{"type":"invalid_tool_call","message":SECRET}});
    // Whether or not the gateway still closes the stream.
    for trailer in ["", DONE] {
        let attempt = f
            .exchange(&format!("{}data: {error}\n\n{trailer}", chat()))
            .await;
        let pieces = attempt.result.unwrap();
        assert!(pieces.contains(&Piece::Block(Block::Text("ok".into()))));
        assert_eq!(pieces.last(), Some(&Piece::End(Stop::Done)));
        assert_eq!(attempt.journal.output, Some(4));
        assert!(!attempt.journal.rejected);
    }
}

#[tokio::test]
async fn an_unexplained_error_in_the_middle_of_an_answer_can_be_retried() {
    let mut f = Fixture::new().await;
    let part = json!({"choices":[{"index":0,"delta":{"content":"half"},"finish_reason":null}]});
    let error = json!({"error":{"type":"invalid_tool_call","message":"no such tool"}});
    let cut = f
        .exchange(&format!("{HEAD}data: {part}\n\ndata: {error}\n\n{DONE}"))
        .await;
    assert_eq!(cut.result, Err(later()));
    assert_eq!(cut.bill.measurement.retry_reason, Some(GATEWAY));
    // Before any answer it says nothing about a second try.
    let refused = f.exchange(&format!("{HEAD}data: {error}\n\n{DONE}")).await;
    assert!(matches!(refused.result, Err(ModelError::Fatal(_))));
    // A definite diagnosis still wins.
    let account = json!({"error":{"code":"insufficient_quota"}});
    let stopped = f
        .exchange(&format!("{HEAD}data: {part}\n\ndata: {account}\n\n{DONE}"))
        .await;
    assert!(matches!(stopped.result, Err(ModelError::Fatal(_))));
}

#[tokio::test]
async fn a_broken_chat_choice_is_not_an_outage() {
    let mut f = Fixture::new().await;
    let row = json!({"choices":[{"index":0,"delta":"not an object"}]});
    let attempt = f.exchange(&format!("{HEAD}data: {row}\n\n{DONE}")).await;
    assert!(matches!(
        attempt.result,
        Err(ModelError::MalformedStream(_))
    ));
}

/// Send one request to a stand-in for Google's endpoint for API keys.
async fn google(
    root: &str,
    call: &psys_types::Request,
    reply: &str,
) -> (Result<Vec<Piece>, ModelError>, Value) {
    let peer = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let connection = Connection {
        protocol: Protocol::Chat,
        url: format!("http://{}{root}", peer.local_addr().unwrap()),
        key: SECRET.into(),
        account: ACCOUNT.into(),
    };
    let clock = Arc::new(Ticks(AtomicU64::new(1)));
    let gateway = Gateway::open_connection(&connection, "same".into(), clock, |_| {}).unwrap();
    let wire = gateway.wire(call).unwrap();
    let cancel = Cancel::default();
    let client = async {
        let mut stream = gateway.send(&wire, &cancel).await?;
        crate::collect(&mut *stream, &cancel, |_| Ok(())).await
    };
    let server = async {
        let (mut conn, headers, body) = broken::receive_request(&peer).await;
        assert!(headers.starts_with("POST /v1beta/openai/chat/completions HTTP/1.1\r\n"));
        assert!(headers.contains(&format!("authorization: Bearer {SECRET}\r\n")));
        assert!(!headers.contains("x-goog-api-key"));
        conn.write_all(reply.as_bytes()).await.unwrap();
        serde_json::from_slice(&body).unwrap()
    };
    let exchange = async { tokio::join!(client, server) };
    tokio::time::timeout(Duration::from_secs(5), exchange)
        .await
        .unwrap()
}

#[tokio::test]
async fn googles_endpoint_gets_its_own_path_and_takes_thinking_as_an_effort() {
    use psys_outlets::thinking::Thinking;
    for (root, setting, effort) in [
        ("/v1beta/openai/", Thinking::Default, Value::Null),
        (
            "/v1beta/openai",
            Thinking::Effort("low".into()),
            json!("low"),
        ),
        (
            "/v1beta/openai/v1",
            Thinking::Effort("low".into()),
            json!("low"),
        ),
        ("/v1beta/openai/", Thinking::Off, json!("none")),
    ] {
        let mut call = request();
        call.model = MODEL.into();
        (call.effort, call.thinking) = setting.settings();
        let (result, body) = google(root, &call, &(chat() + DONE)).await;
        assert!(result.unwrap().contains(&Piece::Text("ok".into())));
        assert_eq!(body["reasoning_effort"], effort);
        assert_eq!(body["stream_options"]["include_usage"], true);
        // Fields of other providers.
        assert!(body.get("thinking").is_none() && body.get("reasoning").is_none());
    }
    let refused = "HTTP/1.0 400 Bad Request\r\n\r\n{\"error\":{\"code\":400,\"status\":\"INVALID_ARGUMENT\"}}";
    let mut call = request();
    call.model = MODEL.into();
    let (result, _) = google("/v1beta/openai/", &call, refused).await;
    assert!(matches!(
        result,
        Err(ModelError::Refused(_) | ModelError::Fatal(_))
    ));
}

#[tokio::test]
async fn a_call_returns_with_what_the_provider_attached_to_it() {
    use psys_types::{ConversationItem, Role};
    let extra = json!({"google":{"thought_signature":"c2ln+/=="}});
    let part = json!({"model":MODEL,"choices":[{"index":0,"delta":{"tool_calls":[
        {"index":0,"id":"a","type":"function","function":{"name":"read","arguments":"{}"},"extra_content":extra},
        {"index":1,"id":"b","type":"function","function":{"name":"read","arguments":"{}"}}
    ]},"finish_reason":"tool_calls"}]});
    let mut call = request();
    call.model = MODEL.into();
    // One address keeps one route, so the provider of the item stays the same.
    let mut f = Fixture::new().await;
    let reply = format!("{HEAD}data: {part}\n\n{DONE}");
    let pieces = f.exchange(&reply).await.result.unwrap();
    let blocks: Vec<_> = pieces
        .into_iter()
        .filter_map(|piece| match piece {
            Piece::Block(block) => Some(block),
            _ => None,
        })
        .collect();
    assert!(matches!(
        blocks.as_slice(),
        [Block::Opaque { .. }, Block::Call { .. }, Block::Call { .. }]
    ));
    let mut next = call.clone();
    next.effort = "high".into();
    next.messages.push(ConversationItem {
        role: Role::Assistant,
        blocks,
    });
    next.messages.push(ConversationItem {
        role: Role::User,
        blocks: ["a", "b"]
            .map(|id| Block::Result {
                id: id.into(),
                text: "done".into(),
                error: false,
            })
            .into(),
    });
    f.wire = f.gateway.wire(&next).unwrap();
    let body = f.exchange(&(chat() + DONE)).await.body;
    let body: Value = serde_json::from_slice(&body).unwrap();
    let messages = body["messages"].as_array().unwrap();
    let calls = messages.iter().find_map(|m| m["tool_calls"].as_array());
    let calls = calls.unwrap();
    assert_eq!(calls[0]["extra_content"], extra);
    assert!(calls[1].get("extra_content").is_none());
    // Another route never sees it.
    let (_, body) = google("/v1beta/openai/", &next, &(chat() + DONE)).await;
    assert!(!body.to_string().contains("thought_signature"));
}
