// SPDX-License-Identifier: AGPL-3.0-only
//! Tools of external servers that speak the Model Context Protocol.
//!
//! [`Servers`] connects on first use, so a server nobody asks for never starts.
//! It decides nothing: the host's gate has allowed a call before
//! [`Servers::call`] sends it, and it sends each allowed call once.
use psys_types::{ActResult, Json, Tool};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::{
    Arc, Mutex, PoisonError,
    atomic::{AtomicU64, Ordering},
};
use std::time::Duration;

mod find;
mod http;
mod stdio;

pub use find::{CALL, FIND, called, discovery};

/// Revisions with the `initialize` handshake. The first one is offered.
const VERSIONS: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
/// Between a server and its tool in a name the model uses. No built-in tool has it.
const BETWEEN: &str = "__";
/// The longest tool name that every provider takes.
const LONGEST: usize = 64;
/// Starting can include a download by a package runner.
const START: Duration = Duration::from_secs(60);
const PAGES: usize = 100;
/// The host's own settings hold gateway keys and database addresses.
const PRIVATE: [&str; 3] = ["PSYCHE_", "ICARUS_", "RIYA_"];

/// How to reach a server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Link {
    /// A program this process starts, in the session's folder.
    Stdio {
        /// A name to look up in `PATH`, or an absolute path.
        command: String,
        args: Vec<String>,
        /// Variables of this process that the server also gets.
        env: Vec<String>,
    },
    /// A Streamable HTTP endpoint.
    Http {
        url: String,
        /// The variable of this process that holds a bearer token.
        token_env: Option<String>,
    },
}

/// One external server that the host has chosen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Server {
    /// Small letters, digits and `-`. It starts the name of each tool.
    pub name: String,
    /// What it is for, in a line the model reads.
    pub about: String,
    pub link: Link,
    /// Put every tool into the opening instead of behind [`FIND`].
    pub eager: bool,
    /// How long one call may take.
    pub timeout: Duration,
}

impl Server {
    pub const TIMEOUT: Duration = Duration::from_secs(120);

    #[must_use]
    pub fn new(name: &str, link: Link) -> Self {
        Self {
            name: name.into(),
            about: String::new(),
            link,
            eager: false,
            timeout: Self::TIMEOUT,
        }
    }

    fn check(&self) -> Result<(), String> {
        let name = &self.name;
        let plain = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-';
        if name.is_empty() || name.len() > 32 || !name.bytes().all(plain) {
            return Err(format!(
                "tool server {name:?}: use up to 32 small letters, digits and -"
            ));
        }
        let variables: Vec<_> = match &self.link {
            Link::Stdio { command, env, .. } => {
                if command.is_empty() || (command.contains('/') && !command.starts_with('/')) {
                    return Err(format!(
                        "tool server {name}: the command must be a program name or an absolute path"
                    ));
                }
                env.iter().collect()
            }
            Link::Http { url, token_env } => {
                let valid = reqwest::Url::parse(url)
                    .is_ok_and(|url| matches!(url.scheme(), "http" | "https") && url.has_host());
                if !valid {
                    return Err(format!("tool server {name}: expected an http or https url"));
                }
                token_env.iter().collect()
            }
        };
        for variable in variables {
            if variable.is_empty() || variable.contains(['=', '\0']) {
                return Err(format!("tool server {name}: invalid variable name"));
            }
            if PRIVATE.iter().any(|prefix| variable.starts_with(prefix)) {
                return Err(format!(
                    "tool server {name}: {variable} is private to this program"
                ));
            }
        }
        Ok(())
    }
}

/// Why a request has no result.
enum Failure {
    /// The server never took it, or refused it.
    Refused(String),
    /// It was sent, and nothing says what became of it.
    Lost(String),
    /// The server no longer knows this connection and did nothing.
    Expired,
}

impl Failure {
    fn text(self) -> String {
        match self {
            Self::Refused(text) | Self::Lost(text) => text,
            Self::Expired => "the server ended the connection".into(),
        }
    }
}

/// The result of a response, or its error.
fn result(mut response: Value) -> Result<Value, Failure> {
    if let Some(error) = response.get("error") {
        let text = error["message"].as_str().unwrap_or("the server failed");
        return Err(Failure::Refused(text.into()));
    }
    Ok(response["result"].take())
}

/// Answer what a server asks of us. We declare no capabilities, so only a ping
/// has an answer. `None` for a notification.
fn reply(message: &Value) -> Option<Value> {
    let id = message.get("id")?;
    message.get("method")?;
    Some(if message["method"] == "ping" {
        json!({"jsonrpc":"2.0","id":id,"result":{}})
    } else {
        json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Method not found"}})
    })
}

fn tools_changed(message: &Value) -> bool {
    message["method"] == "notifications/tools/list_changed"
}

enum Wire {
    Stdio(stdio::Stdio),
    Http(http::Http),
}

impl Wire {
    async fn request(&self, id: u64, method: &str, params: Value) -> Result<Value, Failure> {
        let message = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
        let response = match self {
            Self::Stdio(link) => link.request(id, &message).await?,
            Self::Http(link) => link.request(id, &message).await?,
        };
        result(response)
    }

    async fn notify(&self, method: &str, params: Value) {
        let message = json!({"jsonrpc":"2.0","method":method,"params":params});
        match self {
            Self::Stdio(link) => link.notify(&message),
            Self::Http(link) => link.notify(&message).await,
        }
    }

    fn alive(&self) -> bool {
        match self {
            Self::Stdio(link) => link.alive(),
            Self::Http(_) => true,
        }
    }

    /// Whether the server said its tools changed since the last look.
    fn changed(&self) -> bool {
        match self {
            Self::Stdio(link) => link.changed(),
            Self::Http(link) => link.changed(),
        }
    }
}

/// One tool of a connected server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listed {
    /// The name the model and the gate use, such as `files__read_file`.
    pub name: String,
    /// The server's own name for it.
    tool: String,
    pub about: String,
    schema: Value,
}

impl Listed {
    fn read(server: &str, tool: &Value) -> Option<Self> {
        let own = tool["name"].as_str().filter(|name| !name.is_empty())?;
        let mut schema = tool["inputSchema"].clone();
        if !schema.is_object() {
            schema = json!({});
        }
        // Some providers refuse a definition without it.
        schema["type"] = "object".into();
        let about = [&tool["description"], &tool["title"]]
            .into_iter()
            .find_map(Value::as_str);
        Some(Self {
            name: exposed(server, own),
            tool: own.into(),
            about: about.unwrap_or_default().into(),
            schema,
        })
    }

    #[must_use]
    pub fn definition(&self) -> Tool {
        Tool {
            name: self.name.clone(),
            about: self.about.clone(),
            schema: Json(self.schema.to_string()),
        }
    }
}

/// A name that every provider takes. One that had to change ends in a digest of
/// the original, so two tools never share a name and it is the same next time.
fn exposed(server: &str, tool: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    let name = format!("{server}{BETWEEN}{tool}");
    if name.len() <= LONGEST && tool.chars().all(plain) {
        return name;
    }
    let digest = tool.bytes().fold(0x811c_9dc5_u32, |hash, byte| {
        (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193)
    });
    let mut name: String = name
        .chars()
        .map(|c| if plain(c) { c } else { '_' })
        .take(LONGEST - 9)
        .collect();
    let _ = write!(name, "_{digest:08x}");
    name
}

/// The name the model sees for a tool written as `server__tool` with the
/// server's own spelling. A name it already sees stays as it is.
#[must_use]
pub fn shown(name: &str) -> String {
    match name.split_once(BETWEEN) {
        Some((server, tool)) => exposed(server, tool),
        None => name.into(),
    }
}

type Looks = Vec<(Server, Result<Arc<Vec<Listed>>, String>)>;

/// A stopped lookup leaves no task behind that still starts a server.
struct Aborted<T>(Vec<tokio::task::JoinHandle<T>>);

impl<T> Drop for Aborted<T> {
    fn drop(&mut self) {
        self.0.iter().for_each(tokio::task::JoinHandle::abort);
    }
}

struct Open {
    wire: Wire,
    tools: Mutex<Arc<Vec<Listed>>>,
}

impl Open {
    fn tools(&self) -> Arc<Vec<Listed>> {
        let tools = self.tools.lock();
        tools.unwrap_or_else(PoisonError::into_inner).clone()
    }
}

struct Slot {
    server: Server,
    open: tokio::sync::Mutex<Option<Arc<Open>>>,
}

/// The one call a handle waits for, once it was sent.
#[derive(Default)]
pub struct Flight(Mutex<Option<(Arc<Open>, u64)>>);

impl Flight {
    /// Whether the server may be working on the call now.
    #[must_use]
    pub fn sent(&self) -> bool {
        let slot = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        slot.is_some()
    }

    fn get(&self) -> Option<(Arc<Open>, u64)> {
        let slot = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        slot.clone()
    }

    fn set(&self, sent: Option<(Arc<Open>, u64)>) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = sent;
    }
}

/// The external servers of one session. Dropping it ends every program it started.
pub struct Servers {
    slots: Vec<Slot>,
    folder: PathBuf,
    next: AtomicU64,
}

impl Servers {
    /// Programs start in `folder`. Nothing starts or connects yet.
    ///
    /// # Errors
    ///
    /// Names the server whose settings are wrong.
    pub fn new(servers: Vec<Server>, folder: PathBuf) -> Result<Self, String> {
        let mut names = BTreeSet::new();
        for server in &servers {
            server.check()?;
            if !names.insert(&server.name) {
                return Err(format!("tool server {} is named twice", server.name));
            }
        }
        let slots = servers.into_iter().map(|server| Slot {
            server,
            open: tokio::sync::Mutex::default(),
        });
        Ok(Self {
            slots: slots.collect(),
            folder,
            next: AtomicU64::new(1),
        })
    }

    pub fn servers(&self) -> impl Iterator<Item = &Server> {
        self.slots.iter().map(|slot| &slot.server)
    }

    /// Whether [`Self::call`] or [`Self::find`] answers a call of this tool.
    #[must_use]
    pub fn owns(&self, tool: &str) -> bool {
        matches!(tool, FIND | CALL) || self.of(tool).is_some()
    }

    /// The server whose tool has this name, whether it has such a tool or not.
    fn of(&self, tool: &str) -> Option<&Slot> {
        self.slot(tool.split_once(BETWEEN)?.0)
    }

    fn id(&self) -> u64 {
        self.next.fetch_add(1, Ordering::Relaxed)
    }

    /// The tools of one server, connecting first if needed.
    ///
    /// # Errors
    ///
    /// Says why the server cannot be used now. A later call tries again.
    pub async fn tools(&self, server: &str) -> Result<Arc<Vec<Listed>>, String> {
        let slot = self.slot(server).ok_or("there is no such tool server")?;
        Ok(self.open(slot).await?.tools())
    }

    /// The same for several. They start side by side, so one that hangs does
    /// not hold up the others.
    async fn each(self: &Arc<Self>, chosen: impl Fn(&Server) -> bool) -> Looks {
        let looks = self.servers().filter(|server| chosen(server)).cloned();
        let looks = looks.map(|server| {
            let servers = self.clone();
            tokio::spawn(async move {
                let tools = servers.tools(&server.name).await;
                (server, tools)
            })
        });
        let mut looks = Aborted(looks.collect());
        let mut found = Vec::new();
        for look in &mut looks.0 {
            if let Ok(look) = look.await {
                found.push(look);
            }
        }
        found
    }

    /// The tools for a new session's opening: those of every eager server, and
    /// [`discovery`] for the rest. Connects to the eager servers only. The
    /// second list says which of them could not be reached.
    pub async fn opening(self: &Arc<Self>) -> (Vec<Tool>, Vec<String>) {
        let (mut tools, mut absent) = (Vec::new(), Vec::new());
        for (_, listed) in self.each(|server| server.eager).await {
            match listed {
                Ok(listed) => tools.extend(listed.iter().map(Listed::definition)),
                Err(why) => absent.push(why),
            }
        }
        tools.extend(discovery(self.servers()));
        (tools, absent)
    }

    fn slot(&self, server: &str) -> Option<&Slot> {
        self.slots.iter().find(|slot| slot.server.name == server)
    }

    async fn open(&self, slot: &Slot) -> Result<Arc<Open>, String> {
        let mut held = slot.open.lock().await;
        if let Some(open) = held.as_ref().filter(|open| open.wire.alive()) {
            if !open.wire.changed() {
                return Ok(open.clone());
            }
            let listed = tokio::time::timeout(START, self.list(&slot.server, &open.wire)).await;
            if let Ok(Ok(tools)) = listed {
                *open.tools.lock().unwrap_or_else(PoisonError::into_inner) = Arc::new(tools);
                return Ok(open.clone());
            }
        }
        *held = None;
        let connected = tokio::time::timeout(START, self.connect(&slot.server))
            .await
            .unwrap_or_else(|_| Err(format!("no answer within {} seconds", START.as_secs())));
        let open = Arc::new(connected.map_err(|why| format!("{}: {why}", slot.server.name))?);
        *held = Some(open.clone());
        Ok(open)
    }

    async fn connect(&self, server: &Server) -> Result<Open, String> {
        let mut wire = match &server.link {
            Link::Stdio { command, args, env } => {
                Wire::Stdio(stdio::Stdio::start(command, args, env, &self.folder)?)
            }
            Link::Http { url, token_env } => {
                Wire::Http(http::Http::new(url, token_env.as_deref())?)
            }
        };
        let client = json!({"name":"psyche","version":env!("CARGO_PKG_VERSION")});
        let params = json!({"protocolVersion":VERSIONS[0],"capabilities":{},"clientInfo":client});
        let hello = match wire.request(self.id(), "initialize", params).await {
            Ok(hello) => hello,
            Err(failure) => {
                let mut text = failure.text();
                if let Wire::Stdio(link) = &wire {
                    text.push_str(&link.diagnosis());
                }
                return Err(text);
            }
        };
        let version = hello["protocolVersion"].as_str().unwrap_or_default();
        if !VERSIONS.contains(&version) {
            return Err(format!("unsupported protocol version {version:?}"));
        }
        if let Wire::Http(link) = &mut wire {
            link.agree(version);
        }
        wire.notify("notifications/initialized", json!({})).await;
        let tools = if hello["capabilities"]["tools"].is_object() {
            self.list(server, &wire).await?
        } else {
            Vec::new()
        };
        Ok(Open {
            wire,
            tools: Mutex::new(Arc::new(tools)),
        })
    }

    async fn list(&self, server: &Server, wire: &Wire) -> Result<Vec<Listed>, String> {
        let mut tools = Vec::new();
        let mut params = json!({});
        for _ in 0..PAGES {
            let page = wire.request(self.id(), "tools/list", params).await;
            let page = page.map_err(Failure::text)?;
            let listed = page["tools"].as_array().into_iter().flatten();
            tools.extend(listed.filter_map(|tool| Listed::read(&server.name, tool)));
            match page["nextCursor"].as_str() {
                Some(cursor) => params = json!({ "cursor": cursor }),
                None => {
                    let mut names = BTreeSet::new();
                    tools.retain(|tool: &Listed| names.insert(tool.name.clone()));
                    return Ok(tools);
                }
            }
        }
        Err("the list of tools does not end".into())
    }

    /// Send one call the host has allowed. `args` is its JSON object as text.
    ///
    /// Only a missing connection or an expired one is set up again, since the
    /// server did nothing then. Any other loss leaves the outcome unknown.
    pub async fn call(&self, name: &str, args: &str, flight: &Flight) -> ActResult {
        let failed = |why: String| ActResult::Failed(why);
        let Ok(args @ Value::Object(_)) = serde_json::from_str::<Value>(args) else {
            return failed("the arguments must be a JSON object".into());
        };
        let unknown = || failed(format!("There is no tool {name}. Look it up with {FIND}."));
        let Some(slot) = self.of(name) else {
            return unknown();
        };
        for last in [false, true] {
            let open = match self.open(slot).await {
                Ok(open) => open,
                Err(why) => return failed(why),
            };
            let tools = open.tools();
            let Some(tool) = tools.iter().find(|tool| tool.name == name) else {
                return unknown();
            };
            let id = self.id();
            let params = json!({"name":tool.tool,"arguments":args});
            flight.set(Some((open.clone(), id)));
            let sent = open.wire.request(id, "tools/call", params);
            let answer = tokio::time::timeout(slot.server.timeout, sent).await;
            let Ok(answer) = answer else {
                self.abort(flight).await;
                let seconds = slot.server.timeout.as_secs();
                return uncertain(&format!("{name} did not answer within {seconds} seconds"));
            };
            flight.set(None);
            match answer {
                Ok(result) => return outcome(&result),
                Err(Failure::Expired) if !last => self.forget(&open).await,
                Err(Failure::Lost(why)) => return uncertain(&why),
                Err(failure) => return failed(failure.text()),
            }
        }
        unreachable!("the second attempt returns")
    }

    async fn forget(&self, open: &Arc<Open>) {
        for slot in &self.slots {
            let mut held = slot.open.lock().await;
            if held.as_ref().is_some_and(|held| Arc::ptr_eq(held, open)) {
                *held = None;
            }
        }
    }

    /// Give up on a call that is still out. A program ends with everything it
    /// started, and starts again when it is next needed. A remote server is
    /// told, and may still finish. False if a process could not be ended.
    ///
    /// The call counts as sent until this returns, so a stop that interrupts it
    /// still knows that the outcome is open.
    pub async fn abort(&self, flight: &Flight) -> bool {
        let Some((open, id)) = flight.get() else {
            return true;
        };
        let params = json!({"requestId":id,"reason":"The caller stopped waiting."});
        open.wire.notify("notifications/cancelled", params).await;
        let ended = tokio::task::spawn_blocking(move || match &open.wire {
            Wire::Stdio(link) => link.close(),
            Wire::Http(_) => true,
        });
        let ended = ended.await.unwrap_or(false);
        flight.set(None);
        ended
    }
}

fn uncertain(why: &str) -> ActResult {
    ActResult::Stopped {
        gone: false,
        text: format!("{why}. The call may have taken effect. Check before trying it again."),
    }
}

/// The text of a tool's result. Other content is named, not shown.
fn outcome(result: &Value) -> ActResult {
    let mut text = String::new();
    for block in result["content"].as_array().into_iter().flatten() {
        if !text.is_empty() {
            text.push('\n');
        }
        let resource = &block["resource"];
        let part = |value: &Value| value.as_str().unwrap_or_default().to_owned();
        text.push_str(&match block["type"].as_str() {
            Some("text") => part(&block["text"]),
            Some("resource") if resource["text"].is_string() => part(&resource["text"]),
            Some("resource") => format!("[{} is not text]", part(&resource["uri"])),
            Some("resource_link") => {
                format!("[{}: {}]", part(&block["name"]), part(&block["uri"]))
            }
            kind => format!("[{} not shown]", kind.unwrap_or("content")),
        });
    }
    let structured = &result["structuredContent"];
    if text.is_empty() && !structured.is_null() {
        text = structured.to_string();
    }
    text.truncate(text.floor_char_boundary(crate::output::MAX_BYTES));
    if result["isError"] == true {
        ActResult::Failed(text)
    } else {
        ActResult::Completed(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_fits_every_provider_and_stays_the_same() {
        assert_eq!(exposed("files", "read_file"), "files__read_file");
        let odd = [
            exposed("a", "repo.list"),
            exposed("a", "repo/list"),
            exposed("a", &"long".repeat(40)),
            exposed("a", "찾기"),
        ];
        for name in &odd {
            assert!(name.len() <= LONGEST && name.starts_with("a__"), "{name}");
            let plain = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'-';
            assert!(name.bytes().all(plain), "{name}");
        }
        assert_eq!(odd.iter().collect::<BTreeSet<_>>().len(), odd.len());
        assert_eq!(odd[0], exposed("a", "repo.list"));
        assert_eq!(odd[0], shown("a__repo.list"));
        for name in odd
            .iter()
            .map(String::as_str)
            .chain(["read", "files__read_file"])
        {
            assert_eq!(shown(name), name);
        }
    }

    #[test]
    fn settings_that_cannot_work_name_their_server() {
        let stdio = |command: &str, env: &[&str]| Link::Stdio {
            command: command.into(),
            args: vec![],
            env: env.iter().map(|&name| name.into()).collect(),
        };
        let web = |url: &str| Link::Http {
            url: url.into(),
            token_env: None,
        };
        for (name, link) in [
            ("a_b", stdio("npx", &[])),
            ("", stdio("npx", &[])),
            ("bad", stdio("", &[])),
            ("bad", stdio("./here", &[])),
            ("bad", stdio("npx", &["RIYA_API_KEY"])),
            ("bad", web("file:///etc/passwd")),
            ("bad", web("nowhere")),
        ] {
            let made = Servers::new(vec![Server::new(name, link)], "/".into());
            assert!(made.err().unwrap().contains(name));
        }
        let good = Server::new("files", stdio("npx", &["GITHUB_TOKEN"]));
        assert!(Servers::new(vec![good.clone()], "/".into()).is_ok());
        assert!(Servers::new(vec![good.clone(), good], "/".into()).is_err());
    }

    #[test]
    fn a_result_keeps_its_text_and_names_the_rest() {
        let mixed = json!({"content":[
            {"type":"text","text":"one"},
            {"type":"image","data":"AAAA","mimeType":"image/png"},
            {"type":"resource","resource":{"uri":"a:b","text":"two"}},
            {"type":"resource_link","name":"log","uri":"file:///log"}
        ]});
        let ActResult::Completed(text) = outcome(&mixed) else {
            panic!("completed");
        };
        assert_eq!(text, "one\n[image not shown]\ntwo\n[log: file:///log]");
        let structured = json!({"content":[],"structuredContent":{"depth":3}});
        assert_eq!(
            outcome(&structured),
            ActResult::Completed(r#"{"depth":3}"#.into())
        );
        let error = json!({"isError":true,"content":[{"type":"text","text":"no"}]});
        assert_eq!(outcome(&error), ActResult::Failed("no".into()));
    }
}
