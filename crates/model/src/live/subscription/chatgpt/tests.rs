// SPDX-License-Identifier: AGPL-3.0-only
//! Every server here is local. No test contacts OpenAI.
use super::{account::*, limits::Reading, *};
use crate::Clock;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use psyche_types::At;
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

mod sending;
mod signing_in;
mod slots;

/// Unix seconds that tests with their own clock start from.
const NOW: u64 = 1_800_000_000;

struct Fixed(AtomicU64);
impl Fixed {
    fn new() -> Arc<Self> {
        Arc::new(Self(AtomicU64::new(NOW)))
    }
    fn read(self: &Arc<Self>) -> impl Fn() -> u64 + Send + Sync + 'static {
        let clock = self.clone();
        move || clock.now().0
    }
    fn advance(&self, seconds: u64) {
        self.0.fetch_add(seconds, Ordering::SeqCst);
    }
}
impl Clock for Fixed {
    fn now(&self) -> At {
        At(self.0.load(Ordering::SeqCst) * 1000)
    }
}

#[derive(Clone, Debug)]
struct Seen {
    path: String,
    head: String,
    body: String,
}
impl Seen {
    fn header(&self, name: &str) -> Option<&str> {
        self.head.lines().find_map(|line| {
            let (key, value) = line.split_once(": ")?;
            key.eq_ignore_ascii_case(name).then_some(value)
        })
    }
    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap()
    }
}

/// A reply: status with any extra header lines, then the body.
type Reply = (String, String);
fn ok(body: impl ToString) -> Reply {
    ("200 OK".into(), body.to_string())
}
fn status(line: &str, body: impl ToString) -> Reply {
    (line.into(), body.to_string())
}

struct Server {
    root: String,
    seen: Arc<Mutex<Vec<Seen>>>,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl Server {
    async fn start(answer: impl Fn(&Seen) -> Reply + Send + Sync + 'static) -> Self {
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let root = format!("http://{}", socket.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (log, answer) = (seen.clone(), Arc::new(answer));
        let task = tokio::spawn(async move {
            loop {
                let (mut stream, _) = socket.accept().await.unwrap();
                let (log, answer) = (log.clone(), answer.clone());
                tokio::spawn(async move {
                    let mut raw = Vec::new();
                    let seen = loop {
                        if stream.read_buf(&mut raw).await.unwrap_or(0) == 0 {
                            return;
                        }
                        let text = String::from_utf8_lossy(&raw);
                        let Some((head, body)) = text.split_once("\r\n\r\n") else {
                            continue;
                        };
                        let seen = Seen {
                            path: head.split(' ').nth(1).unwrap().into(),
                            head: head.into(),
                            body: body.into(),
                        };
                        let length = seen
                            .header("content-length")
                            .map_or(0, |n| n.parse::<usize>().unwrap());
                        if body.len() >= length {
                            break seen;
                        }
                    };
                    let (status, body) = answer(&seen);
                    log.lock().unwrap().push(seen);
                    let reply = format!(
                        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(reply.as_bytes()).await;
                });
            }
        });
        Self { root, seen, task }
    }
    fn endpoints(&self) -> Endpoints {
        Endpoints {
            issuer: self.root.clone(),
            api: self.root.clone(),
        }
    }
    fn count(&self, path: &str) -> usize {
        self.to(path).len()
    }
    fn to(&self, path: &str) -> Vec<Seen> {
        let seen = self.seen.lock().unwrap();
        seen.iter().filter(|r| r.path == path).cloned().collect()
    }
}

/// An unsigned token shaped like the provider's. `name` makes it unique.
fn token(name: &str, account: &str, expires: u64) -> String {
    token_of(name, account, "user", expires)
}

fn token_of(name: &str, account: &str, user: &str, expires: u64) -> String {
    let claims = json!({
        "exp": expires,
        "jti": name,
        "https://api.openai.com/auth": {"chatgpt_account_id": account, "chatgpt_user_id": user},
    });
    let payload = URL_SAFE_NO_PAD.encode(claims.to_string());
    format!("eyJhbGciOiJub25lIn0.{payload}.sig-{name}")
}

fn slot(folder: &Path, name: &str, access: &str, account: &str) -> PathBuf {
    let file = folder.join(name).join("chatgpt.json");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    let tokens = oauth::Tokens {
        access: access.into(),
        refresh: format!("refresh-{name}"),
        account: account.into(),
        fedramp: false,
    };
    store::write(&file, &tokens).unwrap();
    file
}

#[cfg(unix)]
fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
fn the_official_service_is_the_only_default() {
    let official = Endpoints::default();
    assert_eq!(
        official.responses(),
        "https://chatgpt.com/backend-api/codex/responses"
    );
    assert_eq!(official.issuer, "https://auth.openai.com");
}
