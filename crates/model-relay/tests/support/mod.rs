// SPDX-License-Identifier: AGPL-3.0-only
//! A hub on this computer, workers that connect to it and a scripted provider.
#![allow(dead_code)]
use psys_model::{
    Clock, Connection, Gateway,
    relay::{Attempt, HubConnection, Record, Route},
};
use psys_model_relay::{Door, Grant, Issued, Limits, Relay, Upstream};
use psys_outlets::{
    Cancel,
    model::{Model, ModelError, Piece, Stop},
    thinking::Protocol,
    usage::Measurement,
};
use psys_types::{Affinity, At, Block, ConversationItem, Instructions, Lane, Request, Role};
use serde_json::json;
use std::{
    collections::VecDeque,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering::SeqCst},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    task::JoinHandle,
};

pub const KEY: &str = "provider-key-marker";
pub const PROMPT: &str = "prompt-marker";
pub const MODEL: &str = "fixture";
const HEAD: &str =
    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n";

pub struct Now;
impl Clock for Now {
    fn now(&self) -> At {
        At(now())
    }
}

pub fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    u64::try_from(since.as_millis()).unwrap()
}

pub enum Reply {
    /// Read the request and never answer.
    Silent,
    /// Send this much of an answer, then stay silent.
    Hold(String),
    Whole(String),
}

pub fn chunk(delta: serde_json::Value) -> String {
    let part = json!({"model":MODEL,"choices":[{"index":0,"delta":delta}]});
    format!("data: {part}\n\n")
}

pub fn thinking() -> Reply {
    Reply::Hold(format!(
        "{HEAD}{}",
        chunk(json!({"reasoning_content":"hm"}))
    ))
}

pub fn beginning() -> Reply {
    Reply::Hold(format!("{HEAD}{}", chunk(json!({"content":"Hel"}))))
}

pub fn answer(prompt: u64, output: u64) -> Reply {
    let end = json!({"model":MODEL,"choices":[{"index":0,"delta":{},"finish_reason":"stop"}],
        "usage":{"prompt_tokens":prompt,"prompt_tokens_details":{"cached_tokens":2},
            "completion_tokens":output,"cost":"0.25"}});
    let text = chunk(json!({"content":"Hello"}));
    Reply::Whole(format!("{HEAD}{text}data: {end}\n\ndata: [DONE]\n\n"))
}

pub fn status(code: u16) -> Reply {
    Reply::Whole(format!(
        "HTTP/1.1 {code} Error\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{{}}"
    ))
}

/// A provider that answers in order and counts what reaches it.
pub struct Provider {
    pub url: String,
    asked: Arc<AtomicUsize>,
    closed: Arc<AtomicUsize>,
    task: JoinHandle<()>,
}

impl Drop for Provider {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn read_request(stream: &mut TcpStream) {
    let mut bytes = Vec::new();
    loop {
        let mut part = [0; 4096];
        let n = stream.read(&mut part).await.unwrap();
        assert!(n > 0, "the request broke off");
        bytes.extend_from_slice(&part[..n]);
        let Some(head) = bytes.windows(4).position(|w| w == b"\r\n\r\n") else {
            continue;
        };
        let text = String::from_utf8_lossy(&bytes[..head]).to_ascii_lowercase();
        let length = text
            .lines()
            .find_map(|l| l.strip_prefix("content-length: "));
        let length: usize = length.unwrap_or("0").trim().parse().unwrap();
        if bytes.len() >= head + 4 + length {
            return;
        }
    }
}

impl Provider {
    pub async fn start(replies: Vec<Reply>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let (asked, closed) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let (seen, gone) = (asked.clone(), closed.clone());
        let replies = Arc::new(Mutex::new(VecDeque::from(replies)));
        let task = tokio::spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let (seen, gone, replies) = (seen.clone(), gone.clone(), replies.clone());
                tokio::spawn(async move {
                    read_request(&mut stream).await;
                    let reply = replies.lock().unwrap().pop_front();
                    seen.fetch_add(1, SeqCst);
                    let text = match reply.expect("an unexpected request") {
                        Reply::Whole(text) => {
                            stream.write_all(text.as_bytes()).await.unwrap();
                            return;
                        }
                        Reply::Hold(text) => text,
                        Reply::Silent => String::new(),
                    };
                    stream.write_all(text.as_bytes()).await.unwrap();
                    // Only the caller can end this connection.
                    let _ = stream.read(&mut [0; 16]).await;
                    gone.fetch_add(1, SeqCst);
                });
            }
        });
        Self {
            url,
            asked,
            closed,
            task,
        }
    }

    pub fn asked(&self) -> usize {
        self.asked.load(SeqCst)
    }

    pub fn closed(&self) -> usize {
        self.closed.load(SeqCst)
    }

    pub fn route(&self, account: &str) -> Upstream {
        let connection = Connection {
            protocol: Protocol::Chat,
            url: self.url.clone(),
            key: KEY.into(),
            account: account.into(),
        };
        let gateway = Gateway::open_connection(&connection, String::new(), Arc::new(Now), |_| {});
        Upstream::api(account, gateway.unwrap())
    }
}

/// Wait for something another task does.
pub async fn eventually(what: &str, mut done: impl FnMut() -> bool) {
    let waited = tokio::time::timeout(Duration::from_secs(10), async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    });
    waited
        .await
        .unwrap_or_else(|_| panic!("never happened: {what}"));
}

pub struct Hub {
    pub relay: Arc<Relay>,
    pub url: String,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    task: Option<JoinHandle<()>>,
}

impl Hub {
    pub async fn start(state: &Path, routes: Vec<Upstream>, limits: Limits) -> Self {
        let relay = Relay::open(state, routes, limits, |_| {}).unwrap();
        let door = Door::open("127.0.0.1:0".parse().unwrap(), None, false);
        Self::on(relay, door.await.unwrap(), "http")
    }

    pub fn on(relay: Arc<Relay>, door: Door, scheme: &str) -> Self {
        let url = format!("{scheme}://{}", door.address().unwrap());
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let serving = door.serve(relay.clone(), async {
            let _ = stopped.await;
        });
        Self {
            relay,
            url,
            stop: Some(stop),
            task: Some(tokio::spawn(serving)),
        }
    }

    pub async fn stop(mut self) {
        drop(self.stop.take());
        self.task.take().unwrap().await.unwrap();
    }

    pub fn issue(&self, grant: Grant) -> Issued {
        self.relay.grants().issue(grant).unwrap()
    }

    pub fn connection(&self, token: &str) -> HubConnection {
        HubConnection {
            url: self.url.clone(),
            token: token.into(),
            authority: None,
        }
    }

    pub async fn worker(&self, grant: Grant) -> Worker {
        let issued = self.issue(grant);
        Worker::connect(self.connection(&issued.token), "talk").await
    }
}

pub fn grant(worker: &str, accounts: &[&str]) -> Grant {
    Grant {
        worker: worker.into(),
        run: "run-1".into(),
        models: vec![MODEL.into()],
        accounts: accounts.iter().map(|&name| name.into()).collect(),
        max_tokens: 1_000_000,
        max_concurrent: 4,
        expires_at_ms: now() + 60_000,
    }
}

pub fn request(model: &str) -> Request {
    let lane = Lane("test".into());
    Request {
        model: model.into(),
        thinking: None,
        effort: "low".into(),
        max_output: 100,
        affinity: Affinity::Lane(lane.clone()),
        lane,
        tools: vec![],
        instructions: Instructions::default(),
        messages: vec![ConversationItem {
            role: Role::User,
            blocks: vec![Block::Text(PROMPT.into())],
        }],
        shape: None,
    }
}

/// One conversation of a worker, through its own hub connection.
pub struct Worker {
    pub connection: HubConnection,
    pub route: Route,
    pub gateway: Gateway,
    pub seen: Arc<Mutex<Vec<Measurement>>>,
}

impl Worker {
    pub async fn connect(connection: HubConnection, conversation: &str) -> Self {
        let routes = connection.routes().await.unwrap();
        let route = routes.into_iter().next().unwrap();
        let seen: Arc<Mutex<Vec<Measurement>>> = Arc::default();
        let sink = seen.clone();
        let gateway = Gateway::open_hub(
            &connection,
            &route,
            conversation.into(),
            Arc::new(Now),
            move |measured| sink.lock().unwrap().push(measured),
        );
        Self {
            connection,
            route,
            gateway: gateway.unwrap(),
            seen,
        }
    }

    pub async fn ask(&self) -> (Vec<Piece>, Result<Stop, ModelError>) {
        self.ask_until(&Cancel::default()).await
    }

    pub async fn ask_until(&self, cancel: &Cancel) -> (Vec<Piece>, Result<Stop, ModelError>) {
        self.ask_for(&request(&self.route.models[0]), cancel).await
    }

    pub async fn ask_for(
        &self,
        request: &Request,
        cancel: &Cancel,
    ) -> (Vec<Piece>, Result<Stop, ModelError>) {
        let wire = self.gateway.wire(request).unwrap();
        let mut pieces = Vec::new();
        let mut stream = match self.gateway.send(&wire, cancel).await {
            Ok(stream) => stream,
            Err(error) => return (pieces, Err(error)),
        };
        while let Some(piece) = stream.next().await {
            match piece {
                Ok(Piece::End(stop)) => return (pieces, Ok(stop)),
                Ok(piece) => pieces.push(piece),
                Err(error) => return (pieces, Err(error)),
            }
        }
        panic!("the answer ended without a result");
    }

    pub fn account(&self) -> Option<String> {
        let seen = self.seen.lock().unwrap();
        seen.last().unwrap().usage.account.clone()
    }

    /// The raw request, for tests that choose their own attempt ID.
    pub fn attempt(&self, id: &str) -> Attempt {
        let wire = self.gateway.wire(&request(&self.route.models[0])).unwrap();
        Attempt {
            attempt_id: id.into(),
            conversation: "talk".into(),
            route: self.route.name.clone(),
            format: self.route.format,
            previous_account: None,
            bytes: String::from_utf8(wire.bytes.clone()).unwrap(),
            plain: (wire.plain != wire.bytes).then(|| String::from_utf8(wire.plain).unwrap()),
            ends: wire.ends,
            marks: wire.marks,
        }
    }

    pub fn post(&self, attempt: &Attempt) -> reqwest::RequestBuilder {
        http()
            .post(format!("{}/riya/v1/attempts", self.connection.url))
            .bearer_auth(&self.connection.token)
            .body(serde_json::to_vec(attempt).unwrap())
    }

    pub async fn record(&self, id: &str) -> Record {
        self.connection.record(id).await.unwrap().unwrap()
    }
}

pub fn http() -> reqwest::Client {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    reqwest::ClientBuilder::default()
        .no_proxy()
        .build()
        .unwrap()
}
