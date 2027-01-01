// SPDX-License-Identifier: AGPL-3.0-only
//! The optional services with one key: CoralBricks for background work and both
//! of its tiers, and conversations on the OMP Pass. Local servers stand in for
//! both, so no account or provider is involved.
#[allow(dead_code)]
mod support;

use psys_mock_gateway::{MockGateway, Reply, Request};
use psys_model::{
    Clock,
    coralbricks::{Coral, STANDARD, VALUE},
};
use psys_outlets::{
    Cancel,
    delayed::{Delayed, DelayedError, DelayedWork, Progress, Ticket},
    model::{Model, ModelError, Piece, Request as Prompt},
    wire::{cache_key, delayed_cache_key},
};
use psys_types::{Affinity, At, Block, ConversationItem, Lane, Role};
use serde_json::{Value, json};
use std::{
    path::Path,
    process::{Command, Output},
    sync::Arc,
};

const CORAL: &str = "coral-secret-0001";
const PASS: &str = "pass-secret-0001";

struct Still;
impl Clock for Still {
    fn now(&self) -> At {
        At(7)
    }
}

fn coral(server: &MockGateway) -> Coral {
    Coral::new(CORAL, Some(&server.base_url())).ok().unwrap()
}

fn error(status: u16, code: &str) -> Reply {
    let body = json!({"error":{"message":"marker","type":"api_error","code":code}});
    Reply::Status(status, body.to_string())
}

fn chat(model: &Value, text: &str) -> Reply {
    let event = json!({"model":model,"choices":[{"index":0,"delta":{"content":text},
        "finish_reason":"stop"}],"usage":{"prompt_tokens":8,"completion_tokens":2}});
    Reply::Raw(format!("data: {event}\n\ndata: [DONE]\n\n"))
}

fn responses(text: &str) -> Reply {
    let event = json!({"type":"response.completed","response":{"output":[
        {"type":"message","role":"assistant","content":[{"type":"output_text","text":text}]}
    ]}});
    Reply::Raw(format!("data: {event}\n\n"))
}

fn prompt(model: &str, effort: &str) -> Prompt {
    let lane = Lane("main".into());
    Prompt {
        model: model.into(),
        effort: effort.into(),
        thinking: None,
        max_output: 1000,
        affinity: Affinity::Lane(lane.clone()),
        lane,
        tools: vec![],
        instructions: Default::default(),
        messages: vec![ConversationItem {
            role: Role::User,
            blocks: vec![Block::Text("hello".into())],
        }],
        shape: None,
    }
}

async fn ask(coral: &Coral, request: &Prompt) -> Result<String, ModelError> {
    let clock = Arc::new(Still);
    let gateway = coral.chat("same".into(), clock, |_| {}).unwrap();
    let wire = gateway.wire(request)?;
    let cancel = Cancel::default();
    let mut answer = gateway.send(&wire, &cancel).await?;
    let mut text = String::new();
    while let Some(piece) = answer.next().await {
        if let Piece::Text(part) = piece? {
            text.push_str(&part);
        }
    }
    Ok(text)
}

#[tokio::test]
async fn value_hears_that_thinking_is_off_and_gets_no_field_it_refuses() {
    let server = MockGateway::answering(|request| chat(&request.body["model"], "Hi."));
    let coral = coral(&server);
    for (effort, sent) in [
        ("none", json!("none")),
        ("low", json!("low")),
        ("high", json!("high")),
        ("", Value::Null),
    ] {
        assert_eq!(ask(&coral, &prompt(VALUE, effort)).await.unwrap(), "Hi.");
        let request = server.requests().pop().unwrap();
        assert!(request.path.ends_with("/v1/chat/completions"));
        assert_eq!(request.headers["authorization"], format!("Bearer {CORAL}"));
        assert_eq!(request.body["model"], VALUE);
        assert_eq!(request.body["reasoning_effort"], sent, "{effort:?}");
        for refused in ["thinking", "reasoning", "store"] {
            assert!(request.body.get(refused).is_none(), "{refused}");
        }
        // Requests with the same instructions share the provider's cache.
        assert_eq!(
            request.body["prompt_cache_key"],
            cache_key(&prompt(VALUE, effort))
        );
    }
    assert!(!coral.resting());
}

#[tokio::test]
async fn a_refusal_says_whether_to_wait_to_pay_or_to_go_elsewhere() {
    let busy = || {
        let body = json!({"error":{"message":"marker","code":"concurrency_limit"}});
        let wait = vec![("Retry-After".to_owned(), "3".to_owned())];
        Reply::Headed(429, wait, body.to_string())
    };
    let later = |after_ms| ModelError::Later { after_ms };
    // A full account frees a place soon, so the service is not left alone.
    let server = MockGateway::start(vec![busy()]);
    let account = coral(&server);
    let refused = ask(&account, &prompt(VALUE, "none")).await.unwrap_err();
    assert_eq!(refused, later(Some(3000)));
    assert!(!account.resting());

    let server = MockGateway::start(vec![error(503, "overloaded")]);
    let account = coral(&server);
    let refused = ask(&account, &prompt(VALUE, "none")).await.unwrap_err();
    assert_eq!(refused, later(None));
    assert!(account.clone().resting());

    let server = MockGateway::start(vec![error(429, "insufficient_credits")]);
    let account = coral(&server);
    let refused = ask(&account, &prompt(VALUE, "none")).await.unwrap_err();
    assert!(matches!(&refused, ModelError::Fatal(why) if !why.contains("marker")));
    assert!(account.resting());
    let gateway = account.chat("same".into(), Arc::new(Still), |_| {});
    let told = gateway.unwrap().diagnostic(&refused).unwrap().text;
    assert!(told.contains("no credits left"), "{told}");
}

fn work() -> DelayedWork {
    DelayedWork {
        model: STANDARD.into(),
        instructions: "Answer in one line.".into(),
        input: "What grows in the orchard?".into(),
        effort: "none".into(),
        max_output: 2000,
    }
}

#[tokio::test]
async fn flex_takes_work_shows_it_and_forgets_it() {
    let mut looked = 0;
    let server = MockGateway::answering(move |request| {
        let at =
            |status: &str| Reply::Status(200, json!({"id":"resp_1","status":status}).to_string());
        match (request.method.as_str(), request.path.as_str()) {
            ("POST", "/v1/responses") => at("queued"),
            ("GET", "/v1/responses/resp_1") => {
                looked += 1;
                match looked {
                    1 => at("queued"),
                    2 => at("in_progress"),
                    _ => Reply::Status(
                        200,
                        json!({"id":"resp_1","status":"completed",
                        "model":STANDARD,
                        "output":[
                            {"type":"reasoning","content":[{"type":"reasoning_text","text":"hm"}]},
                            {"type":"message","role":"assistant","content":[
                                {"type":"output_text","text":"Plums."}]}],
                        "usage":{"input_tokens":30,"output_tokens":4,
                            "input_tokens_details":{"cached_tokens":10}}})
                        .to_string(),
                    ),
                }
            }
            ("DELETE", "/v1/responses/resp_1") => Reply::Status(200, "{}".into()),
            _ => error(404, "not_found"),
        }
    });
    let flex = coral(&server).flex().unwrap();
    let cancel = Cancel::default();
    let ticket = flex.submit(&work(), &cancel).await.unwrap();
    assert_eq!(ticket, Ticket("resp_1".into()));
    let sent = &server.requests()[0];
    assert_eq!(sent.headers["authorization"], format!("Bearer {CORAL}"));
    // `store` has to stay out, whatever its value.
    assert_eq!(
        sent.body,
        json!({"model":STANDARD,"instructions":"Answer in one line.",
            "input":"What grows in the orchard?","max_output_tokens":2000,
            "reasoning":{"effort":"none"},"background":true,"service_tier":"flex",
            "prompt_cache_key":delayed_cache_key(&work())})
    );
    let other = DelayedWork {
        input: "Another question.".into(),
        ..work()
    };
    assert_eq!(delayed_cache_key(&other), delayed_cache_key(&work()));

    for waiting in [Progress::Queued, Progress::Running] {
        let now = flex.look(&ticket, &cancel).await.unwrap();
        assert!(!now.ended());
        assert_eq!(now, waiting);
    }
    let done = flex.look(&ticket, &cancel).await.unwrap();
    let Progress::Done { text, usage } = &done else {
        panic!("{done:?}");
    };
    assert!(done.ended());
    assert_eq!(text, "Plums.");
    assert_eq!(
        (usage.input, usage.cache_read, usage.output),
        (Some(20), Some(10), Some(4))
    );
    flex.forget(&ticket, &cancel).await.unwrap();
    let gone = Ticket("resp_2".into());
    assert_eq!(flex.look(&gone, &cancel).await, Err(DelayedError::Gone));
    // Somebody else may have deleted it first.
    flex.forget(&gone, &cancel).await.unwrap();
}

#[tokio::test]
async fn cancelled_flex_work_ends_as_the_service_says() {
    let server = MockGateway::answering(|request| {
        let at = |status: &str| Reply::Status(200, json!({"id":"a","status":status}).to_string());
        match (request.method.as_str(), request.path.as_str()) {
            ("POST", "/v1/responses/one/cancel") => at("cancelled"),
            // This reply does not say how the work stands.
            ("POST", "/v1/responses/two/cancel") => Reply::Status(200, "{}".into()),
            ("GET", "/v1/responses/two") => at("in_progress"),
            ("GET", "/v1/responses/late") => Reply::Status(
                200,
                json!({"status":"failed",
                "error":{"code":"queue_deadline_exceeded","message":"marker"}})
                .to_string(),
            ),
            _ => error(500, "internal_error"),
        }
    });
    let flex = coral(&server).flex().unwrap();
    let cancel = Cancel::default();
    let ticket = |name: &str| Ticket(name.into());
    let stopped = flex.cancel(&ticket("one"), &cancel).await;
    assert_eq!(stopped, Ok(Progress::Cancelled));
    let running = flex.cancel(&ticket("two"), &cancel).await;
    assert_eq!(running, Ok(Progress::Running));
    let late = flex.look(&ticket("late"), &cancel).await.unwrap();
    assert!(late.ended());
    assert!(matches!(late, Progress::Failed { code, .. } if code == "queue_deadline_exceeded"));
    // A ticket can never lead to another address.
    let asked = server.requests().len();
    for name in ["", "../models", "a?b", "a/b"] {
        let refused = flex.look(&ticket(name), &cancel).await;
        assert_eq!(refused, Err(DelayedError::Gone), "{name:?}");
    }
    assert_eq!(server.requests().len(), asked);
}

#[tokio::test]
async fn flex_work_without_an_answer_is_never_sent_again_by_itself() {
    let cancel = Cancel::default();
    for (reply, expected) in [
        (Reply::Gone, DelayedError::Unknown),
        (error(500, "internal_error"), DelayedError::Unknown),
        // Accepted without a name that anybody could ask for.
        (Reply::Status(200, "{}".into()), DelayedError::Unknown),
        (
            error(503, "flex_unavailable"),
            DelayedError::Later { after_ms: None },
        ),
        (
            error(429, "concurrency_limit"),
            DelayedError::Later {
                after_ms: Some(2000),
            },
        ),
        (
            error(403, "flex_not_enabled"),
            DelayedError::Refused("Flex is not enabled for this CoralBricks account."),
        ),
        (
            error(429, "insufficient_credits"),
            DelayedError::Refused("CoralBricks has no credits left."),
        ),
        (
            error(400, "unsupported_parameter"),
            DelayedError::Refused("CoralBricks refused this request."),
        ),
    ] {
        let server = MockGateway::start(vec![reply]);
        let flex = coral(&server).flex().unwrap();
        assert_eq!(flex.submit(&work(), &cancel).await, Err(expected));
        assert_eq!(server.requests().len(), 1);
    }
    let server = MockGateway::start(vec![]);
    let flex = coral(&server).flex().unwrap();
    let stopped = Cancel::default();
    stopped.cancel();
    let refused = flex.submit(&work(), &stopped).await;
    assert_eq!(refused, Err(DelayedError::Cancelled));
    assert!(server.requests().is_empty());
}

fn command(root: &Path, args: &[&str]) -> Command {
    let work = root.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let mut command = support::binary();
    command
        .current_dir(work)
        .env("HOME", root)
        .env("PSYCHE_HOME", root.join("psyche"))
        .arg("run")
        .args(args);
    command
}

fn on_coral(command: &mut Command, server: &MockGateway) {
    command
        .env("PSYCHE_KEY_CORALBRICKS", CORAL)
        .env("CORALBRICKS_BASE_URL", server.base_url());
}

fn on_pass(command: &mut Command, server: &MockGateway) {
    command
        .env("STENCIL_API_KEY", PASS)
        .env("STENCIL_CLOUD_URL", server.base_url());
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// A conversation on a gateway of the person's own, whose background model is
/// not chosen. Returns what the second of two conversations asked both servers.
fn background(service: impl Fn(&Request) -> Reply + Send + 'static) -> [Vec<Request>; 2] {
    let root = tempfile::tempdir().unwrap();
    let usual = MockGateway::answering(|request| {
        let drawing = request.body["model"] != "fixture";
        responses(if drawing { r#"{"claims":[]}"# } else { "DONE" })
    });
    let bricks = MockGateway::answering(service);
    let run = |args: &[&str]| {
        let mut command = command(root.path(), &["--model", "fixture"]);
        on_coral(&mut command, &bricks);
        let output = command
            .env("PSYCHE_FORMAT", "openai-responses")
            .env("ICARUS_BASE_URL", usual.base_url())
            .env("ICARUS_API_KEY", "local")
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(!stderr(&output).contains(CORAL));
        stderr(&output)
    };
    run(&[
        "--session",
        "seed",
        "--engines",
        "none",
        "My orchard is in Bristol.",
    ]);
    assert!(bricks.requests().is_empty());
    let told = run(&[
        "--session",
        "next",
        "--engines",
        "moirai",
        "--wait-engines",
        "Hello",
    ]);
    let asked = usual.requests();
    let spare = asked
        .iter()
        .any(|request| request.body["model"] != "fixture");
    let notices = told.matches("CoralBricks does not answer now").count();
    assert_eq!(notices, usize::from(spare), "{told}");
    [bricks.requests(), asked]
}

#[test]
fn background_work_goes_to_value_and_the_conversation_stays() {
    let [bricks, usual] = background(|request| chat(&request.body["model"], r#"{"claims":[]}"#));
    assert!(!bricks.is_empty());
    for request in &bricks {
        assert_eq!(request.body["model"], VALUE);
        assert!(request.body.get("store").is_none());
    }
    // Extraction turns thinking off, which this service has to hear.
    assert!(
        bricks
            .iter()
            .any(|request| request.body["reasoning_effort"] == "none")
    );
    for request in &usual {
        assert_eq!(request.body["model"], "fixture");
    }
}

#[test]
fn the_usual_background_model_answers_while_value_is_away() {
    for (status, code) in [(429, "insufficient_credits"), (503, "overloaded")] {
        let [bricks, usual] = background(move |_| error(status, code));
        assert!(!bricks.is_empty(), "{code}");
        let spare = |request: &&Request| request.body["model"] == "deepseek-flash-latest";
        assert!(usual.iter().any(|request| spare(&request)), "{code}");
    }
}

#[test]
fn a_conversation_runs_on_each_writing_model_of_the_pass() {
    let pass = MockGateway::answering(|request| chat(&request.body["model"], "From the pass."));
    let bricks = MockGateway::start(vec![]);
    let run = |gateway: Option<&str>, args: &[&str]| {
        let root = tempfile::tempdir().unwrap();
        let mut command = command(root.path(), args);
        on_pass(&mut command, &pass);
        on_coral(&mut command, &bricks);
        command.envs(gateway.map(|name| ("PSYCHE_GATEWAY", name)));
        let output = command.args(["--engines", "none", "Hello"]).output();
        let output = output.unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stdout).contains("From the pass."));
        // The pass also reads the answer once it is out.
        let mut asked = pass.requests();
        asked.retain(|request| request.path.ends_with("/v1/chat/completions"));
        let asked = asked.pop().unwrap();
        assert_eq!(asked.headers["authorization"], format!("Bearer {PASS}"));
        asked.body["model"].as_str().unwrap().to_owned()
    };
    for (asked, model) in [
        (
            "deepseek/deepseek-v4.1-flash",
            "deepseek/deepseek-v4.1-flash",
        ),
        // Both services have this one, and a conversation prefers the pass.
        ("deepseek-v4.1-flash", "deepseek/deepseek-v4.1-flash"),
        ("zai/glm-5.4", "zai/glm-5.4"),
        ("muse-glimmer-1.5", "meta/muse-glimmer-1.5"),
    ] {
        for gateway in [None, Some("omp-pass")] {
            assert_eq!(run(gateway, &["--model", asked]), model, "{gateway:?}");
        }
    }
    // Nobody is signed in and nothing is set but the keys.
    for gateway in [None, Some("omp-pass")] {
        assert_eq!(run(gateway, &[]), "deepseek/deepseek-v4.1-flash");
    }
    assert!(bricks.requests().is_empty());
}

#[test]
fn a_conversation_at_its_limit_stops_and_never_changes_its_model() {
    let root = tempfile::tempdir().unwrap();
    let wait = vec![("Retry-After".to_owned(), "7200".to_owned())];
    let limit = json!({"error":{"type":"rate_limited","message":"marker"}}).to_string();
    let pass = MockGateway::answering(move |_| Reply::Headed(429, wait.clone(), limit.clone()));
    let bricks = MockGateway::answering(|request| chat(&request.body["model"], "Not me."));
    let mut command = command(root.path(), &["--model", "deepseek-v4.1-flash"]);
    on_pass(&mut command, &pass);
    on_coral(&mut command, &bricks);
    let output = command
        .args(["--engines", "none", "Hello"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let told = stderr(&output);
    assert!(
        told.contains("usage limit of this model service is reached"),
        "{told}"
    );
    assert!(told.contains("Psyche does not change the model"), "{told}");
    assert!(!told.contains("marker") && !told.contains(PASS));
    assert_eq!(pass.requests().len(), 1);
    assert!(bricks.requests().is_empty());
}

#[test]
fn a_shell_command_never_sees_the_keys_of_the_services() {
    let root = tempfile::tempdir().unwrap();
    let mut asked = 0;
    let bricks = MockGateway::start(vec![]);
    let pass = MockGateway::answering(move |request| {
        asked += 1;
        if asked > 1 {
            return chat(&request.body["model"], "DONE");
        }
        let args = json!({"command":"echo ran; env"});
        Reply::Calls(vec![("call_1".into(), "shell".into(), args)])
    });
    let mut command = command(root.path(), &["--model", "glm-5.4"]);
    on_pass(&mut command, &pass);
    on_coral(&mut command, &bricks);
    let output = command
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("CORALBRICKS_API_KEY", CORAL)
        .env("PROJECT_SETTING", "kept")
        .args(["--engines", "none", "--allow", "all", "Show it"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let seen = pass.requests()[1].body["messages"].to_string();
    assert!(
        seen.contains("ran") && seen.contains("PROJECT_SETTING=kept"),
        "{seen}"
    );
    for hidden in [CORAL, PASS, "CORALBRICKS_", "STENCIL_"] {
        assert!(!seen.contains(hidden), "{hidden} in {seen}");
    }
}
