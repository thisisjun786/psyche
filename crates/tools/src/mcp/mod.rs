// SPDX-License-Identifier: AGPL-3.0-only
//! Tools of external servers that speak the Model Context Protocol.
//!
//! [`Servers`] connects on first use, so a server nobody asks for never starts.
//! It decides nothing: the host's gate has allowed a call before
//! [`Servers::call`] sends it, and it sends each allowed call once.
use psys_outlets::{
    catalog::{MAX_QUERY, WANTED},
    signature,
};
use psys_types::{ActResult, Json, Tool, structured};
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
const BETWEEN: &str = structured::BETWEEN;
/// The longest tool name that every provider takes.
const LONGEST: usize = 64;
/// Starting can include a download by a package runner.
const START: Duration = Duration::from_secs(60);
const PAGES: usize = 100;
/// Bytes of the arguments, and of the result, in a signature.
const SIGNATURE: usize = 400;
/// Bytes of what is wrong with a value, which can quote the value itself.
const REASON: usize = 200;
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
    /// Tools that the host knows to change nothing, in the server's spelling.
    /// They count as reads. What the server says about its tools never does.
    pub read_only: Vec<String>,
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
            read_only: Vec::new(),
        }
    }

    /// The names the model sees for [`Self::read_only`].
    pub fn reads(&self) -> impl Iterator<Item = String> + '_ {
        let names = self.read_only.iter();
        names.map(|tool| exposed(&self.name, tool))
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
    /// The server answered that it cannot carry the request out.
    Answered { code: i64, text: String },
    /// It was sent, and nothing says what became of it.
    Lost(String),
    /// The server no longer knows this connection and did nothing.
    Expired,
}

impl Failure {
    fn text(self) -> String {
        match self {
            Self::Refused(text) | Self::Lost(text) | Self::Answered { text, .. } => text,
            Self::Expired => "the server ended the connection".into(),
        }
    }
}

/// The result of a response, or its error.
fn result(mut response: Value) -> Result<Value, Failure> {
    if let Some(error) = response.get("error") {
        let text = error["message"].as_str().unwrap_or("the server failed");
        return Err(Failure::Answered {
            code: error["code"].as_i64().unwrap_or_default(),
            text: text.into(),
        });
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
    /// What the server declares about its structured results.
    output: Option<Value>,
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
            output: tool.get("outputSchema").filter(|s| s.is_object()).cloned(),
        })
    }

    /// How to call the tool and what comes back, as a program would declare it.
    fn signature(&self) -> String {
        let returned = match &self.output {
            Some(output) => signature::shape(output, SIGNATURE),
            None => "unknown".into(),
        };
        format!("{}: {returned}", self.arguments())
    }

    fn arguments(&self) -> String {
        signature::call(&self.name, &self.schema, SIGNATURE)
    }

    /// The tool as an opening has it. It may take one more word than the server
    /// knows, about what the model wants from the result.
    #[must_use]
    pub fn definition(&self) -> Tool {
        let mut schema = self.schema.clone();
        if self.lacks_about() {
            schema["properties"]["about"] = json!({
                "type":"string","minLength":1,"maxLength":MAX_QUERY,"description":WANTED
            });
        }
        Tool {
            name: self.name.clone(),
            about: self.about.clone(),
            schema: Json(schema.to_string()),
        }
    }

    /// Whether `about` means nothing to the server, so that it can speak of the
    /// result. A schema that takes any field or has several shapes may mean it.
    fn lacks_about(&self) -> bool {
        const SHAPES: [&str; 8] = [
            "$ref",
            "allOf",
            "anyOf",
            "oneOf",
            "not",
            "if",
            "patternProperties",
            "maxProperties",
        ];
        let more = &self.schema["additionalProperties"];
        let fields = &self.schema["properties"];
        (fields.is_null() || fields.is_object())
            && fields["about"].is_null()
            && (more.is_null() || *more == false)
            && !SHAPES.iter().any(|shape| self.schema.get(shape).is_some())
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
        self.send(name, args, false, flight).await
    }

    /// The same for a tool that the model called by its definition in the
    /// opening. What it wants from the result stays here.
    pub async fn call_offered(&self, name: &str, args: &str, flight: &Flight) -> ActResult {
        self.send(name, args, true, flight).await
    }

    async fn send(&self, name: &str, args: &str, offered: bool, flight: &Flight) -> ActResult {
        let Ok(mut args @ Value::Object(_)) = serde_json::from_str::<Value>(args) else {
            return Fault {
                code: "invalid_arguments",
                effect_started: Some(false),
                next_step: "Pass one JSON object that fits the tool's signature.",
                ..Fault::default()
            }
            .failed("the arguments must be a JSON object");
        };
        let unknown = || {
            Fault {
                code: "unknown_tool",
                effect_started: Some(false),
                next_step: "Look the name up with find_tools.",
                ..Fault::default()
            }
            .failed(&format!("There is no tool {name}. Look it up with {FIND}."))
        };
        let unavailable = |why: &str| {
            Fault {
                code: "unavailable",
                retryable: true,
                effect_started: Some(false),
                next_step: "The server did not take the call. Try once more, or go on without it.",
                ..Fault::default()
            }
            .failed(why)
        };
        let Some(slot) = self.of(name) else {
            return unknown();
        };
        for last in [false, true] {
            let open = match self.open(slot).await {
                Ok(open) => open,
                Err(why) => return unavailable(&why),
            };
            let tools = open.tools();
            let Some(tool) = tools.iter().find(|tool| tool.name == name) else {
                return unknown();
            };
            if offered
                && tool.lacks_about()
                && let Some(args) = args.as_object_mut()
            {
                args.remove("about");
            }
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
            let reads = slot.server.read_only.contains(&tool.tool);
            match answer {
                Ok(result) => return outcome(&result, tool, &args, reads),
                Err(Failure::Expired) if !last => self.forget(&open).await,
                Err(Failure::Lost(why)) => return uncertain(&why),
                Err(Failure::Answered { code, text }) => {
                    let refused = matches!(code, INVALID_PARAMS | NO_METHOD);
                    let effect = (reads || refused).then_some(false);
                    return Fault::of(tool, &args, effect, code == INVALID_PARAMS).failed(&text);
                }
                Err(failure) => return unavailable(&failure.text()),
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

const NO_METHOD: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;

/// Why a call failed and what to do next. The names are those a program sees.
#[derive(Default, serde::Serialize)]
struct Fault {
    code: &'static str,
    retryable: bool,
    /// `None` if the server may have changed something first.
    effect_started: Option<bool>,
    next_step: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    expected_signature: Option<String>,
}

impl Fault {
    /// Of a call that the server answered with a failure. The arguments are
    /// checked only now, so a schema that is wrong never holds up a call.
    fn of(tool: &Listed, args: &Value, effect_started: Option<bool>, invalid: bool) -> Self {
        if invalid || misfit(&tool.schema, args).is_some() {
            return Self {
                code: "invalid_arguments",
                effect_started,
                next_step: "Fix the arguments to fit expected_signature.",
                expected_signature: Some(tool.arguments()),
                ..Self::default()
            };
        }
        Self {
            code: "tool_failed",
            effect_started,
            next_step: if effect_started == Some(false) {
                "Read the error and change the call."
            } else {
                "Read the error. Check what changed before you repeat the call."
            },
            ..Self::default()
        }
    }

    fn failed(&self, text: &str) -> ActResult {
        let details = serde_json::to_string(self).expect("plain fields");
        ActResult::Failed(structured::with_details(text, &details))
    }
}

/// Why a value does not fit a schema, in one line. `None` if it does, or if
/// the schema itself cannot be used.
fn misfit(schema: &Value, value: &Value) -> Option<String> {
    let validator = jsonschema::validator_for(schema).ok()?;
    let error = validator.validate(value).err()?;
    let place = error.instance_path().to_string();
    let mut text = error.to_string().replace(['\n', '\r'], " ");
    if text.len() > REASON {
        text.truncate(text.floor_char_boundary(REASON));
        text.push('…');
    }
    if !place.is_empty() {
        let _ = write!(text, " at {place}");
    }
    Some(text)
}

/// The text of a tool's result with its structured content. Other content is
/// named, not shown.
fn outcome(result: &Value, tool: &Listed, args: &Value, reads: bool) -> ActResult {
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
    let data = &result["structuredContent"];
    let failed = result["isError"] == true;
    let mut room = crate::output::MAX_BYTES;
    if data.is_null() {
        text.truncate(text.floor_char_boundary(room));
    } else {
        // Servers repeat the data as text for older clients.
        if serde_json::from_str::<Value>(&text).is_ok_and(|same| same == *data) {
            text.clear();
        }
        let json = data.to_string();
        if json.len() < room {
            room -= json.len();
            text.truncate(text.floor_char_boundary(room));
            // What the tool did stands, whatever shape its answer has.
            let declared = tool.output.as_ref().filter(|_| !failed);
            let warning = declared.and_then(|schema| misfit(schema, data));
            let warning = warning.map(|why| format!("not the declared shape: {why}"));
            text = structured::with_data(&text, &json, warning.as_deref());
        } else {
            text.truncate(text.floor_char_boundary(room));
            text.push_str("\n[The structured result is too large. Ask for a smaller part.]");
        }
    }
    if failed {
        Fault::of(tool, args, reads.then_some(false), false).failed(&text)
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
        let tool = |output: Value| {
            let tool = json!({"name":"look","inputSchema":{"required":["pier"],
                "properties":{"pier":{"type":"string"}}},"outputSchema":output});
            Listed::read("pier", &tool).unwrap()
        };
        let north = json!({"pier":"north"});
        let plain = tool(Value::Null);
        let outcome = |result: &Value| super::outcome(result, &plain, &north, false);
        let ActResult::Completed(text) = outcome(&mixed) else {
            panic!("completed");
        };
        assert_eq!(text, "one\n[image not shown]\ntwo\n[log: file:///log]");
        let parts = |result: &ActResult| {
            let (ActResult::Completed(text) | ActResult::Failed(text)) = result else {
                panic!("{result:?}")
            };
            let parts = structured::parts(text);
            let own = |part: Option<&str>| part.map(str::to_owned);
            let details = parts
                .details
                .map(|text| serde_json::from_str::<Value>(text).unwrap());
            (
                parts.text.to_owned(),
                own(parts.data),
                own(parts.warning),
                details,
            )
        };
        // Data stays beside a text that says something else, and stands alone
        // where the server only repeats it.
        for (content, kept) in [
            (json!([]), ""),
            (json!([{"type":"text","text":"{ \"depth\": 3 }"}]), ""),
            (json!([{"type":"text","text":"Deep."}]), "Deep."),
        ] {
            let result = json!({"content":content,"structuredContent":{"depth":3}});
            let data = Some(r#"{"depth":3}"#.to_owned());
            assert_eq!(parts(&outcome(&result)), (kept.into(), data, None, None));
        }
        // An answer of another shape is still the answer.
        let deep = tool(json!({"type":"object","properties":{"depth":{"type":"string"}}}));
        let result = super::outcome(
            &json!({"structuredContent":{"depth":3}}),
            &deep,
            &north,
            false,
        );
        assert!(matches!(result, ActResult::Completed(_)));
        let (_, data, warning, _) = parts(&result);
        assert_eq!(data.as_deref(), Some(r#"{"depth":3}"#));
        let warning = warning.unwrap();
        assert!(
            warning.starts_with("not the declared shape: 3 is not") && warning.ends_with("/depth"),
            "{warning}"
        );

        let error = json!({"isError":true,"content":[{"type":"text","text":"no"}]});
        let (text, _, _, details) = parts(&outcome(&error));
        let details = details.unwrap();
        assert_eq!(
            (text.as_str(), &details["code"]),
            ("no", &json!("tool_failed"))
        );
        assert_eq!(details["effect_started"], Value::Null);
        let read = super::outcome(&error, &plain, &north, true);
        assert_eq!(parts(&read).3.unwrap()["effect_started"], false);
        let wrong = super::outcome(&error, &plain, &json!({"peer":"north"}), false);
        let details = parts(&wrong).3.unwrap();
        assert_eq!(details["code"], "invalid_arguments");
        assert_eq!(
            details["expected_signature"],
            "pier__look(a: {pier: string})"
        );
    }
}
