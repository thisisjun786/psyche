// SPDX-License-Identifier: AGPL-3.0-only
//! A server behind one Streamable HTTP address. Each message is a POST. The
//! answer is JSON or a stream of events.
use super::{Failure, reply, tools_changed};
use crate::output::MAX_BYTES;
use reqwest::{
    Client, ClientBuilder, Method, RequestBuilder, Response, StatusCode, Url,
    header::{ACCEPT, CONTENT_TYPE},
};
use serde_json::Value;
use std::sync::{
    Mutex, PoisonError,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

const SESSION: &str = "Mcp-Session-Id";
/// A notification has no answer worth waiting for.
const NOTICE: Duration = Duration::from_secs(5);
const PAUSE: Duration = Duration::from_secs(1);

pub(super) struct Http {
    client: Client,
    url: Url,
    token: Option<String>,
    version: Option<String>,
    session: Mutex<Option<String>>,
    changed: AtomicBool,
}

fn loopback(url: &Url) -> bool {
    let host = url.host_str().unwrap_or_default();
    let address = host.trim_matches(['[', ']']).parse::<std::net::IpAddr>();
    host == "localhost" || address.is_ok_and(|ip| ip.is_loopback())
}

impl Http {
    pub fn new(url: &str, token_env: Option<&str>) -> Result<Self, String> {
        let url = Url::parse(url).map_err(|_| "invalid address")?;
        let token = match token_env {
            Some(name) => Some(std::env::var(name).map_err(|_| format!("set {name} first"))?),
            None => None,
        };
        // reqwest is built without a TLS provider and panics if there is none.
        if rustls::crypto::CryptoProvider::get_default().is_none() {
            let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        }
        // A redirect could carry the token elsewhere, and a silent retry could
        // repeat a call.
        let mut client = ClientBuilder::default()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never());
        if loopback(&url) {
            client = client.no_proxy();
        }
        Ok(Self {
            client: client.build().map_err(|_| "no HTTP client")?,
            url,
            token,
            version: None,
            session: Mutex::default(),
            changed: AtomicBool::new(false),
        })
    }

    /// Name the revision the server chose from now on.
    pub fn agree(&mut self, version: &str) {
        self.version = Some(version.into());
    }

    pub fn changed(&self) -> bool {
        self.changed.swap(false, Ordering::AcqRel)
    }

    fn session(&self) -> Option<String> {
        let session = self.session.lock();
        session.unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn ask(&self, method: Method) -> RequestBuilder {
        let mut request = self.client.request(method, self.url.clone());
        if let Some(token) = &self.token {
            request = request.bearer_auth(token);
        }
        if let Some(version) = &self.version {
            request = request.header("MCP-Protocol-Version", version);
        }
        if let Some(session) = self.session() {
            request = request.header(SESSION, session);
        }
        request
    }

    async fn post(&self, message: &Value) -> Result<Response, Failure> {
        let request = self
            .ask(Method::POST)
            .header(CONTENT_TYPE, "application/json")
            .header(ACCEPT, "application/json, text/event-stream")
            .body(message.to_string());
        let response = request.send().await.map_err(|error| {
            // Never repeat the address. It can hold a key.
            if error.is_connect() || error.is_builder() {
                Failure::Refused("the server cannot be reached".into())
            } else {
                Failure::Lost("the connection broke".into())
            }
        })?;
        self.accepted(response)
    }

    fn accepted(&self, response: Response) -> Result<Response, Failure> {
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        if status == StatusCode::NOT_FOUND && self.session().is_some() {
            return Err(Failure::Expired);
        }
        let text = format!("the server answered HTTP {}", status.as_u16());
        Err(match status.as_u16() {
            401 | 403 => Failure::Refused(format!("{text}. Check its token_env")),
            // Something in front of the server gave up on it.
            500.. => Failure::Lost(text),
            _ => Failure::Refused(text),
        })
    }

    pub async fn notify(&self, message: &Value) {
        let _ = tokio::time::timeout(NOTICE, self.post(message)).await;
    }

    pub async fn request(&self, id: u64, message: &Value) -> Result<Value, Failure> {
        let mut response = self.post(message).await?;
        if let Some(session) = response.headers().get(SESSION)
            && let Ok(session) = session.to_str()
        {
            let mut held = self.session.lock().unwrap_or_else(PoisonError::into_inner);
            *held = Some(session.into());
        }
        let kind = response.headers().get(CONTENT_TYPE);
        let streams = kind
            .and_then(|kind| kind.to_str().ok())
            .is_some_and(|kind| kind.starts_with("text/event-stream"));
        if !streams {
            let mut body = Vec::new();
            while let Some(part) = chunk(&mut response).await? {
                body.extend_from_slice(part.as_ref());
                if body.len() > MAX_BYTES {
                    return Err(Failure::Lost("the answer is too large".into()));
                }
            }
            let answer: Value = serde_json::from_slice(&body)
                .map_err(|_| Failure::Lost("the answer is not a message".into()))?;
            if answer["id"] != id {
                return Err(Failure::Lost("the answer belongs to another call".into()));
            }
            return Ok(answer);
        }
        let mut events = Events::default();
        loop {
            // A broken stream continues below, like one the server closed.
            while let Ok(Some(part)) = chunk(&mut response).await {
                for text in events.add(part.as_ref())? {
                    let Ok(message) = serde_json::from_str::<Value>(&text) else {
                        continue;
                    };
                    if message.get("method").is_none() && message["id"] == id {
                        return Ok(message);
                    }
                    if tools_changed(&message) {
                        self.changed.store(true, Ordering::Release);
                    }
                    if let Some(reply) = reply(&message) {
                        self.notify(&reply).await;
                    }
                }
            }
            // A server may close a stream and let us read on from its last
            // event. That sends nothing again. The caller bounds the time.
            let Some(last) = events.resume() else {
                return Err(Failure::Lost("the answer ended early".into()));
            };
            tokio::time::sleep(events.pause.unwrap_or(PAUSE)).await;
            let request = self
                .ask(Method::GET)
                .header(ACCEPT, "text/event-stream")
                .header("Last-Event-ID", last);
            let again = request
                .send()
                .await
                .ok()
                .filter(|r| r.status().is_success());
            response = again.ok_or_else(|| Failure::Lost("the answer ended early".into()))?;
        }
    }
}

async fn chunk(response: &mut Response) -> Result<Option<impl AsRef<[u8]> + use<>>, Failure> {
    let part = response.chunk().await;
    part.map_err(|_| Failure::Lost("the connection broke".into()))
}

/// The data of each event in a `text/event-stream` body.
#[derive(Default)]
struct Events {
    line: Vec<u8>,
    data: String,
    /// The name of the event being read. It counts once the event is complete.
    id: Option<String>,
    last: Option<String>,
    pause: Option<Duration>,
}

impl Events {
    fn add(&mut self, bytes: &[u8]) -> Result<Vec<String>, Failure> {
        let mut found = Vec::new();
        for part in bytes.split_inclusive(|&b| b == b'\n') {
            self.line.extend_from_slice(part);
            if self.line.len() + self.data.len() > MAX_BYTES {
                return Err(Failure::Lost("the answer is too large".into()));
            }
            if part.last() != Some(&b'\n') {
                break;
            }
            let line = String::from_utf8_lossy(&self.line).into_owned();
            self.line.clear();
            let line = line.trim_end_matches(['\r', '\n']);
            if line.is_empty() {
                if let Some(id) = self.id.take() {
                    self.last = Some(id);
                }
                if !self.data.is_empty() {
                    found.push(std::mem::take(&mut self.data));
                }
                continue;
            }
            let (field, value) = line.split_once(':').unwrap_or((line, ""));
            let value = value.strip_prefix(' ').unwrap_or(value);
            match field {
                "data" => {
                    if !self.data.is_empty() {
                        self.data.push('\n');
                    }
                    self.data.push_str(value);
                }
                "id" => self.id = Some(value.into()),
                "retry" => self.pause = value.parse().ok().map(Duration::from_millis),
                _ => {}
            }
        }
        Ok(found)
    }

    /// Where to read on, once for each event. An unfinished one starts over.
    fn resume(&mut self) -> Option<String> {
        self.line.clear();
        self.data.clear();
        self.id = None;
        self.last.take().filter(|last| !last.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_survive_any_split_of_the_stream() {
        let stream =
            "id: 7\r\nretry: 20\r\ndata: {\"a\":\r\ndata: \"é\"}\r\n\r\n: note\n\ndata:x\n\n";
        for size in 1..stream.len() {
            let mut events = Events::default();
            let mut found = Vec::new();
            for part in stream.as_bytes().chunks(size) {
                found.extend(events.add(part).ok().unwrap());
            }
            assert_eq!(found, ["{\"a\":\n\"é\"}", "x"]);
            assert_eq!(events.pause, Some(Duration::from_millis(20)));
            assert_eq!(events.resume().as_deref(), Some("7"));
            assert_eq!(events.resume(), None);
        }
    }

    #[test]
    fn an_event_that_broke_off_is_read_again() {
        let mut events = Events::default();
        let whole = events.add(b"id: 1\ndata: a\n\nid: 2\ndata: b\n");
        assert_eq!(whole.ok().unwrap(), ["a"]);
        assert_eq!(events.resume().as_deref(), Some("1"));
        assert_eq!(events.resume(), None);
    }
}
