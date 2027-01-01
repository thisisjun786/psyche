// SPDX-License-Identifier: AGPL-3.0-only
//! Antigravity through the official `agy acp`.
//!
//! The unmodified client speaks the Agent Client Protocol, version 1, on its
//! pipes. Psyche only uses what Google documents for that server: its own
//! sign-in, a custom agent without default parts, session options and MCP
//! servers of the session. It never opens, copies or forwards a credential,
//! contacts no Google address itself and never turns the client's permission
//! checks off. The person's own agreement with Google decides whether and how
//! this account may be used with another program. Check it before signing in.
//!
//! The model's only tools are Psyche's, on a [`bridge`] that cannot run one.
//! A call stays open there while Psyche checks, runs and records it, and the
//! recorded result answers it.
//!
//! Observed with version 1.6.4.
mod bridge;
mod quota;

use super::{
    CLIENT, EXTRA_USAGE, Harness, Resident, UNMANAGED,
    document::{self, Said},
    fatal,
    grok::oauth,
    process::{self, Process},
    slots::{Halt, Report, Slot},
    turn::{Answered, Mark, Message, Role, Thinking, Tool, Turn, said},
};
use crate::live::{
    Thought, failure,
    failure::{later, malformed},
    validate_arguments,
};
use bridge::{Bridge, Call};
use psys_outlets::BoxFuture;
use psys_types::{Block, Json, ModelError, Piece, Stop, Usage};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
    time::Duration,
};
use tokio::time::Instant;

/// The official command's name.
const PROGRAM: &str = "agy";
const FOLDERS: &[&str] = &["~/.local/bin", "/opt/homebrew/bin", "/usr/local/bin"];

const STARTUP: Duration = Duration::from_secs(60);
/// Choosing a sign-in is not worth a longer wait.
const MEASURE: Duration = Duration::from_secs(10);
/// An interrupted client may be saving a renewed sign-in.
const GRACE: Duration = Duration::from_secs(3);
/// How long a call may wait for the client's own notice of it, so that text
/// written before the call comes first.
const NOTICE: Duration = Duration::from_secs(2);
/// Above this use, ask for the current limits before every request.
const CLOSE: f64 = 0.9;
/// How long a reading of the limits stays good enough.
const FRESH: Duration = Duration::from_secs(5 * 60);

/// Psyche's agent in the private folder. The client silently uses its default
/// agent, with every tool, when it cannot load the one it is told to use.
const AGENT: &str = "psyche";

const SETTINGS: &[(&str, &str)] = &[
    // Psyche shortens conversations.
    ("AGY_CLI_AUTO_COMPACT_OVERRIDE", "100%"),
    ("AGY_CLI_DISABLE_AUTO_UPDATE", "true"),
    // Reset times in the usage report carry only the name of the zone.
    ("TZ", "UTC"),
];

/// Tools that the client adds to every agent. They list its background tasks
/// and the resources of the connected servers. There are none of either.
const INERT: [&str; 3] = ["list_resources", "read_resource", "manage_task"];

const FORMAT: &str = "# Message format\nEach user message is a JSON document from the program you answer in. Its conversation field holds the next recorded turns, oldest first. A number under image counts the images that follow the document. Write only the next assistant turn itself, never a document. Recorded calls name a tool without the mcp_psyche_ prefix that you call it with. The mcp_psyche_ tools are the only ones of use here.";
const SHAPE: &str = "# Answer format\nYour final answer must be one JSON value that matches this JSON Schema, with no other text and no code fence:";

pub(super) struct Antigravity;

/// The client's own settings folder, which it calls the Gemini folder.
fn folder(directory: Option<&Path>) -> Option<PathBuf> {
    match directory {
        Some(directory) => Some(directory.to_owned()),
        None => process::home().map(|home| home.join(".gemini")),
    }
}

fn command(program: &Path, directory: Option<&Path>) -> Command {
    let mut command = process::command(program);
    command.arg("acp");
    if let Some(directory) = directory {
        command.arg("--gemini-dir").arg(directory);
    }
    command
}

impl Harness for Antigravity {
    fn program(&self, chosen: Option<&Path>) -> Result<PathBuf, ModelError> {
        match chosen {
            Some(path) => process::chosen(path),
            None => process::find(PROGRAM, FOLDERS),
        }
        .ok_or_else(|| fatal(CLIENT))
    }

    fn login(&self, program: &Path, directory: Option<&Path>) -> Command {
        let mut command = command(program, directory);
        command.arg("--login");
        command
    }

    fn logout(&self, program: &Path, directory: Option<&Path>) -> Option<Command> {
        // `agy logout` takes no folder. For another account it would end the
        // sign-in in the usual one.
        directory.is_none().then(|| {
            let mut command = process::command(program);
            command.arg("logout");
            command
        })
    }

    fn measure<'a>(&'a self, program: &'a Path, slot: &'a Arc<Slot>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let read = async {
                let bridge = Bridge::open(&[])?;
                let mut client = Client::start(program, slot, &bridge, "").await?;
                client.included(slot).await
            };
            let _ = tokio::time::timeout(MEASURE, read).await;
        })
    }

    fn open<'a>(
        &'a self,
        program: &'a Path,
        slot: &'a Arc<Slot>,
        turn: &'a Turn,
    ) -> BoxFuture<'a, Result<Box<dyn Resident>, Halt>> {
        Box::pin(async move {
            let start = Session::start(program, slot, turn);
            match tokio::time::timeout(STARTUP, start).await {
                Ok(session) => Ok(Box::new(session?) as Box<dyn Resident>),
                Err(_) => Err(later().into()),
            }
        })
    }
}

/// A private workspace that holds only Psyche's agent.
fn workspace(bridge: &Bridge, system: &str) -> Result<tempfile::TempDir, Halt> {
    let make = || {
        let mut folder = tempfile::Builder::new();
        folder.prefix("psyche-antigravity-");
        // It holds the instructions, and /tmp is shared.
        #[cfg(unix)]
        folder.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700));
        let scratch = folder.tempdir()?;
        let agents = scratch.path().join(".agents").join("agents");
        std::fs::create_dir_all(&agents)?;
        let text = format!(
            "---\nname: {AGENT}\ndescription: Answers inside Psyche\ntools: []\nexcludeDefaultComponents: true\nsubagent: false\nmcpServers:\n  - {}\n---\n{system}\n\n{FORMAT}\n",
            bridge.agent()
        );
        std::fs::write(agents.join(format!("{AGENT}.md")), text)?;
        Ok(scratch)
    };
    make().map_err(|_: std::io::Error| later().into())
}

/// A started client that is signed in.
struct Client {
    process: Process,
    requests: u64,
    /// Messages that arrived while waiting for an answer.
    early: VecDeque<Value>,
    /// A session that only ever asks for the limits.
    usage: Option<String>,
    measured: Option<Instant>,
}

impl Client {
    async fn start(
        program: &Path,
        slot: &Slot,
        bridge: &Bridge,
        system: &str,
    ) -> Result<Self, Halt> {
        let scratch = workspace(bridge, system)?;
        let mut command = command(program, slot.directory.as_deref());
        command.args(["--agent", AGENT, "--disable-telemetry"]);
        command.arg("--include-default-customizations=false");
        command.envs(SETTINGS.iter().copied());
        let process = Process::spawn(command, scratch, |_| {})
            .map_err(|_| Halt::from(fatal(CLIENT)))?
            .with_grace(GRACE);
        let mut client = Self {
            process,
            requests: 0,
            early: VecDeque::new(),
            usage: None,
            measured: None,
        };
        let hello = json!({
            "protocolVersion": 1,
            "clientInfo": {"name": "psyche", "version": env!("CARGO_PKG_VERSION")},
            "clientCapabilities": {
                "fs": {"readTextFile": false, "writeTextFile": false}, "terminal": false},
        });
        let served = client.call("initialize", hello).await?;
        let served = served.map_err(|_| Halt::from(fatal(CLIENT)))?;
        if served["protocolVersion"] != 1
            || served["agentCapabilities"]["mcpCapabilities"]["http"] != true
        {
            return Err(fatal(CLIENT).into());
        }
        Ok(client)
    }

    fn send(&mut self, method: &str, params: impl Serialize) -> Result<u64, Halt> {
        #[derive(Serialize)]
        struct Outgoing<'a, T> {
            jsonrpc: &'a str,
            id: u64,
            method: &'a str,
            params: T,
        }
        self.requests += 1;
        let line = serde_json::to_string(&Outgoing {
            jsonrpc: "2.0",
            id: self.requests,
            method,
            params,
        });
        self.process
            .send(line.map_err(|_| Halt::from(malformed()))?);
        Ok(self.requests)
    }

    async fn read(&mut self) -> Result<Value, Halt> {
        let line = self.process.line().await.ok_or_else(|| {
            Halt::from(if self.requests <= 1 {
                fatal(CLIENT)
            } else {
                later()
            })
        })?;
        serde_json::from_str(&line).map_err(|_| malformed().into())
    }

    /// Send a request and wait for its answer. Everything else stays in order.
    async fn call(
        &mut self,
        method: &str,
        params: impl Serialize,
    ) -> Result<Result<Value, Value>, Halt> {
        let id = self.send(method, params)?;
        loop {
            let mut message = self.read().await?;
            if message["id"] != id || !message["method"].is_null() {
                self.early.push_back(message);
                continue;
            }
            return Ok(match message["error"].take() {
                Value::Null => Ok(message["result"].take()),
                error => Err(error),
            });
        }
    }

    /// Open a conversation. Only a signed-in client allows it.
    async fn session(&mut self, slot: &Slot, servers: Value) -> Result<String, Halt> {
        let cwd = self.process.folder().to_string_lossy().into_owned();
        let params = json!({
            "cwd": cwd,
            "mcpServers": servers,
            // Without this the model finds the tools only by searching.
            "_meta": {"antigravity": {"eagerMcpServers": [bridge::SERVER]}},
        });
        let opened = self.call("session/new", params).await?;
        let opened = opened.map_err(|error| {
            if signed_out(&error) {
                slot.report(Report::AuthError);
                return Halt::SignedOut;
            }
            later().into()
        })?;
        let id = opened["sessionId"].as_str();
        Ok(id.ok_or_else(|| Halt::from(fatal(CLIENT)))?.to_owned())
    }

    /// Choose a session option and return all of them as the client reports
    /// them. The inner error is a value that the client does not offer.
    async fn set(
        &mut self,
        session: &str,
        option: &str,
        value: &str,
    ) -> Result<Result<Value, ()>, Halt> {
        let params = json!({"sessionId": session, "configId": option, "value": value});
        let Ok(mut reply) = self.call("session/set_config_option", params).await? else {
            return Ok(Err(()));
        };
        let options = reply["configOptions"].take();
        if find(&options, option).is_none_or(|found| found["currentValue"] != value) {
            return Err(fatal("Rhea received a different model").into());
        }
        Ok(Ok(options))
    }

    /// Ask for the limits. This calls no model.
    async fn limits(&mut self, slot: &Slot, payable: bool) -> Result<bool, Halt> {
        let session = match &self.usage {
            Some(session) => session.clone(),
            None => self.session(slot, json!([])).await?,
        };
        self.usage = Some(session.clone());
        let prompt = json!({
            "sessionId": session, "prompt": [{"type": "text", "text": "/usage"}]});
        let asked = self.call("session/prompt", prompt).await?;
        let mut text = String::new();
        self.early.retain(|message| {
            let ours = message["params"]["sessionId"] == session.as_str();
            let update = &message["params"]["update"];
            if ours && update["sessionUpdate"] == "agent_message_chunk" {
                text.push_str(update["content"]["text"].as_str().unwrap_or_default());
            }
            !ours
        });
        Ok(asked.is_ok() && quota::observe(slot, &text, payable))
    }

    /// Refuse to go on unless the plan itself covers a request. A client that
    /// reports no limits could be using an API key or a cloud project.
    async fn included(&mut self, slot: &Slot) -> Result<(), Halt> {
        let payable = payable(slot);
        // The report can miss the limits once while the client loads them.
        if self.limits(slot, payable).await? || self.limits(slot, payable).await? {
            self.measured = Some(Instant::now());
            return Ok(());
        }
        Err(fatal(if payable { EXTRA_USAGE } else { UNMANAGED }).into())
    }
}

fn payable(slot: &Slot) -> bool {
    folder(slot.directory.as_deref()).is_some_and(|folder| quota::payable(&folder))
}

fn find<'a>(options: &'a Value, id: &str) -> Option<&'a Value> {
    options.as_array()?.iter().find(|option| option["id"] == id)
}

fn signed_out(error: &Value) -> bool {
    let text = error["message"].as_str().unwrap_or_default();
    error["code"] == -32000
        || text
            .to_ascii_lowercase()
            .contains("authentication required")
}

/// What the client is doing between two of Psyche's requests.
#[derive(PartialEq)]
enum State {
    /// Working on a request.
    Busy,
    /// The answer is complete and the client waits for a message.
    Idle,
    /// The client waits for the result of this call.
    Waits(String),
    /// The client cannot take another request.
    Spent,
}

/// Token counts of one prompt so far: input, read from the cache, written to
/// it, output and thinking. The client adds up every request of the prompt.
type Counts = [Option<u64>; 5];

struct Session {
    client: Client,
    bridge: Bridge,
    slot: Arc<Slot>,
    model: String,
    head: Mark,
    /// Every message the client knows, by its recorded bytes.
    known: Vec<Mark>,
    schema: Option<Value>,
    id: String,
    /// The request that started the current prompt.
    asked: u64,
    state: State,
    /// Text of the current answer.
    text: String,
    thought: Thought,
    counts: Counts,
    /// The part of `counts` that earlier answers already reported.
    reported: Counts,
    /// Calls the client has announced and Psyche has not released.
    announced: Vec<String>,
    arrived: VecDeque<Call>,
    overdue: Option<Instant>,
    /// The call that waits for its result, and the client's own ID for it.
    open: Option<Call>,
    running: Option<String>,
    /// Makes the IDs of this client's calls unlike those of any other.
    batch: String,
    calls: u64,
}

/// The next recorded turns, as the blocks of one message to the client.
fn prompt(messages: &[Message]) -> Result<Vec<Value>, Halt> {
    #[derive(Serialize)]
    struct Document {
        conversation: Vec<Said>,
    }
    let (conversation, images) = document::conversation(messages)?;
    let text = serde_json::to_string(&Document { conversation })
        .map_err(|_| Halt::from(failure::invalid_wire()))?;
    let mut blocks = vec![json!({"type": "text", "text": text})];
    blocks.extend(images);
    Ok(blocks)
}

impl Session {
    async fn start(program: &Path, slot: &Arc<Slot>, turn: &Turn<'_>) -> Result<Self, Halt> {
        let refused = |why: &str| Halt::from(ModelError::Refused(why.into()));
        if !matches!(turn.thinking, Thinking::Unset) {
            return Err(fatal("The Antigravity client accepts only thinking effort levels").into());
        }
        let blocks = prompt(&turn.messages)?;
        let mut system = turn.system.clone();
        let schema = match &turn.schema {
            None => None,
            Some(schema) => {
                system.push_str(&format!("\n\n{SHAPE}\n{schema}"));
                Some(serde_json::from_str(schema).map_err(|_| failure::invalid_wire())?)
            }
        };
        let tools: &[Tool] = &turn.tools;
        let bridge = Bridge::open(tools)?;
        let mut client = Client::start(program, slot, &bridge, &system).await?;
        client.included(slot).await?;
        if slot.limited(&turn.model).is_some() {
            return Err(Halt::Exhausted);
        }
        let servers = if tools.is_empty() {
            json!([])
        } else {
            bridge.session()
        };
        let id = client.session(slot, servers).await?;
        let options = client.set(&id, "model", &turn.model).await?;
        let options = options.map_err(|()| refused("Unknown model"))?;
        // A model without levels has nothing to choose.
        if let Some(effort) = &turn.effort
            && find(&options, "thought_level").is_some()
        {
            let set = client.set(&id, "thought_level", effort).await?;
            set.map_err(|()| refused("Invalid model input"))?;
        }
        // The person's own default could approve edits without asking.
        let set = client.set(&id, "mode", "default").await?;
        set.map_err(|()| Halt::from(fatal(CLIENT)))?;
        let mut session = Self {
            client,
            bridge,
            slot: slot.clone(),
            model: turn.model.clone(),
            head: turn.head,
            known: turn.messages.iter().map(|message| message.mark).collect(),
            schema,
            id,
            asked: 0,
            state: State::Busy,
            text: String::new(),
            thought: Thought::default(),
            counts: Counts::default(),
            reported: Counts::default(),
            announced: Vec::new(),
            arrived: VecDeque::new(),
            overdue: None,
            open: None,
            running: None,
            batch: oauth::random_name()?,
            calls: 0,
        };
        session.ask(blocks)?;
        Ok(session)
    }

    fn ask(&mut self, blocks: Vec<Value>) -> Result<(), Halt> {
        let params = json!({"sessionId": self.id, "prompt": blocks});
        self.asked = self.client.send("session/prompt", params)?;
        self.counts = Counts::default();
        self.reported = [Some(0); 5];
        self.announced.clear();
        self.state = State::Busy;
        Ok(())
    }

    async fn step(&mut self) -> Result<Vec<Piece>, Halt> {
        let due = !self.announced.is_empty()
            || self
                .overdue
                .is_some_and(|deadline| Instant::now() >= deadline);
        if due && let Some(call) = self.arrived.pop_front() {
            return self.release(call);
        }
        let message = match self.client.early.pop_front() {
            Some(message) => message,
            None => {
                let deadline = self.overdue.unwrap_or_else(Instant::now);
                tokio::select! {
                    biased;
                    message = self.client.read() => message?,
                    Some(call) = self.bridge.calls.recv() => {
                        self.arrived.push_back(call);
                        self.overdue = Some(Instant::now() + NOTICE);
                        return Ok(vec![]);
                    }
                    () = tokio::time::sleep_until(deadline), if !self.arrived.is_empty() => {
                        return Ok(vec![]);
                    }
                }
            }
        };
        self.hear(message).await
    }

    async fn hear(&mut self, mut message: Value) -> Result<Vec<Piece>, Halt> {
        let Some(method) = message["method"].as_str() else {
            if message["id"] != self.asked {
                return Ok(vec![]);
            }
            let error = message["error"].take();
            if !error.is_null() {
                return Err(self.failure(&error).await);
            }
            return self.finish(&message["result"]);
        };
        if !message["id"].is_null() {
            let reply = if method == "session/request_permission" {
                self.decide(&message["params"])
            } else {
                // The client may ask for files, a terminal or a form.
                json!({"error": {"code": -32601, "message": "Method not found"}})
            };
            let mut line = json!({"jsonrpc": "2.0", "id": message["id"]});
            if let (Some(line), Value::Object(reply)) = (line.as_object_mut(), reply) {
                line.extend(reply);
            }
            self.client.process.send(line.to_string());
            return Ok(vec![]);
        }
        if method != "session/update" || message["params"]["sessionId"] != self.id.as_str() {
            return Ok(vec![]);
        }
        let update = &message["params"]["update"];
        match update["sessionUpdate"].as_str().unwrap_or_default() {
            "agent_message_chunk" => {
                self.managed()?;
                let text = update["content"]["text"].as_str().unwrap_or_default();
                return Ok(self.write(text));
            }
            // Never shown or recorded, but a probe has to know about it.
            "agent_thought_chunk" => {
                self.managed()?;
                let text = update["content"]["text"].as_str();
                self.thought.seen |= text.is_none_or(|text| !text.is_empty());
            }
            "tool_call" => {
                self.managed()?;
                if self.ours(update) {
                    let id = update["toolCallId"].as_str().unwrap_or_default();
                    self.announced.push(id.to_owned());
                }
            }
            "tool_call_update" => self.watch(update)?,
            "usage_update" => {
                let usage = &update["_meta"]["antigravity"]["turnUsage"];
                if usage.is_object() {
                    self.managed()?;
                    self.count(usage);
                }
            }
            _ => {}
        }
        Ok(vec![])
    }

    /// The first sign of the model proves nothing about its tools. Only
    /// Psyche's agent connects to the bridge before the model is asked.
    fn managed(&self) -> Result<(), Halt> {
        if self.bridge.loaded() {
            Ok(())
        } else {
            Err(fatal(UNMANAGED).into())
        }
    }

    /// Whether this is a call to one of Psyche's own tools.
    fn ours(&self, call: &Value) -> bool {
        let name = call["name"].as_str();
        name.is_some_and(|name| self.bridge.local(name).is_some())
    }

    /// Let the client pass a call on to Psyche, which has its own checks. The
    /// client itself may run nothing.
    fn decide(&self, params: &Value) -> Value {
        let ours = params["sessionId"] == self.id.as_str()
            && self.bridge.loaded()
            && self.ours(&params["toolCall"]);
        let kind = if ours { "allow_once" } else { "reject_once" };
        let options = params["options"].as_array();
        let option = options.and_then(|all| all.iter().find(|option| option["kind"] == kind));
        let outcome = match option {
            Some(option) => json!({"outcome": "selected", "optionId": option["optionId"]}),
            None => json!({"outcome": "cancelled"}),
        };
        json!({"result": {"outcome": outcome}})
    }

    fn watch(&mut self, update: &Value) -> Result<(), Halt> {
        let status = update["status"].as_str().unwrap_or_default();
        if !matches!(status, "completed" | "failed") {
            return Ok(());
        }
        if self.ours(update) {
            // The client answered this call without Psyche, for example
            // because the person's own rules deny it.
            self.announced.retain(|id| update["toolCallId"] != **id);
            return Ok(());
        }
        // A failed call is one that the client refused to run.
        let name = update["name"].as_str().unwrap_or_default();
        if status == "completed" && !INERT.contains(&name) {
            return Err(fatal(UNMANAGED).into());
        }
        Ok(())
    }

    /// Whether the client went on without the result it was waiting for. Its
    /// next answer would not follow from the journal.
    fn moved_on(&mut self) -> Result<bool, Halt> {
        while let Some(line) = self.client.process.waiting() {
            let message = serde_json::from_str(&line).map_err(|_| Halt::from(malformed()))?;
            self.client.early.push_back(message);
        }
        let ended = |message: &Value| {
            let update = &message["params"]["update"];
            let over = matches!(update["status"].as_str(), Some("completed" | "failed"));
            let call = update["toolCallId"].as_str();
            message["id"] == self.asked || (over && call == self.running.as_deref())
        };
        Ok(self.client.early.iter().any(ended))
    }

    fn write(&mut self, text: &str) -> Vec<Piece> {
        // The client separates the parts of one turn with blank lines.
        let text = if self.text.is_empty() {
            text.trim_start()
        } else {
            text
        };
        self.text.push_str(text);
        // A shaped answer counts only as a whole.
        if text.is_empty() || self.schema.is_some() {
            return vec![];
        }
        vec![Piece::Text(text.into())]
    }

    fn count(&mut self, usage: &Value) {
        self.counts = [
            "inputTokens",
            "cachedReadTokens",
            "cachedWriteTokens",
            "outputTokens",
            "thoughtTokens",
        ]
        .map(|name| usage[name].as_u64());
    }

    /// What this answer used. A count that the client left out is unknown.
    fn usage(&mut self) -> Piece {
        let used: Counts =
            std::array::from_fn(|i| Some(self.counts[i]?.saturating_sub(self.reported[i]?)));
        self.reported = self.counts;
        let [input, cache_read, cache_write, output, thinking] = used;
        self.thought.tokens = thinking;
        Piece::Usage(Usage {
            route: None,
            input,
            cache_read,
            cache_write,
            output,
            model: Some(self.model.clone()),
            account: None,
            failure: None,
        })
    }

    /// Pass one call on. The client runs the calls of an answer one by one, so
    /// each becomes an answer of its own.
    fn release(&mut self, call: Call) -> Result<Vec<Piece>, Halt> {
        self.managed()?;
        validate_arguments(&call.arguments)?;
        self.running = (!self.announced.is_empty()).then(|| self.announced.remove(0));
        self.overdue = None;
        self.calls += 1;
        let id = format!("agy_{}_{}", self.batch, self.calls);
        let mut pieces = Vec::new();
        let text = std::mem::take(&mut self.text);
        // Text beside a call is only a draft of a shaped answer.
        if !text.is_empty() && self.schema.is_none() {
            pieces.push(Piece::Block(Block::Text(text)));
        }
        pieces.push(Piece::Block(Block::Call {
            id: id.clone(),
            item_id: None,
            tool: call.tool.clone(),
            args: Json(call.arguments.clone()),
        }));
        self.known.push(said(&pieces)?);
        pieces.extend([self.usage(), Piece::End(Stop::Calls)]);
        self.open = Some(call);
        self.state = State::Waits(id);
        Ok(pieces)
    }

    fn finish(&mut self, result: &Value) -> Result<Vec<Piece>, Halt> {
        if result["usage"].is_object() {
            self.count(&result["usage"]);
        }
        let stop = match result["stopReason"].as_str() {
            Some("end_turn") => Stop::Done,
            Some("max_tokens") => Stop::CutOff,
            Some("refusal") => Stop::Refused,
            Some("cancelled") => return Err(later().into()),
            _ => return Err(malformed().into()),
        };
        if stop != Stop::Done {
            self.state = State::Spent;
            return Ok(vec![self.usage(), Piece::End(stop)]);
        }
        self.managed()?;
        let mut text = std::mem::take(&mut self.text);
        let mut pieces = Vec::new();
        if let Some(schema) = &self.schema {
            text = shaped(&text, schema).ok_or_else(malformed)?.to_owned();
            pieces.push(Piece::Text(text.clone()));
        }
        if text.is_empty() {
            return Err(malformed().into());
        }
        pieces.push(Piece::Block(Block::Text(text)));
        self.known.push(said(&pieces)?);
        self.state = State::Idle;
        pieces.extend([self.usage(), Piece::End(Stop::Done)]);
        Ok(pieces)
    }

    /// The provider's text can name an account or offer to sell usage. It
    /// never leaves this function.
    async fn failure(&mut self, error: &Value) -> Halt {
        if signed_out(error) {
            self.slot.report(Report::AuthError);
            return Halt::SignedOut;
        }
        let text = error["message"].as_str().unwrap_or_default();
        let text = text.to_ascii_lowercase();
        let has = |words: &[&str]| words.iter().any(|word| text.contains(word));
        if has(&[
            "quota",
            "usage limit",
            "rate limit",
            "resource_exhausted",
            "resource exhausted",
        ]) {
            // The same words describe a spent plan and a busy server. Only the
            // limits themselves tell them apart.
            let read = self.client.included(&self.slot);
            let read = tokio::time::timeout(STARTUP, read).await;
            if !matches!(read, Ok(Ok(()))) {
                self.slot.report(Report::RateLimit {
                    family: quota::family(&self.model),
                    reset_at: None,
                });
            }
            return if self.slot.limited(&self.model).is_some() {
                Halt::Exhausted
            } else {
                later().into()
            };
        }
        if has(&["content safety", "safety filter"]) {
            return ModelError::Refused("Content refused".into()).into();
        }
        if text.contains("token count") && text.contains("exceed") {
            return ModelError::TooLong.into();
        }
        match failure::classify(400, &json!({"error": {"message": text}}), None) {
            known @ (ModelError::TooLong | ModelError::Refused(_)) => known.into(),
            _ if error["code"] == -32602 => {
                ModelError::Refused("Invalid model input".into()).into()
            }
            _ => later().into(),
        }
    }
}

/// The JSON value in an answer that should be nothing else, by its own bytes.
/// Models sometimes put it in a code fence or a sentence. The caller checks
/// the whole schema. This only rejects an answer of another kind.
fn shaped<'a>(text: &'a str, schema: &Value) -> Option<&'a str> {
    let fits = |text: &str| {
        let Ok(value) = serde_json::from_str::<Value>(text) else {
            return false;
        };
        let required = schema["required"].as_array().into_iter().flatten();
        let mut names = required.filter_map(Value::as_str);
        match schema["type"].as_str() {
            Some("object") => value.is_object() && names.all(|name| value.get(name).is_some()),
            Some("array") => value.is_array(),
            _ => true,
        }
    };
    let whole = text.trim();
    if fits(whole) {
        return Some(whole);
    }
    [('{', '}'), ('[', ']')].into_iter().find_map(|(from, to)| {
        let inner = whole.get(whole.find(from)?..=whole.rfind(to)?)?;
        fits(inner).then_some(inner)
    })
}

impl Resident for Session {
    fn slot(&self) -> &Arc<Slot> {
        &self.slot
    }

    fn continues(&self, turn: &Turn) -> bool {
        let Some((known, new)) = turn.messages.split_at_checked(self.known.len()) else {
            return false;
        };
        if turn.head != self.head || known.iter().map(|m| &m.mark).ne(&self.known) {
            return false;
        }
        match (&self.state, new) {
            (State::Idle, new) => {
                !new.is_empty() && new.iter().all(|m| m.role == Role::User && !m.answers_tools)
            }
            // Anything beyond the result has no exact place in an open turn.
            (State::Waits(call), [message]) => message
                .results
                .as_ref()
                .is_some_and(|results| matches!(&results[..], [one] if one.id == *call)),
            _ => false,
        }
    }

    fn resume<'a>(&'a mut self, turn: &'a Turn) -> BoxFuture<'a, Result<(), Halt>> {
        Box::pin(async move {
            let stale = self.client.measured.is_none_or(|at| at.elapsed() > FRESH);
            let used = self.slot.standing().used;
            if stale || used.is_some_and(|used| used >= CLOSE) || payable(&self.slot) {
                let read = self.client.included(&self.slot);
                match tokio::time::timeout(STARTUP, read).await {
                    Ok(read) => read?,
                    Err(_) => return Err(later().into()),
                }
            }
            if self.slot.limited(&self.model).is_some() {
                return Err(Halt::Exhausted);
            }
            let new = &turn.messages[self.known.len()..];
            self.known.extend(new.iter().map(|message| message.mark));
            self.thought = Thought::default();
            let Some(call) = self.open.take() else {
                return self.ask(prompt(new)?);
            };
            if self.moved_on()? {
                return Err(Halt::Stale);
            }
            let answered: Option<&Answered> = {
                let mut results = new.iter().filter_map(|m| m.results.as_ref()).flatten();
                results.next()
            };
            let answered = answered.ok_or(Halt::Stale)?;
            self.state = State::Busy;
            // A new client reads the result from the journal if this one left.
            call.answer(answered).await.then_some(()).ok_or(Halt::Stale)
        })
    }

    fn next(&mut self) -> BoxFuture<'_, Result<Vec<Piece>, Halt>> {
        Box::pin(self.step())
    }

    fn thought(&self) -> Thought {
        self.thought
    }

    fn ready(&self) -> bool {
        matches!(self.state, State::Idle | State::Waits(_))
            && self.slot.limited(&self.model).is_none()
    }
}

impl Drop for Session {
    /// Ask the client to stop its request before the process is ended.
    fn drop(&mut self) {
        if matches!(self.state, State::Busy | State::Waits(_)) {
            let cancel = json!({
                "jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": self.id}});
            self.client.process.send(cancel.to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shaped_answer_is_only_the_json_of_the_right_kind() {
        let object = json!({"type": "object", "required": ["a"]});
        for (text, expected) in [
            (r#"{"a": 1.50}"#, Some(r#"{"a": 1.50}"#)),
            ("```json\n{\"a\":1}\n```", Some("{\"a\":1}")),
            (
                "Here it is: {\"a\":{\"b\":[]}}.",
                Some("{\"a\":{\"b\":[]}}"),
            ),
            (r#"{"b":1}"#, None),
            ("[1]", None),
            (r#"{"a":"#, None),
            ("Sorry", None),
            ("", None),
        ] {
            assert_eq!(shaped(text, &object), expected, "{text}");
        }
        let list = json!({"type": "array"});
        assert_eq!(
            shaped("```\n[1, {\"a\":2}]\n```", &list),
            Some("[1, {\"a\":2}]")
        );
        assert_eq!(shaped("null", &json!({})), Some("null"));
    }
}
