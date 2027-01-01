// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::{Gateway, Provider, SignIn, Subscription, live::Cutoff, subscription_diagnostic};
use psys_outlets::model::Model;
use psys_outlets::{model::Diagnostic, usage::Measurement};
use psys_types::{
    Affinity, Block, CHATGPT_STATE, Cancel, ConversationItem, Instructions, Json, Lane, ModelError,
    Piece, Request, Role, Stop, Tool, Wire,
};

/// These tests use the real clock, like the slots they share.
fn now() -> u64 {
    crate::live::subscription::clock::now() / 1000
}

fn usage(percent: u64) -> Reply {
    ok(json!({"rate_limit":{
        "allowed": true, "limit_reached": false,
        "primary_window": {"used_percent": percent, "reset_at": now() + 5000},
    }, "credits": {"has_credits": false, "unlimited": false}}))
}

fn stream(events: &[Value]) -> String {
    events.iter().map(|e| format!("data: {e}\n\n")).collect()
}

/// The subscription endpoint finishes items first and then omits the output.
fn answer() -> Reply {
    let events = [
        json!({"type":"response.output_text.delta","delta":"hi"}),
        json!({"type":"response.output_item.done","item":{"type":"reasoning","id":"rs_1","summary":[],"encrypted_content":"sealed"}}),
        json!({"type":"response.output_item.done","item":{"type":"message","id":"msg_1","role":"assistant","status":"completed","content":[{"type":"output_text","text":"hi"}]}}),
        json!({"type":"response.output_item.done","item":{"type":"function_call","id":"fc_1","call_id":"call_1","name":"look","arguments":"{\"q\":1}"}}),
        json!({"type":"response.completed","response":{"status":"completed","output":[],"usage":{"input_tokens":10,"input_tokens_details":{"cached_tokens":4},"output_tokens":3}}}),
    ];
    status(
        &format!(
            "200 OK\r\nContent-Type: text/event-stream\r\nx-codex-primary-used-percent: 42\r\nx-codex-primary-reset-at: {}",
            now() + 5000
        ),
        stream(&events),
    )
}

fn request() -> Request {
    let lane = Lane("test".into());
    Request {
        model: "gpt-6.2-sol".into(),
        thinking: None,
        effort: "high".into(),
        max_output: 256,
        affinity: Affinity::Lane(lane.clone()),
        lane,
        tools: vec![Tool {
            name: "look".into(),
            about: "Look something up.".into(),
            schema: Json(r#"{"type":"object"}"#.into()),
        }],
        instructions: Instructions {
            fixed: "Be brief.".into(),
            session: "Today is quiet.".into(),
        },
        messages: vec![ConversationItem {
            role: Role::User,
            blocks: vec![Block::Text("start".into())],
        }],
        shape: None,
    }
}

type Log = Arc<Mutex<Vec<Measurement>>>;
struct Setup {
    gateway: Gateway,
    settings: Subscription,
    log: Log,
    folder: tempfile::TempDir,
}

fn access(name: &str) -> String {
    token(
        &format!("{name}-token"),
        &format!("{name}-account"),
        now() + 99_999,
    )
}

/// Sign in to every named account and prefer them in this order.
fn setup(server: &Server, names: &[&str]) -> Setup {
    let folder = tempfile::tempdir().unwrap();
    let sign_in = |name: &&str| {
        let file = slot(
            folder.path(),
            name,
            &access(name),
            &format!("{name}-account"),
        );
        SignIn {
            account: (*name).into(),
            directory: file.parent().map(Into::into),
            managed: true,
        }
    };
    let settings = Subscription {
        provider: Provider::ChatGpt,
        sign_ins: names.iter().map(sign_in).collect(),
        pin: None,
        order: names.iter().map(|name| (*name).into()).collect(),
        program: None,
        state: Some(folder.path().join("state")),
        oauth: None,
        cutoff: Default::default(),
    };
    let log = Log::default();
    let gateway = open(&settings, server, &log);
    Setup {
        gateway,
        settings,
        log,
        folder,
    }
}

/// Leave accounts that could pay at this percentage, as an owner can choose.
fn cut_off(setup: &mut Setup, server: &Server, percent: Option<f64>) {
    setup.settings.cutoff = percent.and_then(Cutoff::percent);
    setup.gateway = open(&setup.settings, server, &setup.log);
}

fn open(settings: &Subscription, server: &Server, log: &Log) -> Gateway {
    let lane = Direct::open(settings, &server.endpoints()).unwrap();
    let sink = log.clone();
    Gateway::direct(lane, Fixed::new(), move |m| sink.lock().unwrap().push(m))
}

async fn send(gateway: &Gateway, wire: &Wire) -> Result<Vec<Piece>, ModelError> {
    let cancel = Cancel::default();
    let mut stream = gateway.send(wire, &cancel).await?;
    let mut pieces = Vec::new();
    while let Some(piece) = stream.next().await {
        pieces.push(piece?);
    }
    Ok(pieces)
}

async fn ask(gateway: &Gateway) -> Result<Vec<Piece>, ModelError> {
    send(gateway, &gateway.wire(&request()).unwrap()).await
}

fn from(seen: &Seen, name: &str) -> bool {
    seen.header("chatgpt-account-id") == Some(&format!("{name}-account"))
}

fn limit(extra: Value) -> Reply {
    let mut error =
        json!({"type":"usage_limit_reached","message":"leaked-detail","resets_at":now() + 300});
    for (key, value) in extra.as_object().unwrap() {
        error[key] = value.clone();
    }
    status("429 Too Many Requests", json!({"error": error}))
}

/// The accounts that received a model request, in order.
fn asked(server: &Server) -> Vec<String> {
    let requests = server.to("/codex/responses");
    let account = |seen: &Seen| {
        let account = seen.header("chatgpt-account-id").unwrap();
        account.strip_suffix("-account").unwrap().to_owned()
    };
    requests.iter().map(account).collect()
}

fn stopped(result: Result<Vec<Piece>, ModelError>) -> Diagnostic {
    let Err(ModelError::Fatal(reason)) = result else {
        panic!("not stopped: {result:?}");
    };
    subscription_diagnostic(&reason).expect("a fixed text")
}

#[tokio::test]
async fn a_subscription_request_goes_straight_to_responses_as_psyche() {
    let server = Server::start(|seen| match seen.path.as_str() {
        "/wham/usage" => usage(10),
        _ => answer(),
    })
    .await;
    let setup = setup(&server, &["one"]);
    let wire = setup.gateway.wire(&request()).unwrap();
    let pieces = send(&setup.gateway, &wire).await.unwrap();

    let sent = server.to("/codex/responses").remove(0);
    let account = "one-account";
    assert!(
        sent.header("authorization")
            .unwrap()
            .starts_with("Bearer eyJ")
    );
    for (name, value) in [
        ("chatgpt-account-id", account),
        ("originator", "psyche"),
        ("user-agent", USER_AGENT),
        ("session-id", "same"),
    ] {
        assert_eq!(sent.header(name), Some(value), "{name}");
    }
    assert_eq!(sent.body.as_bytes(), wire.bytes);
    let body = sent.json();
    assert_eq!(body["store"], false);
    assert_eq!(body["instructions"], "");
    assert_eq!(body["max_output_tokens"], 256);
    assert_eq!(body["input"][0]["role"], "developer");
    assert_eq!(
        body["input"][0]["content"][0]["text"],
        "Be brief.\n\nToday is quiet."
    );
    assert_eq!(body["input"][1]["role"], "user");
    assert!(body["prompt_cache_key"].as_str().unwrap().len() <= 64);

    let blocks: Vec<_> = pieces
        .iter()
        .filter_map(|piece| match piece {
            Piece::Block(block) => Some(block.clone()),
            _ => None,
        })
        .collect();
    assert!(matches!(&blocks[0], Block::Opaque { provider, raw, .. }
        if provider.starts_with(CHATGPT_STATE) && raw.0.contains("sealed")));
    assert!(matches!(&blocks[1], Block::Opaque { provider, raw, .. }
        if provider == "openai-responses" && !raw.0.contains("msg_1")));
    assert!(matches!(&blocks[2], Block::Call { id, item_id: None, .. } if id == "call_1"));
    assert_eq!(pieces.last(), Some(&Piece::End(Stop::Calls)));
    let log = setup.log.lock().unwrap();
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].usage.account.as_deref(), Some("one"));
    assert_eq!(log[0].usage.cache_read, Some(4));
    assert_eq!(
        (log[0].usage.input, log[0].usage.output),
        (Some(6), Some(3))
    );
    // Reply headers replace the earlier reading.
    assert_eq!(setup.settings.standings()[0].used, Some(0.42));
}

#[tokio::test]
async fn the_configured_output_limit_reaches_every_account() {
    let server = Server::start(|seen| match seen.path.as_str() {
        "/wham/usage" => usage(10),
        _ if from(seen, "one") => limit(json!({})),
        _ => answer(),
    })
    .await;
    let setup = setup(&server, &["one", "two"]);
    let mut request = request();
    request.max_output = 32_768;
    let wire = setup.gateway.wire(&request).unwrap();
    send(&setup.gateway, &wire).await.unwrap();

    assert_eq!(asked(&server), ["one", "two"]);
    for sent in server.to("/codex/responses") {
        assert_eq!(sent.json()["max_output_tokens"], 32_768);
    }
}

#[tokio::test]
async fn history_keeps_its_prefix_and_reasoning_stays_with_its_account() {
    let server = Server::start(|_| usage(10)).await;
    let setup = setup(&server, &["one"]);
    let first = setup.gateway.wire(&request()).unwrap();
    let body: Value = serde_json::from_slice(&first.bytes).unwrap();
    let key = body["prompt_cache_key"].as_str().unwrap();
    let tag = key.split_once('-').unwrap().1.to_owned();
    let opaque = |provider: &str, raw: Value| Block::Opaque {
        provider: provider.into(),
        model: "gpt-6.2-sol".into(),
        raw: Json(raw.to_string()),
    };
    let mut request = request();
    request.messages.push(ConversationItem {
        role: Role::Assistant,
        blocks: vec![
            opaque(&format!("{CHATGPT_STATE}{tag}"), json!({"type":"reasoning","encrypted_content":"mine"})),
            opaque(&format!("{CHATGPT_STATE}other"), json!({"type":"reasoning","encrypted_content":"theirs"})),
            opaque("openai-responses", json!({"type":"reasoning","encrypted_content":"api-key"})),
            opaque("openai-responses", json!({"type":"message","id":"msg_1","role":"assistant","content":[{"type":"output_text","text":"kept"}]})),
            Block::Text("plain".into()),
        ],
    });
    let second = setup.gateway.wire(&request).unwrap();
    assert!(first.is_continued_by(&second));
    let body: Value = serde_json::from_slice(&second.bytes).unwrap();
    assert_eq!(body["prompt_cache_key"], key);
    let text = body.to_string();
    assert!(text.contains("mine") && text.contains("kept"));
    for gone in ["theirs", "api-key", "msg_1"] {
        assert!(!text.contains(gone), "{gone}");
    }
    let last = body["input"].as_array().unwrap().last().unwrap();
    assert_eq!(last["content"][0]["type"], "output_text");
}

#[tokio::test]
async fn a_used_up_sign_in_hands_over_without_its_private_reasoning() {
    let server = Server::start(|seen| match seen.path.as_str() {
        "/wham/usage" => usage(10),
        _ if from(seen, "one") && seen.body.contains("sealed") => limit(json!({})),
        _ => answer(),
    })
    .await;
    let setup = setup(&server, &["one", "two"]);
    let answered = ask(&setup.gateway).await.unwrap();
    let mut next = request();
    next.messages.push(ConversationItem {
        role: Role::Assistant,
        blocks: answered
            .into_iter()
            .filter_map(|piece| match piece {
                Piece::Block(block) => Some(block),
                _ => None,
            })
            .collect(),
    });
    let wire = setup.gateway.wire(&next).unwrap();
    assert!(send(&setup.gateway, &wire).await.is_ok());
    assert_eq!(asked(&server), ["one", "one", "two"]);
    let sent = server.to("/codex/responses");
    assert!(sent[1].body.contains("sealed"));
    assert!(!sent[2].body.contains("sealed") && sent[2].body.contains("call_1"));
    assert_ne!(
        sent[1].json()["prompt_cache_key"],
        sent[2].json()["prompt_cache_key"]
    );
    assert_eq!(
        setup.log.lock().unwrap()[1].usage.account.as_deref(),
        Some("two")
    );
    // The conversation now stays on the second sign-in.
    assert!(ask(&setup.gateway).await.is_ok());
    assert_eq!(asked(&server).last().unwrap(), "two");
}

#[tokio::test]
async fn every_used_up_sign_in_stops_the_request_and_later_processes() {
    let server = Server::start(|seen| match seen.path.as_str() {
        "/wham/usage" => usage(10),
        _ => limit(json!({})),
    })
    .await;
    let setup = setup(&server, &["one", "two"]);
    let stop = stopped(ask(&setup.gateway).await);
    assert!(stop.text.contains("reached its limit"));
    assert!(stop.resumes.is_some());
    let reopened = open(&setup.settings, &server, &setup.log);
    assert_eq!(stopped(ask(&reopened).await), stop);
    assert_eq!(asked(&server), ["one", "two"]);
    let state = setup.folder.path().join("state");
    for file in fs::read_dir(state).unwrap() {
        let text = fs::read_to_string(file.unwrap().path()).unwrap();
        for secret in ["eyJ", "refresh", "leaked", "-account"] {
            assert!(!text.contains(secret), "{secret}");
        }
    }
}

#[tokio::test]
async fn a_limit_on_one_model_leaves_the_others_open() {
    for limited in [
        status(
            "429 Too Many Requests\r\nx-codex-active-limit: codex_other",
            json!({"error":{"type":"usage_limit_reached","resets_at":now() + 300}}),
        ),
        limit(json!({"type":"usage_not_included"})),
        status(
            "200 OK\r\nContent-Type: text/event-stream\r\nx-codex-active-limit: codex_other",
            stream(&[json!({"type":"response.failed","response":{"error":{
                "type":"usage_limit_reached","resets_at":now() + 300}}})]),
        ),
    ] {
        let server = Server::start(move |seen| match seen.path.as_str() {
            "/wham/usage" => usage(10),
            _ if seen.body.contains("gpt-6.2-sol") => limited.clone(),
            _ => answer(),
        })
        .await;
        let setup = setup(&server, &["one"]);
        stopped(ask(&setup.gateway).await);
        let mut other = request();
        other.model = "gpt-6-luna".into();
        let wire = setup.gateway.wire(&other).unwrap();
        assert!(send(&setup.gateway, &wire).await.is_ok());
        stopped(ask(&setup.gateway).await);
        assert_eq!(server.count("/codex/responses"), 2);
    }
}

#[tokio::test]
async fn a_cutoff_on_the_allowance_of_one_model_leaves_the_others_open() {
    let server = Server::start(|seen| match seen.path.as_str() {
        "/wham/usage" => usage(10),
        _ if seen.body.contains("gpt-6.2-sol") => status(
            "200 OK\r\nContent-Type: text/event-stream\r\nx-codex-active-limit: codex_other\r\nx-codex-primary-used-percent: 20\r\nx-codex-other-primary-used-percent: 98",
            stream(&[json!({"type":"response.completed","response":{"status":"completed","output":[]}})]),
        ),
        _ => answer(),
    })
    .await;
    let mut setup = setup(&server, &["one"]);
    for _ in 0..2 {
        let _ = ask(&setup.gateway).await;
    }
    // Nothing stops the next request until the owner says so.
    assert_eq!(server.count("/codex/responses"), 2);
    cut_off(&mut setup, &server, Some(98.0));
    stopped(ask(&setup.gateway).await);
    let mut other = request();
    other.model = "gpt-6-luna".into();
    let wire = setup.gateway.wire(&other).unwrap();
    assert!(send(&setup.gateway, &wire).await.is_ok());
    assert_eq!(server.count("/codex/responses"), 3);
}

#[tokio::test]
async fn only_a_cutoff_checks_a_separate_allowance_before_credits_could_pay() {
    // The name, its use, whether credits exist, then which models may go on.
    for (name, percent, credits, sol, luna) in [
        ("GPT-6.2-Sol", 98, true, false, true),
        ("GPT-6.2-Sol", 98, false, true, true),
        ("GPT-6.2-Sol", 100, false, false, true),
        ("codex_other", 98, true, false, false),
        ("codex_other", 40, true, true, true),
        ("codex_other", 100, false, true, true),
    ] {
        let server = Server::start(move |seen| match seen.path.as_str() {
            "/wham/usage" => ok(json!({
                "rate_limit":{"allowed":true,"limit_reached":false,
                    "primary_window":{"used_percent":10,"reset_at":now() + 5000}},
                "additional_rate_limits":[{"limit_name":name,"metered_feature":"codex_x",
                    "rate_limit":{"allowed":percent < 100,"limit_reached":percent == 100,
                        "primary_window":{"used_percent":percent,"reset_at":now() + 9000}}}],
                "credits":{"has_credits":credits,"unlimited":false}
            })),
            _ => answer(),
        })
        .await;
        let mut setup = setup(&server, &["one"]);
        // Answers report the shared plan only, so the cutoff reads first.
        for (cutoff, model, open) in [
            (Some(98.0), "gpt-6.2-sol", sol),
            (Some(98.0), "gpt-6-luna", luna),
            (None, "gpt-6.2-sol", true),
            (None, "gpt-6-luna", true),
        ] {
            let state = setup.folder.path().join(format!("{model} {cutoff:?}"));
            setup.settings.state = Some(state);
            cut_off(&mut setup, &server, cutoff);
            let before = server.count("/codex/responses");
            let mut request = request();
            request.model = model.into();
            let wire = setup.gateway.wire(&request).unwrap();
            let result = send(&setup.gateway, &wire).await;
            assert_eq!(result.is_ok(), open, "{name} {percent} {credits} {model}");
            let sent = server.count("/codex/responses") - before;
            assert_eq!(sent, usize::from(open));
        }
    }
}

/// Sign another person in to the same slot.
fn replace(setup: &Setup, account: &str, user: &str) {
    let access = token_of(user, account, user, now() + 99_999);
    slot(setup.folder.path(), "one", &access, account);
}

#[tokio::test]
async fn a_new_sign_in_never_inherits_what_the_last_one_had_left() {
    let full = || {
        ok(json!({"rate_limit":{"allowed":true,"limit_reached":false,
            "primary_window":{"used_percent":98,"reset_at":now() + 5000}},
            "credits":{"has_credits":true,"unlimited":false}}))
    };
    // The second person may even share the first one's workspace.
    for account in ["two-account", "one-account"] {
        let server = Server::start(move |seen| match seen.path.as_str() {
            "/wham/usage"
                if seen
                    .header("authorization")
                    .unwrap()
                    .ends_with("sig-second") =>
            {
                full()
            }
            "/wham/usage" => usage(10),
            _ => answer(),
        })
        .await;
        let mut setup = setup(&server, &["one"]);
        cut_off(&mut setup, &server, Some(98.0));
        assert!(ask(&setup.gateway).await.is_ok());
        replace(&setup, account, "second");
        stopped(ask(&setup.gateway).await);
        assert_eq!(server.count("/codex/responses"), 1);
        assert_eq!(server.count("/wham/usage"), 2);
        // Nor does its limit close the slot for the next person.
        replace(&setup, account, "third");
        assert_eq!(setup.settings.standings()[0].used, None);
        assert!(ask(&setup.gateway).await.is_ok());
        assert_eq!(server.count("/codex/responses"), 2);
    }
}

#[tokio::test]
async fn a_full_plan_is_asked_unless_the_owner_set_a_cutoff() {
    for (percent, credits, guarded) in [
        (100, true, 0),
        (100, false, 1),
        (99, true, 0),
        (98, true, 0),
        (97, true, 1),
        (98, false, 1),
    ] {
        let server = Server::start(move |seen| match seen.path.as_str() {
            "/wham/usage" => ok(json!({
                "rate_limit": {"allowed": true, "limit_reached": false,
                    "primary_window": {"used_percent": percent, "reset_at": now() + 300}},
                "credits": {"has_credits": credits, "unlimited": false},
            })),
            _ => answer(),
        })
        .await;
        let mut setup = setup(&server, &["one"]);
        for _ in 0..2 {
            ask(&setup.gateway).await.unwrap();
        }
        // The plan is not even read before a request.
        assert_eq!(server.count("/wham/usage"), 0);
        assert_eq!(server.count("/codex/responses"), 2);
        // Forget what the answers said, as on a new computer.
        setup.settings.state = None;
        cut_off(&mut setup, &server, Some(98.0));
        assert_eq!(ask(&setup.gateway).await.is_ok(), guarded == 1);
        assert_eq!(server.count("/codex/responses"), 2 + guarded);
    }
}

#[tokio::test]
async fn a_plan_that_cannot_be_read_stops_nothing() {
    for reply in [
        status("500 Internal Server Error", ""),
        status("401 Unauthorized", ""),
        ok("{}"),
    ] {
        let server = Server::start(move |seen| match seen.path.as_str() {
            "/wham/usage" => reply.clone(),
            _ => answer(),
        })
        .await;
        let mut setup = setup(&server, &["one", "two"]);
        for cutoff in [None, Some(98.0)] {
            cut_off(&mut setup, &server, cutoff);
            ask(&setup.gateway).await.unwrap();
        }
        assert_eq!(server.count("/codex/responses"), 2);
    }
}

#[tokio::test]
async fn a_limit_inside_the_stream_moves_the_callers_retry() {
    let failed = json!({"type":"response.failed","response":{"error":{
        "type":"usage_limit_reached","message":"leaked-detail","resets_at":now() + 300}}});
    let server = Server::start(move |seen| match seen.path.as_str() {
        "/wham/usage" => usage(10),
        _ if from(seen, "one") => ok(stream(std::slice::from_ref(&failed))),
        _ => answer(),
    })
    .await;
    let setup = setup(&server, &["one", "two"]);
    assert_eq!(
        ask(&setup.gateway).await,
        Err(ModelError::Later { after_ms: Some(0) })
    );
    assert!(ask(&setup.gateway).await.is_ok());
    assert_eq!(asked(&server), ["one", "two"]);
}

#[tokio::test]
async fn a_refused_token_is_renewed_and_the_request_sent_once_more() {
    let fresh = token("fresh", "one-account", now() + 99_999);
    let renewed = fresh.clone();
    let server = Server::start(move |seen| match seen.path.as_str() {
        "/wham/usage" => usage(10),
        "/oauth/token" => ok(json!({"access_token": renewed, "refresh_token": "refresh-new"})),
        _ if seen.header("authorization") == Some(&format!("Bearer {renewed}")) => answer(),
        _ => status(
            "401 Unauthorized",
            json!({"error":{"message":"leaked-token"}}),
        ),
    })
    .await;
    let setup = setup(&server, &["one"]);
    assert!(ask(&setup.gateway).await.is_ok());
    assert_eq!(server.count("/oauth/token"), 1);
    assert_eq!(server.count("/codex/responses"), 2);
    let stored = fs::read_to_string(setup.folder.path().join("one/chatgpt.json")).unwrap();
    assert!(stored.contains(&fresh));
}

#[tokio::test]
async fn an_ended_sign_in_is_replaced_and_is_not_a_limit() {
    let server = Server::start(|seen| match seen.path.as_str() {
        "/wham/usage" => usage(10),
        "/oauth/token" => status("400 Bad Request", json!({"error":"invalid_grant"})),
        _ if from(seen, "one") => status("401 Unauthorized", "{}"),
        _ => answer(),
    })
    .await;
    let setup = setup(&server, &["one", "two"]);
    assert!(ask(&setup.gateway).await.is_ok());
    let standings = setup.settings.standings();
    assert!(standings[0].needs_sign_in && standings[0].limits.is_empty());
    assert!(!standings[1].needs_sign_in);
}

#[tokio::test]
async fn an_api_key_is_never_a_way_out() {
    let server = Server::start(|seen| match seen.path.as_str() {
        "/wham/usage" => usage(10),
        _ => limit(json!({})),
    })
    .await;
    let home = tempfile::tempdir().unwrap();
    let auth = json!({
        "auth_mode": "chatgpt",
        "OPENAI_API_KEY": "sk-paid-key",
        "tokens": {"id_token":"", "access_token": access("codex"), "refresh_token":"codex-refresh", "account_id":"codex-account"},
    });
    let file = home.path().join("auth.json");
    fs::write(&file, auth.to_string()).unwrap();
    let settings = Subscription {
        provider: Provider::ChatGpt,
        sign_ins: vec![SignIn {
            account: "codex".into(),
            directory: Some(home.path().into()),
            managed: false,
        }],
        pin: None,
        order: vec![],
        program: None,
        state: None,
        oauth: None,
        cutoff: Default::default(),
    };
    let gateway = open(&settings, &server, &Log::default());
    stopped(ask(&gateway).await);
    assert_eq!(server.count("/codex/responses"), 1);
    for seen in server.seen.lock().unwrap().iter() {
        let all = format!("{seen:?}");
        assert!(!all.contains("sk-paid-key") && !all.contains("codex-refresh"));
    }
    assert_eq!(fs::read_to_string(&file).unwrap(), auth.to_string());
    assert_eq!(fs::read_dir(home.path()).unwrap().count(), 1);
    // Psyche cannot sign in to a folder that belongs to Codex.
    let login = settings.chatgpt_login(None);
    assert_eq!(login.err(), Some(AuthError::NotManaged));
}

#[tokio::test]
async fn cancelling_sends_nothing() {
    let server = Server::start(|_| usage(10)).await;
    let setup = setup(&server, &["one"]);
    let wire = setup.gateway.wire(&request()).unwrap();
    let cancel = Cancel::default();
    cancel.cancel();
    let result = setup.gateway.send(&wire, &cancel).await;
    assert_eq!(result.err(), Some(ModelError::Cancelled));
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(server.seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn chatgpt_requires_a_terminal_answer_before_releasing_calls() {
    let item = json!({"type":"response.output_item.done","item":{"type":"function_call","call_id":"c","name":"look","arguments":"{}"}});
    for (body, reason) in [
        ("data: [DONE]\n\n".to_owned(), "before a terminal event"),
        (
            stream(&[
                json!({"type":"response.output_text.delta","delta":"{"}),
                item,
            ]) + "data: {\"type\":",
            "before a terminal event",
        ),
        (
            stream(&[
                json!({"type":"response.completed","response":{"status":"completed","output":[]}}),
            ]),
            "without an answer",
        ),
    ] {
        let server = Server::start(move |seen| match seen.path.as_str() {
            "/wham/usage" => usage(10),
            _ => ok(&body),
        })
        .await;
        let setup = setup(&server, &["one"]);
        let wire = setup.gateway.wire(&request()).unwrap();
        let cancel = Cancel::default();
        let mut reply = setup.gateway.send(&wire, &cancel).await.unwrap();
        loop {
            match reply.next().await {
                Some(Ok(Piece::Text(_) | Piece::Usage(_))) => {}
                Some(Err(ModelError::Later { .. })) => break,
                other => panic!("unexpected stream outcome: {other:?}"),
            }
        }
        assert!(reply.next().await.is_none());
        drop(reply);
        let log = setup.log.lock().unwrap();
        assert!(log[0].retry_reason.is_some_and(|s| s.contains(reason)));
        assert_eq!(log[0].usage.output, None);
    }
}

#[tokio::test]
async fn every_effort_goes_out_unchanged_and_a_refusal_can_be_read() {
    let server = Server::start(|seen| match seen.path.as_str() {
        "/wham/usage" => usage(10),
        _ if seen.json()["reasoning"]["effort"] == "minimal" => status(
            "400 Bad Request",
            json!({"error":{"type":"invalid_request_error","param":"reasoning.effort",
                "message":"leaked-detail"}}),
        ),
        _ => answer(),
    })
    .await;
    let setup = setup(&server, &["one", "two"]);
    for effort in ["", "none", "minimal", "low", "ultra"] {
        let mut request = request();
        request.effort = effort.into();
        let wire = setup.gateway.wire(&request).unwrap();
        let result = send(&setup.gateway, &wire).await;
        let sent = server.to("/codex/responses").pop().unwrap().json();
        let chosen = (!effort.is_empty()).then_some(effort);
        assert_eq!(sent["reasoning"]["effort"].as_str(), chosen);
        if effort == "minimal" {
            let Err(ModelError::Refused(reason)) = result else {
                panic!("{result:?}");
            };
            assert!(reason.contains("thinking setting") && !reason.contains("leaked"));
        } else {
            result.unwrap();
        }
    }
    // Another account would refuse the same choice.
    assert!(asked(&server).iter().all(|account| account == "one"));
}

#[tokio::test]
async fn chatgpt_preserves_terminal_outcomes_without_token_counts() {
    let message =
        json!({"type":"message","role":"assistant","content":[{"type":"output_text","text":"ok"}]});
    for (event, expected) in [
        (
            json!({"type":"response.completed","response":{"output":[message]}}),
            Ok(Stop::Done),
        ),
        (
            json!({"type":"response.incomplete","response":{"incomplete_details":{"reason":"max_output_tokens"}}}),
            Ok(Stop::CutOff),
        ),
        (
            json!({"type":"response.failed","response":{"error":{"code":"server_error"}}}),
            Err(ModelError::Later { after_ms: None }),
        ),
    ] {
        let server = Server::start(move |seen| match seen.path.as_str() {
            "/wham/usage" => usage(10),
            _ => ok(stream(std::slice::from_ref(&event))),
        })
        .await;
        let setup = setup(&server, &["one"]);
        let result = ask(&setup.gateway)
            .await
            .map(|pieces| pieces.last().unwrap().clone());
        assert_eq!(result, expected.map(Piece::End));
        let log = setup.log.lock().unwrap();
        assert_eq!(log[0].usage.cache_read, None);
        assert_eq!(log[0].usage.output, None);
    }
}

#[tokio::test]
async fn a_throttle_before_generation_is_a_free_and_complete_receipt() {
    let error = json!({"error":{"code":"rate_limit_exceeded","message":"slow"}});
    for (reply, code, wait, declined) in [
        (
            status("429 Too Many Requests\r\nRetry-After: 7", &error),
            429,
            Some(7000),
            true,
        ),
        // The receipt keeps what the server said, also past the retry bound.
        (
            status("429 Too Many Requests\r\nRetry-After: 900", json!({})),
            429,
            Some(900_000),
            true,
        ),
        // Work may have begun behind these.
        (
            status("503 Service Unavailable\r\nRetry-After: 3", json!({})),
            503,
            Some(3000),
            false,
        ),
        (status("504 Gateway Timeout", json!({})), 504, None, false),
    ] {
        let server = Server::start(move |seen| match seen.path.as_str() {
            "/wham/usage" => usage(10),
            _ => reply.clone(),
        })
        .await;
        let setup = setup(&server, &["one"]);
        let wire = setup.gateway.wire(&request()).unwrap();
        let cancel = Cancel::default();
        let mut stream = setup.gateway.send(&wire, &cancel).await.unwrap();
        // The core builds its receipt from the pieces, not the measurement.
        let Some(Ok(Piece::Usage(seen))) = stream.next().await else {
            panic!("no usage before the error")
        };
        let after_ms = wait.map(|wait| wait.min(300_000));
        assert_eq!(
            stream.next().await,
            Some(Err(ModelError::Later { after_ms }))
        );
        assert_eq!(stream.next().await, None);
        drop(stream);
        let measured = setup.log.lock().unwrap().remove(0);
        assert_eq!(seen, measured.usage);
        let receipt = measured.receipt((1, 1), &wire, None, None);
        assert_eq!(receipt.rejected, declined);
        assert_eq!(receipt.http_status, Some(code));
        assert_eq!(receipt.retry_after_ms, wait);
        assert_eq!(receipt.account.as_deref(), Some("one"));
        let count = declined.then_some(0);
        assert_eq!(
            [receipt.plain, receipt.read, receipt.written, receipt.output],
            [count; 4]
        );
    }
}

#[tokio::test]
async fn a_throttled_account_leaves_no_trace_on_the_next_ones_receipt() {
    let server = Server::start(|seen| match seen.path.as_str() {
        "/wham/usage" => usage(10),
        _ if from(seen, "one") => limit(json!({})),
        _ => ok(stream(&[
            json!({"type":"response.output_text.delta","delta":"hi"}),
        ])),
    })
    .await;
    let setup = setup(&server, &["one", "two"]);
    let wire = setup.gateway.wire(&request()).unwrap();
    // The second account began to answer, so what it used is unknown.
    let result = send(&setup.gateway, &wire).await;
    assert_eq!(result, Err(ModelError::Later { after_ms: None }));
    let measured = setup.log.lock().unwrap().remove(0);
    let receipt = measured.receipt((1, 1), &wire, None, None);
    assert!(!receipt.rejected);
    assert_eq!((receipt.http_status, receipt.retry_after_ms), (None, None));
    assert_eq!((receipt.plain, receipt.output), (None, None));
}
