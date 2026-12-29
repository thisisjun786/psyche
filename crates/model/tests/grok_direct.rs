// SPDX-License-Identifier: AGPL-3.0-only
//! Grok over HTTP with the product's own sign-in, against a local server.
#![cfg(unix)]

use psyche_model::{
    Clock, Gateway, GrokSession, OAuthClient, Provider, SignIn, Subscription,
    subscription_diagnostic,
};
use psyche_outlets::{
    Cancel,
    model::{Model, ModelError, Piece, Stop},
    usage::Measurement,
};
use psyche_types::{Affinity, At, Block, ConversationItem, Json, Lane, Request, Role, Tool};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    os::unix::fs::PermissionsExt,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

const CLIENT: &str = "psyche-test-client";
const MODEL: &str = "grok-4";

struct Still;
impl Clock for Still {
    fn now(&self) -> At {
        At(1)
    }
}

/// One received request.
#[derive(Clone, Debug)]
struct Seen {
    path: String,
    bearer: String,
    body: String,
}

impl Seen {
    fn form(&self) -> HashMap<String, String> {
        let url = reqwest::Url::parse(&format!("http://x/?{}", self.body)).unwrap();
        url.query_pairs().into_owned().collect()
    }
}

type Script = Arc<dyn Fn(&Seen, usize) -> (u16, String) + Send + Sync>;

/// A server for both xAI's sign-in and its API.
struct Xai {
    url: String,
    seen: Arc<Mutex<Vec<Seen>>>,
    root: tempfile::TempDir,
    measured: Arc<Mutex<Vec<Measurement>>>,
}

async fn receive(stream: &mut TcpStream) -> Option<Seen> {
    let mut bytes = Vec::new();
    let end = loop {
        if stream.read_buf(&mut bytes).await.ok()? == 0 {
            return None;
        }
        if let Some(at) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
            break at + 4;
        }
    };
    let head = String::from_utf8(bytes[..end].to_vec()).unwrap();
    let field = |name: &str| {
        head.lines().find_map(|line| {
            let (key, value) = line.split_once(": ")?;
            key.eq_ignore_ascii_case(name).then(|| value.to_owned())
        })
    };
    let length = field("content-length").map_or(0, |n| n.parse().unwrap());
    while bytes.len() < end + length {
        assert_ne!(stream.read_buf(&mut bytes).await.unwrap(), 0);
    }
    Some(Seen {
        path: head.split(' ').nth(1)?.into(),
        bearer: field("authorization").unwrap_or_default(),
        body: String::from_utf8(bytes[end..].to_vec()).unwrap(),
    })
}

impl Xai {
    /// `script` receives a request and how often its path was asked before.
    async fn new(script: impl Fn(&Seen, usize) -> (u16, String) + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let seen: Arc<Mutex<Vec<Seen>>> = Arc::default();
        let (log, script): (_, Script) = (seen.clone(), Arc::new(script));
        tokio::spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let (log, script) = (log.clone(), script.clone());
                tokio::spawn(async move {
                    let Some(request) = receive(&mut stream).await else {
                        return;
                    };
                    let before = {
                        let mut log = log.lock().unwrap();
                        let before = log.iter().filter(|s| s.path == request.path).count();
                        log.push(request.clone());
                        before
                    };
                    let (status, body) = script(&request, before);
                    let kind = if body.starts_with("data:") {
                        "text/event-stream"
                    } else {
                        "application/json"
                    };
                    let reply = format!(
                        "HTTP/1.1 {status} X\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(reply.as_bytes()).await;
                });
            }
        });
        Self {
            url,
            seen,
            root: tempfile::tempdir().unwrap(),
            measured: Arc::default(),
        }
    }

    fn client(&self) -> OAuthClient {
        OAuthClient::with_servers(CLIENT, &self.url, &format!("{}/v1", self.url)).unwrap()
    }

    fn settings(&self, accounts: &[&str]) -> Subscription {
        let sign_ins = accounts.iter().map(|name| SignIn {
            account: (*name).into(),
            directory: Some(self.root.path().join(name)),
            managed: false,
        });
        Subscription {
            provider: Provider::GrokDirect,
            sign_ins: sign_ins.collect(),
            pin: None,
            order: accounts.iter().map(|name| (*name).into()).collect(),
            program: None,
            state: Some(self.root.path().join("state")),
            oauth: Some(Box::new(self.client().paid_usage_is_off(accounts))),
        }
    }

    fn session(&self, account: &str) -> GrokSession {
        self.settings(&[account]).grok_session(None).unwrap()
    }

    /// Store a sign-in that ends in this many seconds.
    fn sign_in(&self, account: &str, seconds: i64) {
        let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_millis() as i64;
        let folder = self.root.path().join(account);
        std::fs::create_dir_all(&folder).unwrap();
        let tokens = json!({"client":CLIENT, "issuer":format!("{}/", self.url),
            "access":format!("access-token-of-{account}-0"),
            "refresh":format!("refresh-token-of-{account}-0"),
            "expires_ms":now + seconds * 1000});
        let file = folder.join("grok-direct.json");
        std::fs::write(&file, tokens.to_string()).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    }

    fn stored(&self, account: &str) -> Value {
        let file = self.root.path().join(account).join("grok-direct.json");
        let mode = std::fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap()
    }

    fn open(&self, accounts: &[&str]) -> Gateway {
        let measured = self.measured.clone();
        Gateway::open_subscription(
            &self.settings(accounts),
            "affinity".into(),
            Arc::new(Still),
            move |m| measured.lock().unwrap().push(m),
        )
        .unwrap()
    }

    fn to(&self, path: &str) -> Vec<Seen> {
        let mut seen = self.seen.lock().unwrap().clone();
        seen.retain(|request| request.path == path);
        seen
    }

    fn bearers(&self) -> Vec<String> {
        let chats = self.to("/v1/chat/completions");
        chats.into_iter().map(|request| request.bearer).collect()
    }
}

fn request() -> Request {
    Request {
        lane: Lane("test".into()),
        affinity: Affinity::Lane(Lane("test".into())),
        model: MODEL.into(),
        effort: "low".into(),
        thinking: None,
        max_output: 256,
        instructions: Default::default(),
        tools: vec![Tool {
            name: "read".into(),
            about: "Read a file.".into(),
            schema: Json(r#"{"type":"object"}"#.into()),
        }],
        messages: vec![ConversationItem {
            role: Role::User,
            blocks: vec![Block::Text("start".into())],
        }],
        shape: None,
    }
}

async fn ask(gateway: &Gateway) -> Result<Vec<Piece>, ModelError> {
    let wire = gateway.wire(&request())?;
    let cancel = Cancel::default();
    let mut stream = gateway.send(&wire, &cancel).await?;
    let mut pieces = Vec::new();
    while let Some(piece) = stream.next().await {
        pieces.push(piece?);
    }
    Ok(pieces)
}

fn events(events: &[Value]) -> String {
    let lines = events.iter().map(|event| format!("data: {event}\n\n"));
    lines.chain(["data: [DONE]\n\n".into()]).collect()
}

fn answer(text: &str) -> (u16, String) {
    let events = events(&[
        json!({"model":"grok-4-0709","choices":[{"index":0,"delta":{"content":text}}]}),
        json!({"model":"grok-4-0709","choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}),
        json!({"model":"grok-4-0709","choices":[],"usage":{"prompt_tokens":100,
            "completion_tokens":5,"total_tokens":125,
            "prompt_tokens_details":{"cached_tokens":40}}}),
    ]);
    (200, events)
}

fn granted(number: usize) -> (u16, String) {
    let grant = json!({"access_token":format!("renewed-access-token-{number}"),
        "refresh_token":format!("renewed-refresh-token-{number}"),
        "token_type":"Bearer","expires_in":3600});
    (200, grant.to_string())
}

fn refused(status: u16, body: Value) -> (u16, String) {
    (status, body.to_string())
}

#[test]
fn only_the_products_own_client_and_xai_servers_are_accepted() {
    let open = |id: &str| OAuthClient::new(id);
    assert!(open("our-registered-client").is_ok());
    for id in ["", " ", "with space", "line\nbreak"] {
        let Err(ModelError::Fatal(reason)) = open(id) else {
            panic!("accepted {id:?}");
        };
        assert!(reason.contains("client ID that xAI issued"));
    }
    for issuer in [
        "http://auth.x.ai",
        "https://auth.x.ai.example.com",
        "https://notx.ai",
        "https://user:@auth.x.ai",
        "https://auth.x.ai:8443",
        "https://auth.x.ai/?next=1",
        "http://10.0.0.1",
    ] {
        let api = "https://api.x.ai/v1";
        assert!(OAuthClient::with_servers("ours", issuer, api).is_err());
        assert!(OAuthClient::with_servers("ours", "https://auth.x.ai", issuer).is_err());
    }
}

#[test]
fn a_real_sign_in_never_pairs_with_a_local_server() {
    let (local, issuer) = ("http://127.0.0.1:9", "https://auth.x.ai");
    assert!(OAuthClient::with_servers("ours", issuer, local).is_err());
    assert!(OAuthClient::with_servers("ours", local, "https://api.x.ai/v1").is_err());
    assert!(OAuthClient::with_servers("ours", local, local).is_ok());
}

/// Visit an address as the person's browser would.
async fn visit(url: &str) -> (u16, String) {
    let rest = url.strip_prefix("http://").unwrap();
    let (host, path) = rest.split_once('/').unwrap();
    let mut stream = TcpStream::connect(host).await.unwrap();
    let head = format!("GET /{path} HTTP/1.1\r\nHost: {host}\r\n\r\n");
    stream.write_all(head.as_bytes()).await.unwrap();
    let mut text = String::new();
    stream.read_to_string(&mut text).await.unwrap();
    (text[9..12].parse().unwrap(), text)
}

async fn sign_in_server(authorize: Option<&'static str>) -> Xai {
    let address: Arc<Mutex<String>> = Arc::default();
    let own = address.clone();
    let xai = Xai::new(move |seen, before| match seen.path.as_str() {
        "/.well-known/openid-configuration" => {
            let url = own.lock().unwrap().clone();
            let authorize = authorize.map_or(format!("{url}/authorize"), Into::into);
            let known = json!({"authorization_endpoint":authorize,
                "token_endpoint":format!("{url}/moved/token")});
            (200, known.to_string())
        }
        "/moved/token" => granted(before),
        "/v1/chat/completions" => answer("ok"),
        _ => (404, String::new()),
    })
    .await;
    address.lock().unwrap().clone_from(&xai.url);
    xai
}

#[tokio::test]
async fn browser_sign_in_uses_pkce_and_ignores_a_foreign_callback() {
    let xai = sign_in_server(None).await;
    let session = xai.session("work");
    assert!(!session.signed_in());
    let (send, opened) = tokio::sync::oneshot::channel();
    let cancel = Cancel::default();
    let login = session.login_browser(|url| send.send(url.to_owned()).unwrap(), &cancel);
    let browser = async {
        let url = reqwest::Url::parse(&opened.await.unwrap()).unwrap();
        let query: HashMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(url.path(), "/authorize");
        assert_eq!(query["client_id"], CLIENT);
        assert_eq!(query["response_type"], "code");
        assert_eq!(query["code_challenge_method"], "S256");
        let back = &query["redirect_uri"];
        assert!(back.starts_with("http://127.0.0.1:") && back.ends_with("/callback"));
        for wrong in [
            format!("{back}?code=stolen&state=wrong"),
            format!("{back}?error=access_denied"),
            back.replace("/callback", "/other"),
        ] {
            assert_eq!(visit(&wrong).await.0, 400);
        }
        let good = format!("{back}?code=the-code&state={}", query["state"]);
        assert_eq!(visit(&good).await.0, 200);
        query
    };
    let (result, query) = tokio::join!(login, browser);
    result.unwrap();
    let form = xai.to("/moved/token")[0].form();
    assert_eq!(form["grant_type"], "authorization_code");
    assert_eq!(form["code"], "the-code");
    assert_eq!(form["redirect_uri"], query["redirect_uri"]);
    // The server can only accept the verifier that matches the challenge.
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    use sha2::{Digest, Sha256};
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(&form["code_verifier"]));
    assert_eq!(challenge, query["code_challenge"]);
    assert!(session.signed_in());
    assert_eq!(xai.stored("work")["access"], "renewed-access-token-0");
    // Renewal goes to the address that xAI named, not to the usual one.
    let mut stored = xai.stored("work");
    stored["expires_ms"] = json!(1);
    let file = xai.root.path().join("work/grok-direct.json");
    std::fs::write(file, stored.to_string()).unwrap();
    for _ in 0..2 {
        ask(&xai.open(&["work"])).await.unwrap();
    }
    let renewals = xai.to("/moved/token");
    assert_eq!(renewals.len(), 2);
    assert_eq!(
        renewals[1].form()["refresh_token"],
        "renewed-refresh-token-0"
    );
    assert_eq!(xai.stored("work")["token_url"], stored["token_url"]);
    session.sign_out().await.unwrap();
    assert!(!session.signed_in());
}

#[tokio::test]
async fn a_declined_or_cancelled_browser_sign_in_stores_nothing() {
    let xai = sign_in_server(None).await;
    let session = xai.session("work");
    let (send, opened) = tokio::sync::oneshot::channel();
    let cancel = Cancel::default();
    let login = session.login_browser(|url| send.send(url.to_owned()).unwrap(), &cancel);
    let browser = async {
        let url = reqwest::Url::parse(&opened.await.unwrap()).unwrap();
        let query: HashMap<_, _> = url.query_pairs().into_owned().collect();
        let (back, state) = (&query["redirect_uri"], &query["state"]);
        visit(&format!("{back}?error=access_denied&state={state}")).await;
    };
    assert!(matches!(
        tokio::join!(login, browser).0,
        Err(ModelError::Fatal(_))
    ));
    let login = session.login_browser(|_| cancel.cancel(), &cancel);
    assert_eq!(login.await, Err(ModelError::Cancelled));
    // A discovery reply must not send the person to another site.
    let foreign = sign_in_server(Some("https://example.com/authorize")).await;
    let cancel = Cancel::default();
    let login = foreign.session("work");
    let login = login.login_browser(|url| panic!("opened {url}"), &cancel);
    assert!(login.await.is_err());
    assert!(!session.signed_in());
}

fn started(url: &str) -> Value {
    json!({"device_code":"device-secret","user_code":"ABCD-1234",
        "verification_uri":url,"verification_uri_complete":format!("{url}?user_code=ABCD-1234"),
        "expires_in":600,"interval":1})
}

#[tokio::test]
async fn device_sign_in_waits_for_approval_and_slows_down_when_asked() {
    let xai = Xai::new(|seen, before| match (seen.path.as_str(), before) {
        ("/oauth2/device/code", _) => (200, started("https://accounts.x.ai/device").to_string()),
        (_, 0) => refused(400, json!({"error":"authorization_pending"})),
        (_, 1) => refused(400, json!({"error":"slow_down"})),
        (_, n) => granted(n),
    })
    .await;
    let session = xai.session("work");
    let mut shown = None;
    let start = std::time::Instant::now();
    session
        .login_device(|prompt| shown = Some(prompt.clone()), &Cancel::default())
        .await
        .unwrap();
    // One second twice, then five more.
    assert!(start.elapsed() >= Duration::from_secs(8));
    let shown = shown.unwrap();
    assert_eq!(
        (shown.code.as_str(), shown.url.as_str()),
        ("ABCD-1234", "https://accounts.x.ai/device")
    );
    assert!(!format!("{shown:?}").contains("device-secret"));
    assert_eq!(xai.to("/oauth2/device/code")[0].form()["client_id"], CLIENT);
    let form = xai.to("/oauth2/token")[0].form();
    assert_eq!(form["device_code"], "device-secret");
    assert!(session.signed_in());
}

#[tokio::test]
async fn device_sign_in_reports_a_refusal_and_distrusts_its_own_prompt() {
    for (page, code, outcome) in [
        ("https://accounts.x.ai/device", "ABCD", "access_denied"),
        ("https://accounts.x.ai/device", "ABCD", "expired_token"),
        ("https://example.com/device", "ABCD", ""),
        ("https://accounts.x.ai/device", "\u{1b}[2J", ""),
    ] {
        let xai = Xai::new(move |seen, _| {
            let mut start = started(page);
            start["user_code"] = json!(code);
            match seen.path.as_str() {
                "/oauth2/device/code" => (200, start.to_string()),
                _ => refused(400, json!({"error":outcome})),
            }
        })
        .await;
        let session = xai.session("work");
        let mut shown = false;
        let cancel = Cancel::default();
        let result = session.login_device(|_| shown = true, &cancel).await;
        assert!(matches!(result, Err(ModelError::Fatal(_))));
        assert_eq!(shown, !outcome.is_empty());
        assert!(!session.signed_in());
    }
}

#[tokio::test]
async fn an_answer_uses_the_sign_in_and_xais_counts() {
    let xai = Xai::new(|_, _| answer("Hello")).await;
    xai.sign_in("work", 3600);
    let pieces = ask(&xai.open(&["work"])).await.unwrap();
    let text: String = pieces
        .iter()
        .filter_map(|p| match p {
            Piece::Text(text) => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(text, "Hello");
    assert_eq!(pieces.last(), Some(&Piece::End(Stop::Done)));
    assert_eq!(xai.bearers(), ["Bearer access-token-of-work-0"]);
    let body: Value = serde_json::from_str(&xai.to("/v1/chat/completions")[0].body).unwrap();
    assert_eq!(body["model"], MODEL);
    assert_eq!(body["reasoning_effort"], "low");
    assert_eq!(body["tools"][0]["function"]["name"], "read");
    let measured = xai.measured.lock().unwrap();
    let usage = &measured[0].usage;
    assert_eq!(
        (usage.input, usage.cache_read, usage.output),
        (Some(60), Some(40), Some(25))
    );
    assert_eq!(usage.account.as_deref(), Some("work"));
    // Nothing was renewed.
    assert!(xai.to("/oauth2/token").is_empty());
}

#[tokio::test]
async fn an_ending_sign_in_is_renewed_once_for_every_waiting_request() {
    let xai = Xai::new(|seen, before| match seen.path.as_str() {
        "/oauth2/token" => {
            // Give the other request time to queue up behind this one.
            std::thread::sleep(Duration::from_millis(50));
            granted(before)
        }
        _ => answer("ok"),
    })
    .await;
    xai.sign_in("work", 60);
    let (one, two) = (xai.open(&["work"]), xai.open(&["work"]));
    let (a, b) = tokio::join!(ask(&one), ask(&two));
    a.unwrap();
    b.unwrap();
    let renewals = xai.to("/oauth2/token");
    assert_eq!(renewals.len(), 1);
    let form = renewals[0].form();
    assert_eq!(form["grant_type"], "refresh_token");
    assert_eq!(form["refresh_token"], "refresh-token-of-work-0");
    assert_eq!(xai.bearers(), ["Bearer renewed-access-token-0"; 2]);
    assert_eq!(xai.stored("work")["refresh"], "renewed-refresh-token-0");
}

#[test]
fn a_cancelled_request_still_saves_the_renewed_sign_in() {
    let cancel = Cancel::default();
    let trigger = cancel.clone();
    let provider = tokio::runtime::Runtime::new().unwrap();
    let xai = provider.block_on(Xai::new(move |_, before| {
        trigger.cancel();
        std::thread::sleep(Duration::from_millis(200));
        granted(before)
    }));
    xai.sign_in("work", 60);
    let gateway = xai.open(&["work"]);
    let wire = gateway.wire(&request()).unwrap();
    // The caller's runtime ends right after the cancelled request.
    let caller = tokio::runtime::Runtime::new().unwrap();
    let error = caller.block_on(async { gateway.send(&wire, &cancel).await.err() });
    assert_eq!(error, Some(ModelError::Cancelled));
    drop(caller);
    assert_ne!(xai.stored("work")["refresh"], "renewed-refresh-token-0");
    assert!(psyche_model::settle(Duration::from_secs(10)));
    assert_eq!(xai.stored("work")["refresh"], "renewed-refresh-token-0");
}

#[tokio::test]
async fn a_cancelled_renewal_that_sent_nothing_does_not_hold_up_the_program() {
    let xai = Xai::new(|_, before| granted(before)).await;
    xai.sign_in("work", 60);
    // Another process is renewing this sign-in.
    let lock = xai.root.path().join("work/grok-direct.json.lock");
    let lock = std::fs::File::create(lock).unwrap();
    lock.lock().unwrap();
    let gateway = xai.open(&["work"]);
    let wire = gateway.wire(&request()).unwrap();
    let cancel = Cancel::default();
    let (result, ()) = tokio::join!(gateway.send(&wire, &cancel), async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        cancel.cancel();
    });
    assert_eq!(result.err(), Some(ModelError::Cancelled));
    let settled = tokio::task::spawn_blocking(|| psyche_model::settle(Duration::from_secs(10)));
    assert!(settled.await.unwrap());
    lock.unlock().unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(xai.seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_rejected_bearer_is_renewed_once_and_the_same_request_repeats() {
    let xai = Xai::new(|seen, before| match (seen.path.as_str(), before) {
        ("/oauth2/token", n) => granted(n),
        (_, 0) => refused(401, json!({"error":"marker"})),
        _ => answer("ok"),
    })
    .await;
    xai.sign_in("work", 3600);
    ask(&xai.open(&["work"])).await.unwrap();
    let chats = xai.to("/v1/chat/completions");
    assert_eq!(chats.len(), 2);
    assert_eq!(chats[0].body, chats[1].body);
    assert_eq!(chats[1].bearer, "Bearer renewed-access-token-0");

    // A second refusal ends this account.
    let xai = Xai::new(|seen, before| match seen.path.as_str() {
        "/oauth2/token" => granted(before),
        _ => refused(401, json!({"error":"marker"})),
    })
    .await;
    xai.sign_in("work", 3600);
    let error = ask(&xai.open(&["work"])).await.unwrap_err();
    assert!(stop(error).0.contains("Sign in"));
    assert_eq!(xai.bearers().len(), 2);
    assert_eq!(xai.to("/oauth2/token").len(), 1);
}

fn stop(error: ModelError) -> (String, Option<At>) {
    let ModelError::Fatal(reason) = error else {
        panic!("{error:?}");
    };
    let stop = subscription_diagnostic(&reason).unwrap_or_else(|| panic!("{reason}"));
    (stop.text.into(), stop.resumes)
}

#[tokio::test]
async fn spent_and_revoked_accounts_hand_over_and_never_to_an_api_key() {
    let xai = Xai::new(|seen, _| match seen.path.as_str() {
        "/oauth2/token" => refused(400, json!({"error":"invalid_grant"})),
        _ if seen.bearer.contains("spent") => refused(
            402,
            json!({"code":"personal-team-blocked:spending-limit","error":"marker"}),
        ),
        _ => answer("ok"),
    })
    .await;
    xai.sign_in("spent", 3600);
    xai.sign_in("revoked", 1);
    xai.sign_in("good", 3600);
    let accounts = ["spent", "revoked", "good"];
    ask(&xai.open(&accounts)).await.unwrap();
    let expected = ["spent", "good"].map(|name| format!("Bearer access-token-of-{name}-0"));
    assert_eq!(xai.bearers(), expected);
    assert_eq!(
        xai.measured.lock().unwrap()[0].usage.account.as_deref(),
        Some("good")
    );
    let standings = xai.settings(&accounts).standings();
    let signed_out: Vec<_> = standings.iter().map(|s| s.needs_sign_in).collect();
    assert_eq!(signed_out, [false, true, false]);
    assert_eq!(standings[0].limits.len(), 1);

    // Both kinds of stop, and no request beyond the listed accounts.
    let before = xai.bearers().len();
    let error = ask(&xai.open(&["spent", "revoked"])).await.unwrap_err();
    let (text, resumes) = stop(error);
    assert!(text.contains("Extra usage stays off") && resumes.is_some());
    assert_eq!(xai.bearers().len(), before);
}

#[tokio::test]
async fn a_limit_inside_an_answer_closes_the_account() {
    let xai = Xai::new(|seen, _| {
        if seen.bearer.contains("first") {
            let error = json!({"error":{"code":"subscription:free-usage-exhausted","message":"m"}});
            (200, format!("data: {error}\n\n"))
        } else {
            answer("ok")
        }
    })
    .await;
    xai.sign_in("first", 3600);
    xai.sign_in("second", 3600);
    let gateway = xai.open(&["first", "second"]);
    // The runtime asks again at once and reaches the other account.
    assert_eq!(
        ask(&gateway).await,
        Err(ModelError::Later { after_ms: Some(0) })
    );
    ask(&gateway).await.unwrap();
    assert_eq!(xai.bearers()[1], "Bearer access-token-of-second-0");
}

#[tokio::test]
async fn no_connection_opens_without_a_statement_that_paid_usage_is_off() {
    let xai = Xai::new(|_, _| answer("no")).await;
    xai.sign_in("work", 3600);
    let mut settings = xai.settings(&["work"]);
    // A statement about one account says nothing about another.
    let mut other = xai.settings(&["work", "home"]);
    other.oauth = Some(Box::new(xai.client().paid_usage_is_off(&["work"])));
    let opened = Gateway::open_subscription(&other, String::new(), Arc::new(Still), |_| {}).err();
    assert!(stop(opened.unwrap()).0.contains("charged"));
    settings.oauth = Some(Box::new(xai.client()));
    let opened =
        Gateway::open_subscription(&settings, String::new(), Arc::new(Still), |_| {}).err();
    assert!(stop(opened.unwrap()).0.contains("Grok"));
    assert!(xai.seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn tokens_stay_private_and_with_their_own_client() {
    let xai = Xai::new(|_, _| answer("echo access-token-of-work-0")).await;
    xai.sign_in("work", 3600);
    assert_eq!(
        ask(&xai.open(&["work"])).await,
        Err(ModelError::LocalPolicyBlock)
    );
    // Another client's sign-in is not reused.
    let other = OAuthClient::with_servers("another-client", &xai.url, &xai.url).unwrap();
    let file = xai.root.path().join("work/grok-direct.json");
    assert!(!GrokSession::new(other, file.clone()).unwrap().signed_in());
    // A file that other users can read is refused.
    let session = xai.session("work");
    assert!(session.signed_in());
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(!session.signed_in());
}

#[tokio::test]
async fn a_sign_in_that_cannot_be_renewed_serves_until_it_ends_or_is_rejected() {
    for (seconds, rejected, served) in [(120, false, true), (120, true, false), (-1, false, false)]
    {
        let xai = Xai::new(move |_, _| {
            if rejected {
                refused(401, json!({"error":"no"}))
            } else {
                answer("ok")
            }
        })
        .await;
        xai.sign_in("work", seconds);
        let file = xai.root.path().join("work/grok-direct.json");
        let mut tokens: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        tokens["refresh"] = Value::Null;
        std::fs::write(&file, tokens.to_string()).unwrap();
        let settings = xai.settings(&["work"]);
        let gateway =
            Gateway::open_subscription(&settings, String::new(), Arc::new(Still), |_| {}).unwrap();
        let result = ask(&gateway).await;
        assert_eq!(result.is_ok(), served, "{seconds} {rejected}");
        let sent = usize::from(served || rejected);
        assert_eq!(xai.seen.lock().unwrap().len(), sent);
    }
}
