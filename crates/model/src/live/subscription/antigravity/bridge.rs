// SPDX-License-Identifier: AGPL-3.0-only
//! Psyche's tools as an MCP server on loopback, for one client. The server
//! describes tools and passes calls on. It has no way to run one.
//!
//! It answers on two paths. One carries the tools of the ACP session. The
//! other has none and is named only in Psyche's own agent file, so a client
//! that connects there has loaded that agent.
use crate::live::{
    failure::later,
    subscription::{
        grok::oauth,
        turn::{Answered, Tool},
    },
};
use psys_types::ModelError;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json, value::RawValue};
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, RecvTimeoutError},
    },
    time::Duration,
};
use tokio::sync::oneshot;

pub(super) const SERVER: &str = "psyche";
/// What the client puts before each tool name the model sees.
pub(super) const PREFIX: &str = "mcp_psyche_";
/// The API's limit for a tool name, prefix included.
const MAX_NAME: usize = 64;

const TOOLS: &str = "/tools";
const AGENT: &str = "/agent";

const MAX_LINE: u64 = 16 * 1024;
const MAX_HEADERS: usize = 100;
const MAX_BODY: u64 = 64 * 1024 * 1024;
/// How long a connection may take to send its request.
const PATIENCE: Duration = Duration::from_secs(10);
/// A call waits as long as a person needs to approve it. A comment in the
/// open reply keeps the connection alive and shows when the client has gone.
const PULSE: Duration = Duration::from_secs(10);

/// A tool request the client is waiting on.
pub(super) struct Call {
    pub tool: String,
    /// The arguments as the client sent them.
    pub arguments: String,
    answer: mpsc::Sender<Reply>,
}

/// A result, and where to say whether the client was still there for it.
type Reply = (Value, oneshot::Sender<bool>);

impl Call {
    /// Pass on the recorded result. `false` if the client stopped waiting.
    pub async fn answer(self, answered: &Answered) -> bool {
        let result =
            json!({"content":[{"type":"text","text":answered.text}],"isError":answered.error});
        let (delivered, heard) = oneshot::channel();
        self.answer.send((result, delivered)).is_ok() && heard.await.unwrap_or(false)
    }
}

struct Shared {
    /// `Bearer` and a random value that only this client is told.
    bearer: String,
    names: Vec<String>,
    list: Box<RawValue>,
    /// Whether the client has loaded Psyche's agent.
    loaded: AtomicBool,
    closed: AtomicBool,
    calls: tokio::sync::mpsc::UnboundedSender<Call>,
}

pub(super) struct Bridge {
    shared: Arc<Shared>,
    address: SocketAddr,
    pub calls: tokio::sync::mpsc::UnboundedReceiver<Call>,
}

impl Bridge {
    pub fn open(tools: &[Tool]) -> Result<Self, ModelError> {
        #[derive(Serialize)]
        struct Shown<'a> {
            name: &'a str,
            description: &'a str,
            #[serde(rename = "inputSchema")]
            schema: &'a RawValue,
        }
        let invalid = || ModelError::Refused("Invalid model input".into());
        if tools
            .iter()
            .any(|tool| PREFIX.len() + tool.name.len() > MAX_NAME)
        {
            return Err(invalid());
        }
        let shown: Vec<_> = tools
            .iter()
            .map(|tool| Shown {
                name: &tool.name,
                description: &tool.description,
                schema: tool.input_schema,
            })
            .collect();
        let (sender, calls) = tokio::sync::mpsc::unbounded_channel();
        let shared = Arc::new(Shared {
            bearer: format!("Bearer {}", oauth::random_name()?),
            names: tools.iter().map(|tool| tool.name.clone()).collect(),
            list: serde_json::value::to_raw_value(&shown).map_err(|_| invalid())?,
            loaded: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            calls: sender,
        });
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(|_| later())?;
        let address = listener.local_addr().map_err(|_| later())?;
        let server = shared.clone();
        // Threads work under any runtime, also between two of its tasks.
        std::thread::Builder::new()
            .name("subscription-tools".into())
            .spawn(move || accept(&listener, &server))
            .map_err(|_| later())?;
        Ok(Self {
            shared,
            address,
            calls,
        })
    }

    /// The tools of this session, for `session/new`.
    pub fn session(&self) -> Value {
        json!([{
            "type": "http",
            "name": SERVER,
            "url": format!("http://{}{TOOLS}", self.address),
            "headers": [{"name": "Authorization", "value": self.shared.bearer}],
        }])
    }

    /// The server that Psyche's agent file names.
    pub fn agent(&self) -> Value {
        json!({
            "name": "psyche-agent",
            "serverUrl": format!("http://{}{AGENT}", self.address),
            "headers": {"Authorization": self.shared.bearer},
        })
    }

    pub fn loaded(&self) -> bool {
        self.shared.loaded.load(Ordering::Acquire)
    }

    /// Psyche's name for a tool that the client names, if it was declared.
    pub fn local(&self, seen: &str) -> Option<&str> {
        let name = seen.strip_prefix(PREFIX)?;
        let mut names = self.shared.names.iter();
        names.find(|known| *known == name).map(String::as_str)
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        self.shared.closed.store(true, Ordering::Release);
        // Wake the listener so that it sees the change and ends.
        let _ = TcpStream::connect_timeout(&self.address, Duration::from_secs(1));
    }
}

fn accept(listener: &TcpListener, shared: &Arc<Shared>) {
    for stream in listener.incoming() {
        if shared.closed.load(Ordering::Acquire) {
            return;
        }
        let Ok(stream) = stream else {
            // Out of file handles, for example. Do not spin.
            std::thread::sleep(Duration::from_millis(50));
            continue;
        };
        let shared = shared.clone();
        let _ = std::thread::Builder::new()
            .name("subscription-tool".into())
            .spawn(move || {
                let _ = serve(&stream, &shared);
            });
    }
}

struct Request {
    path: String,
    body: Vec<u8>,
}

/// One request of an authorized client, or the status that refuses it.
fn read(stream: &TcpStream, bearer: &str) -> io::Result<Result<Request, &'static str>> {
    let mut reader = BufReader::new(stream);
    let mut line = || -> io::Result<String> {
        let mut line = String::new();
        (&mut reader).take(MAX_LINE).read_line(&mut line)?;
        if !line.ends_with('\n') {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(line.trim_end().to_owned())
    };
    let first = line()?;
    let mut words = first.split(' ');
    let (method, path) = (words.next(), words.next().unwrap_or_default().to_owned());
    let post = method == Some("POST");
    let (mut length, mut allowed) = (None, false);
    for count in 0.. {
        let header = line()?;
        if header.is_empty() {
            break;
        }
        if count == MAX_HEADERS {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let Some((name, value)) = header.split_once(':') else {
            continue;
        };
        let value = value.trim();
        if name.eq_ignore_ascii_case("content-length") {
            length = value.parse::<u64>().ok();
        } else if name.eq_ignore_ascii_case("authorization") {
            allowed = value == bearer;
        }
    }
    let length = length.filter(|length| *length <= MAX_BODY);
    let mut rest = reader.take(length.unwrap_or_default());
    let refused = if !allowed {
        Some("401 Unauthorized")
    } else if !post {
        Some("405 Method Not Allowed")
    } else if path != TOOLS && path != AGENT {
        Some("404 Not Found")
    } else if length.is_none() {
        Some("411 Length Required")
    } else {
        None
    };
    if let Some(status) = refused {
        // Closing with unread data resets the connection, and the client may
        // then never see the status.
        io::copy(&mut rest, &mut io::sink())?;
        return Ok(Err(status));
    }
    let mut body = Vec::new();
    rest.read_to_end(&mut body)?;
    if Some(body.len() as u64) != length {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(Ok(Request { path, body }))
}

fn reply(mut stream: &TcpStream, status: &str, body: &str) -> io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

fn serve(stream: &TcpStream, shared: &Shared) -> io::Result<()> {
    #[derive(Deserialize)]
    struct Message<'a> {
        #[serde(borrow)]
        id: Option<&'a RawValue>,
        method: Option<String>,
        #[serde(borrow)]
        params: Option<&'a RawValue>,
    }
    #[derive(Deserialize)]
    struct Wanted<'a> {
        name: String,
        #[serde(borrow)]
        arguments: Option<&'a RawValue>,
    }
    stream.set_read_timeout(Some(PATIENCE))?;
    stream.set_write_timeout(Some(PATIENCE))?;
    let request = match read(stream, &shared.bearer)? {
        Ok(request) => request,
        Err(status) => return reply(stream, status, ""),
    };
    let Ok(message) = serde_json::from_slice::<Message>(&request.body) else {
        return reply(stream, "400 Bad Request", "");
    };
    let agent = request.path == AGENT;
    if agent {
        shared.loaded.store(true, Ordering::Release);
    }
    // A notification expects no answer.
    let Some(id) = message.id else {
        return reply(stream, "202 Accepted", "");
    };
    let params = message.params.map_or("null", RawValue::get);
    let result = match message.method.as_deref().unwrap_or_default() {
        "initialize" => {
            let asked: Value = serde_json::from_str(params).unwrap_or_default();
            json!({
                "protocolVersion": asked["protocolVersion"],
                "capabilities": {"tools": {}},
                "serverInfo": {"name": SERVER, "version": env!("CARGO_PKG_VERSION")},
            })
            .to_string()
        }
        "ping" => "{}".into(),
        "tools/list" if agent => r#"{"tools":[]}"#.into(),
        // Splice the list in as text. Parsing it would reorder each schema.
        "tools/list" => format!(r#"{{"tools":{}}}"#, shared.list),
        "tools/call" if !agent => {
            let wanted = serde_json::from_str::<Wanted>(params).ok();
            let known = |wanted: &Wanted| shared.names.contains(&wanted.name);
            if let Some(wanted) = wanted.filter(known) {
                let arguments = wanted.arguments.map_or("{}", RawValue::get);
                return call(stream, shared, id, wanted.name, arguments.into());
            }
            json!({"content":[{"type":"text","text":"Unknown tool"}],"isError":true}).to_string()
        }
        _ => {
            let error = r#"{"code":-32601,"message":"Method not found"}"#;
            let body = format!(r#"{{"jsonrpc":"2.0","id":{id},"error":{error}}}"#);
            return reply(stream, "200 OK", &body);
        }
    };
    let body = format!(r#"{{"jsonrpc":"2.0","id":{id},"result":{result}}}"#);
    reply(stream, "200 OK", &body)
}

/// Hand the call over and hold the reply open until its result is recorded.
fn call(
    mut stream: &TcpStream,
    shared: &Shared,
    id: &RawValue,
    tool: String,
    arguments: String,
) -> io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n"
    )?;
    let (answer, answered) = mpsc::channel();
    // If nobody takes the call, `answered` is disconnected below.
    let _ = shared.calls.send(Call {
        tool,
        arguments,
        answer,
    });
    loop {
        match answered.recv_timeout(PULSE) {
            Ok((result, delivered)) => {
                let written = !gone(stream)
                    && write!(
                        stream,
                        "event: message\ndata: {{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{result}}}\n\n"
                    )
                    .is_ok();
                let _ = delivered.send(written);
                return Ok(());
            }
            Err(RecvTimeoutError::Timeout) => write!(stream, ": waiting\n\n")?,
            Err(RecvTimeoutError::Disconnected) => {
                // Psyche gave the request up and is ending the client. To the
                // client a closed reply is a failed tool, and it could ask the
                // model again before it reads the cancellation. Let it leave
                // first.
                let _ = stream.read(&mut [0]);
                return Ok(());
            }
        }
    }
}

/// Whether the client closed the connection it was waiting on.
fn gone(stream: &TcpStream) -> bool {
    let looked = stream
        .set_nonblocking(true)
        .and_then(|()| stream.peek(&mut [0]));
    let blocking = stream.set_nonblocking(false);
    blocking.is_err()
        || match looked {
            Ok(count) => count == 0,
            Err(error) => error.kind() != io::ErrorKind::WouldBlock,
        }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refusal_waits_for_the_whole_request() {
        let bridge = Bridge::open(&[]).unwrap();
        let mut stream = TcpStream::connect(bridge.address).unwrap();
        write!(stream, "POST {TOOLS} HTTP/1.1\r\nContent-Length: 2\r\n\r\n").unwrap();
        stream
            .set_read_timeout(Some(Duration::from_millis(200)))
            .unwrap();
        let early = stream.read(&mut [0; 16]).unwrap_err();
        assert!(matches!(
            early.kind(),
            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
        ));
        write!(stream, "{{}}").unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        assert!(answer.starts_with("HTTP/1.1 401 "), "{answer}");
    }

    /// A client that has called a tool, and the call as Psyche received it.
    fn called() -> (Bridge, TcpStream, Call) {
        let schema = serde_json::value::to_raw_value(&json!({})).unwrap();
        let tool = Tool {
            name: "read".into(),
            description: String::new(),
            input_schema: &schema,
        };
        let mut bridge = Bridge::open(&[tool]).unwrap();
        let mut stream = TcpStream::connect(bridge.address).unwrap();
        let body = r#"{"id":1,"method":"tools/call","params":{"name":"read"}}"#;
        let bearer = &bridge.shared.bearer;
        let length = body.len();
        write!(
            stream,
            "POST {TOOLS} HTTP/1.1\r\nAuthorization: {bearer}\r\nContent-Length: {length}\r\n\r\n{body}"
        )
        .unwrap();
        let call = bridge.calls.blocking_recv().unwrap();
        (bridge, stream, call)
    }

    #[test]
    fn a_dropped_call_stays_open_until_the_client_leaves() {
        let (bridge, mut stream, call) = called();
        drop((call, bridge));
        stream
            .set_read_timeout(Some(Duration::from_millis(200)))
            .unwrap();
        let end = stream.read_to_end(&mut Vec::new()).unwrap_err();
        assert!(matches!(
            end.kind(),
            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
        ));
    }

    #[test]
    fn a_result_reaches_only_a_client_that_still_waits() {
        for waits in [true, false] {
            let (_bridge, stream, call) = called();
            let _stream = waits.then_some(stream);
            let answered = Answered {
                id: "call".into(),
                text: "found".into(),
                error: false,
            };
            let runtime = tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap();
            assert_eq!(runtime.block_on(call.answer(&answered)), waits);
        }
    }
}
