// SPDX-License-Identifier: AGPL-3.0-only
//! ChatGPT through the official `codex app-server`.
//!
//! The client speaks JSON-RPC on its pipes, one message per line. Psyche
//! declares its tools as dynamic tools and leaves the client none of its own.
//! A call the model makes arrives here as a request that stays open while
//! Psyche checks, runs and records the call. The recorded result answers it.
//!
//! Observed with version 0.180.0. The parts used here are experimental.
mod home;
mod limits;

use super::{
    CLIENT, EXTRA_USAGE, Harness, Provider, Resident, UNMANAGED, fatal,
    process::{self, Process},
    slots::{Halt, Report, Slot},
    turn::{Mark, Role, Turn, mark},
};
use crate::live::{
    failure::{later, malformed},
    responses::Responses,
};
use psys_outlets::BoxFuture;
use psys_types::{ModelError, Piece, Stop};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json, value::RawValue};
use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
    time::Duration,
};

const FOLDERS: &[&str] = &[
    "~/.local/bin",
    "~/.npm-global/bin",
    "/opt/homebrew/bin",
    "/usr/local/bin",
    "~/AppData/Roaming/npm",
];

const STARTUP: Duration = Duration::from_secs(60);
/// Choosing a sign-in is not worth a longer wait.
const MEASURE: Duration = Duration::from_secs(5);
/// Above this use, ask for the current limits before every request.
const CLOSE: f64 = 0.9;

/// Everything the client may report about an answer. Any other item means
/// that it used something of its own.
const ITEMS: &[&str] = &[
    "agentMessage",
    "dynamicToolCall",
    "functionCallOutput",
    "reasoning",
    "userMessage",
];

pub(super) struct Codex;

impl Harness for Codex {
    fn program(&self, chosen: Option<&Path>) -> Result<PathBuf, ModelError> {
        match chosen {
            Some(path) => process::chosen(path),
            None => process::find(Provider::Codex.name(), FOLDERS),
        }
        .ok_or_else(|| fatal(CLIENT))
    }

    /// The device code works on any computer: the person opens the link in a
    /// browser elsewhere. The sign-in stays here.
    fn login(&self, program: &Path, directory: Option<&Path>) -> Command {
        let mut command = process::command(program);
        if let Some(directory) = directory {
            // The client refuses a folder that does not exist yet.
            let _ = std::fs::create_dir_all(directory);
            command.env("CODEX_HOME", directory);
        }
        command.args(["login", "--device-auth"]);
        // A sign-in in the system keyring belongs to one folder.
        command.args(["-c", r#"cli_auth_credentials_store="file""#]);
        command
    }

    fn logout(&self, program: &Path, directory: Option<&Path>) -> Option<Command> {
        let mut command = process::command(program);
        if let Some(directory) = directory {
            command.env("CODEX_HOME", directory);
        }
        command.arg("logout");
        // Look where the sign-in above was saved.
        command.args(["-c", r#"cli_auth_credentials_store="file""#]);
        Some(command)
    }

    fn measure<'a>(&'a self, program: &'a Path, slot: &'a Arc<Slot>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let read = async {
                // No conversation starts, so any model describes the client.
                let mut client = Client::start(program, slot, "gpt").await?;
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

fn scratch() -> Result<tempfile::TempDir, Halt> {
    let mut folder = tempfile::Builder::new();
    // It holds the instructions and the conversation, and /tmp is shared.
    #[cfg(unix)]
    folder.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700));
    folder
        .prefix("psyche-codex-")
        .tempdir()
        .map_err(|_| later().into())
}

/// Read the models this client knows. It needs no sign-in and no network.
async fn bundled(program: &Path) -> Result<Value, Halt> {
    let scratch = scratch()?;
    let mut command = process::command(program);
    command
        .args(["debug", "models", "--bundled"])
        .env("CODEX_HOME", scratch.path())
        .env("HOME", scratch.path());
    let mut process =
        Process::spawn(command, scratch, |_| {}).map_err(|_| Halt::from(fatal(CLIENT)))?;
    let mut text = String::new();
    while let Some(line) = process.line().await {
        text.push_str(&line);
    }
    serde_json::from_str(&text).map_err(|_| fatal(CLIENT).into())
}

#[derive(Serialize)]
struct Outgoing<'a, T> {
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<u64>,
    method: &'a str,
    params: T,
}

#[derive(Deserialize)]
struct Incoming<'a> {
    #[serde(borrow)]
    id: Option<&'a RawValue>,
    method: Option<String>,
    #[serde(borrow)]
    params: Option<&'a RawValue>,
    result: Option<Value>,
    error: Option<Value>,
}

/// A started client that is signed in to a subscription.
struct Client {
    process: Process,
    requests: u64,
    /// Lines that arrived while waiting for an answer.
    early: VecDeque<String>,
}

impl Client {
    async fn start(program: &Path, slot: &Arc<Slot>, model: &str) -> Result<Self, Halt> {
        let scratch = scratch()?;
        let catalog = home::catalog(&bundled(program).await?, model)?;
        let directory = slot.directory.as_deref();
        let Some(home) = home::prepare(scratch.path(), directory, &catalog)? else {
            slot.report(Report::AuthError);
            return Err(Halt::SignedOut);
        };
        let mut command = process::command(program);
        command.arg("app-server").env("CODEX_HOME", &home);
        // Shared agent files are also looked up in the person's home.
        command.env("HOME", &home).env("USERPROFILE", &home);
        let limits = slot.clone();
        let watch = move |line: &str| {
            // Model text can contain the name, so the method decides.
            if line.contains("account/rateLimits/updated")
                && let Ok(event) = serde_json::from_str::<Value>(line)
                && event["method"] == "account/rateLimits/updated"
            {
                limits::observe(&limits, &event["params"]["rateLimits"]);
            }
        };
        let process =
            Process::spawn(command, scratch, watch).map_err(|_| Halt::from(fatal(CLIENT)))?;
        let mut client = Self {
            process,
            requests: 0,
            early: VecDeque::new(),
        };
        let hello = json!({
            "clientInfo": {"name": "psyche", "title": null, "version": env!("CARGO_PKG_VERSION")},
            "capabilities": {"experimentalApi": true, "requestAttestation": false},
        });
        if client.call("initialize", hello).await?.is_err() {
            return Err(fatal(CLIENT).into());
        }
        client.process.send(r#"{"method":"initialized"}"#.into());
        // Never send a request on an API key or a cloud account.
        let account = client.call("account/read", json!({"refreshToken": false}));
        let account = account.await?.map_err(|error| refused(slot, &error))?;
        if account["account"]["type"] != "chatgpt" || account["requiresOpenaiAuth"] != true {
            slot.report(Report::AuthError);
            return Err(Halt::SignedOut);
        }
        // These plans have no included use. Every request costs money.
        let plan = account["account"]["planType"].as_str().unwrap_or_default();
        if plan.ends_with("usage_based") || plan == "hc_consumption" {
            return Err(fatal(EXTRA_USAGE).into());
        }
        Ok(client)
    }

    /// Refuse to go on unless the subscription itself covers a request.
    async fn included(&mut self, slot: &Slot) -> Result<(), Halt> {
        let answer = self.call("account/rateLimits/read", Value::Null).await?;
        let answer = answer.map_err(|error| refused(slot, &error))?;
        if limits::included(slot, &answer) {
            return Ok(());
        }
        slot.report(Report::RateLimit {
            family: None,
            reset_at: None,
        });
        Err(Halt::Exhausted)
    }

    fn send(&mut self, method: &str, params: impl Serialize) -> Result<u64, Halt> {
        self.requests += 1;
        let line = serde_json::to_string(&Outgoing {
            id: Some(self.requests),
            method,
            params,
        });
        self.process
            .send(line.map_err(|_| Halt::from(malformed()))?);
        Ok(self.requests)
    }

    /// Send a request and wait for its answer. Everything else stays in order.
    async fn call(
        &mut self,
        method: &str,
        params: impl Serialize,
    ) -> Result<Result<Value, Value>, Halt> {
        let id = self.send(method, params)?.to_string();
        loop {
            let line = self.process.line().await.ok_or_else(|| {
                Halt::from(if self.requests == 1 {
                    fatal(CLIENT)
                } else {
                    later()
                })
            })?;
            let message: Incoming =
                serde_json::from_str(&line).map_err(|_| Halt::from(malformed()))?;
            if message.method.is_some() || message.id.is_none_or(|known| known.get() != id) {
                self.early.push_back(line);
                continue;
            }
            return Ok(match message.error {
                Some(error) => Err(error),
                None => Ok(message.result.unwrap_or_default()),
            });
        }
    }

    async fn line(&mut self) -> Option<String> {
        match self.early.pop_front() {
            Some(line) => Some(line),
            None => self.process.line().await,
        }
    }
}

/// An account request failed. Without its answer no limit is known, so no
/// request may follow.
fn refused(slot: &Slot, error: &Value) -> Halt {
    let text = error["message"].as_str().unwrap_or_default();
    let text = text.to_ascii_lowercase();
    if ["401", "unauthorized", "sign in again", "log in again"]
        .iter()
        .any(|sign| text.contains(sign))
    {
        slot.report(Report::AuthError);
        return Halt::SignedOut;
    }
    later().into()
}

/// What the client is doing between two of Psyche's requests.
#[derive(PartialEq)]
enum State {
    /// Working on a request.
    Busy,
    /// The answer is complete and the client waits for a message.
    Idle,
    /// The client waits for the results of these calls.
    Calls(Vec<String>),
    /// The client cannot take another request.
    Spent,
}

struct Session {
    client: Client,
    slot: Arc<Slot>,
    model: String,
    effort: Option<String>,
    schema: Option<Box<RawValue>>,
    head: Mark,
    /// Every message the client knows, by its recorded bytes.
    known: Vec<Mark>,
    tools: Vec<String>,
    thread: String,
    /// The request that started the current turn, and the turn it started.
    asked: u64,
    turn: Option<String>,
    state: State,
    /// Items of the current answer, as the provider sent them.
    output: Vec<Value>,
    calls: Vec<String>,
    unknown: bool,
    /// Input, cached, cache written and output counts. A count that the client
    /// left out once is unknown for the whole answer, and unknown is not zero.
    usage: Option<[Option<u64>; 4]>,
    /// Whether any part of the current answer has arrived.
    heard: bool,
    /// Call IDs and the requests that wait for their results.
    open: Vec<(String, Box<RawValue>)>,
    results: HashMap<String, String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Params {
    thread_id: Option<String>,
    turn_id: Option<String>,
    #[serde(default)]
    item: Value,
    #[serde(default)]
    turn: Value,
    #[serde(default)]
    error: Value,
    #[serde(default)]
    usage: Value,
    #[serde(default)]
    will_retry: bool,
    delta: Option<Value>,
    call_id: Option<String>,
    tool: Option<String>,
    namespace: Option<String>,
    auth_mode: Option<String>,
}

/// Recorded items as the client takes them. It needs the type that the
/// provider lets a message leave out.
fn items<'a>(messages: impl Iterator<Item = &'a RawValue>) -> Result<Vec<Box<RawValue>>, Halt> {
    #[derive(Deserialize)]
    struct Kind<'a> {
        #[serde(rename = "type", borrow)]
        kind: Option<std::borrow::Cow<'a, str>>,
    }
    let bad = |_| Halt::from(malformed());
    let mut items = Vec::new();
    for raw in messages {
        let Kind { kind } = serde_json::from_str(raw.get()).map_err(bad)?;
        items.push(match kind.as_deref() {
            // Encrypted for the account that produced it. Another sign-in, or
            // the same one later, could be refused for repeating it.
            Some("reasoning") => continue,
            Some(_) => raw.to_owned(),
            None => {
                let rest = raw.get().trim_start().trim_start_matches('{');
                RawValue::from_string(format!(r#"{{"type":"message",{rest}"#)).map_err(bad)?
            }
        });
    }
    Ok(items)
}

impl Session {
    async fn start(program: &Path, slot: &Arc<Slot>, turn: &Turn<'_>) -> Result<Self, Halt> {
        if turn.model.is_empty() || turn.model.contains(char::is_control) {
            return Err(ModelError::Refused("Unknown model".into()).into());
        }
        let mut client = Client::start(program, slot, &turn.model).await?;
        client.included(slot).await?;
        if slot.limited(&turn.model).is_some() {
            return Err(Halt::Exhausted);
        }
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Tool<'a> {
            #[serde(rename = "type")]
            kind: &'a str,
            name: &'a str,
            description: &'a str,
            input_schema: &'a RawValue,
        }
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Thread<'a> {
            model: &'a str,
            model_provider: &'a str,
            allow_provider_model_fallback: bool,
            cwd: &'a Path,
            // The client asks nobody. Psyche's own check follows every call.
            approval_policy: &'a str,
            sandbox: &'a str,
            environments: [(); 0],
            ephemeral: bool,
            base_instructions: &'a str,
            dynamic_tools: Vec<Tool<'a>>,
            experimental_raw_events: bool,
        }
        let cwd = client.process.scratch.path().to_owned();
        let tools = turn.tools.iter().map(|tool| Tool {
            kind: "function",
            name: &tool.name,
            description: &tool.description,
            input_schema: tool.input_schema,
        });
        let thread = Thread {
            model: &turn.model,
            model_provider: "openai",
            allow_provider_model_fallback: false,
            cwd: &cwd,
            approval_policy: "never",
            sandbox: "read-only",
            environments: [],
            ephemeral: true,
            base_instructions: &turn.system,
            dynamic_tools: tools.collect(),
            experimental_raw_events: true,
        };
        let started = client.call("thread/start", thread).await?;
        let started = started.map_err(|_| Halt::from(fatal(CLIENT)))?;
        if started["model"] != turn.model.as_str() || started["modelProvider"] != "openai" {
            return Err(ModelError::Fatal("Rhea received a different model".into()).into());
        }
        let thread = started["thread"]["id"].as_str();
        let thread = thread.ok_or_else(|| Halt::from(fatal(CLIENT)))?.to_owned();
        let schema = turn.schema.clone().map(RawValue::from_string).transpose();
        let mut session = Self {
            client,
            slot: slot.clone(),
            model: turn.model.clone(),
            effort: turn.effort.clone(),
            schema: schema.map_err(|_| Halt::from(malformed()))?,
            head: turn.head,
            known: turn.messages.iter().map(|message| message.mark).collect(),
            tools: turn.tools.iter().map(|tool| tool.name.clone()).collect(),
            thread,
            asked: 0,
            turn: None,
            state: State::Busy,
            output: Vec::new(),
            calls: Vec::new(),
            unknown: false,
            usage: None,
            heard: false,
            open: Vec::new(),
            results: HashMap::new(),
        };
        let messages = turn.messages.iter().flat_map(|m| m.blocks.iter().copied());
        session.ask(items(messages)?).await?;
        Ok(session)
    }

    /// Add messages to the conversation and ask for an answer to all of it.
    async fn ask(&mut self, items: Vec<Box<RawValue>>) -> Result<(), Halt> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Inject<'a> {
            thread_id: &'a str,
            items: Vec<Box<RawValue>>,
        }
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Begin<'a> {
            thread_id: &'a str,
            input: [(); 0],
            #[serde(skip_serializing_if = "Option::is_none")]
            effort: Option<&'a str>,
            #[serde(skip_serializing_if = "Option::is_none")]
            output_schema: Option<&'a RawValue>,
        }
        let thread_id = &self.thread;
        let inject = Inject { thread_id, items };
        if self
            .client
            .call("thread/inject_items", inject)
            .await?
            .is_err()
        {
            return Err(ModelError::Refused("Invalid model input".into()).into());
        }
        self.turn = None;
        let begin = Begin {
            thread_id,
            input: [],
            effort: self.effort.as_deref(),
            output_schema: self.schema.as_deref(),
        };
        self.asked = self.client.send("turn/start", begin)?;
        Ok(())
    }

    /// Answer every open tool request whose result Psyche has recorded.
    fn release(&mut self) {
        let (results, process) = (&mut self.results, &self.client.process);
        self.open.retain(|(call, request)| {
            let Some(text) = results.remove(call) else {
                return true;
            };
            // The text already says what failed, as it does over HTTP.
            let result =
                json!({"contentItems": [{"type": "inputText", "text": text}], "success": true});
            process.send(format!(r#"{{"id":{},"result":{result}}}"#, request.get()));
            false
        });
    }

    async fn step(&mut self) -> Result<Vec<Piece>, Halt> {
        let line = self.client.line().await;
        let line = line.ok_or_else(|| Halt::from(later()))?;
        let bad = |_| Halt::from(malformed());
        let message: Incoming = serde_json::from_str(&line).map_err(bad)?;
        let Some(method) = message.method else {
            if message
                .id
                .is_some_and(|id| id.get() == self.asked.to_string())
            {
                let turn = message.result.unwrap_or_default();
                let turn = turn["turn"]["id"].as_str();
                self.turn = Some(turn.ok_or_else(|| Halt::from(later()))?.to_owned());
            }
            return Ok(vec![]);
        };
        let params = message.params.map_or("{}", RawValue::get);
        let params: Params = serde_json::from_str(params).map_err(bad)?;
        // Only a sub-agent works in another conversation, and none is allowed.
        if params.thread_id.as_ref().is_some_and(|t| *t != self.thread) {
            return Err(fatal(UNMANAGED).into());
        }
        if let Some(request) = message.id {
            // The client also asks to run commands, change files or refresh a
            // credential. Nothing here may agree to that.
            let known = params.tool.is_some_and(|tool| self.tools.contains(&tool));
            let (Some(call), true, None, "item/tool/call") =
                (params.call_id, known, params.namespace, method.as_str())
            else {
                return Err(fatal(UNMANAGED).into());
            };
            self.open.push((call, request.to_owned()));
            self.release();
            return Ok(vec![]);
        }
        let current = params.turn_id.is_some() && params.turn_id == self.turn;
        match method.as_str() {
            "item/agentMessage/delta" if current => {
                self.receive()?;
                let Some(Value::String(text)) = params.delta else {
                    return Err(malformed().into());
                };
                Ok(vec![Piece::Text(text)])
            }
            "item/started" => match params.item["type"].as_str() {
                Some(kind) if ITEMS.contains(&kind) => Ok(vec![]),
                Some("contextCompaction") => Err(ModelError::TooLong.into()),
                _ => Err(fatal(UNMANAGED).into()),
            },
            // Psyche shortens conversations, and the journal still holds this one.
            "thread/compacted" => Err(ModelError::TooLong.into()),
            "model/rerouted" => {
                Err(ModelError::Fatal("Rhea received a different model".into()).into())
            }
            "account/updated" if params.auth_mode.as_deref() != Some("chatgpt") => {
                self.slot.report(Report::AuthError);
                Err(Halt::SignedOut)
            }
            "rawResponseItem/completed" if current => {
                self.item(params.item)?;
                Ok(vec![])
            }
            "rawResponse/completed" if current => {
                let counts = [
                    "inputTokens",
                    "cachedInputTokens",
                    "cacheWriteInputTokens",
                    "outputTokens",
                ]
                .map(|name| params.usage[name].as_u64());
                self.usage = Some(match self.usage {
                    None => counts,
                    Some(total) => std::array::from_fn(|i| Some(total[i]? + counts[i]?)),
                });
                if self.calls.is_empty() {
                    return Ok(vec![]);
                }
                let state = if self.unknown {
                    State::Spent
                } else {
                    State::Calls(std::mem::take(&mut self.calls))
                };
                self.finish(state)
            }
            // The client asks the provider again by itself. That is harmless
            // only while nothing of the first answer was released.
            "error" if params.will_retry && !self.heard => Ok(vec![]),
            "error" => Err(self.failure(&params.error)),
            "turn/completed" => match params.turn["status"].as_str() {
                _ if params.turn["id"].as_str() != self.turn.as_deref() => Ok(vec![]),
                Some("completed") if self.state == State::Busy => self.finish(State::Idle),
                Some("completed") => Err(Halt::Stale),
                _ => Err(self.failure(&params.turn["error"])),
            },
            _ => Ok(vec![]),
        }
    }

    /// Part of an answer arrived. An answer the client asked for without every
    /// recorded result does not follow from the journal.
    fn receive(&mut self) -> Result<(), Halt> {
        if self.state != State::Busy || !self.results.is_empty() {
            return Err(Halt::Stale);
        }
        self.heard = true;
        Ok(())
    }

    fn item(&mut self, mut item: Value) -> Result<(), Halt> {
        let fields = item
            .as_object_mut()
            .ok_or_else(|| Halt::from(malformed()))?;
        // The client's own notes. Another connection would refuse them.
        fields.retain(|name, value| !value.is_null() && !name.starts_with("internal_"));
        match item["type"].as_str() {
            Some("reasoning") => {}
            Some("message") if item["role"] == "assistant" => {}
            Some("message" | "function_call_output") => return Ok(()),
            Some("function_call") => {
                // The client answers a call to an unknown tool itself. Psyche
                // refuses the call in the next, separate request.
                let known = item["name"]
                    .as_str()
                    .is_some_and(|name| self.tools.iter().any(|tool| tool == name));
                self.unknown |= !known || !item["namespace"].is_null();
                let call = item["call_id"].as_str().unwrap_or_default();
                self.calls.push(call.to_owned());
            }
            Some("compaction" | "context_compaction" | "compaction_summary") => {
                return Err(ModelError::TooLong.into());
            }
            _ => return Err(fatal(UNMANAGED).into()),
        }
        self.receive()?;
        self.output.push(item);
        Ok(())
    }

    /// Read the whole answer the way the HTTP connection does, so both record
    /// the same blocks and refuse the same mistakes.
    fn finish(&mut self, state: State) -> Result<Vec<Piece>, Halt> {
        let [input, cached, written, output] = self.usage.take().unwrap_or_default();
        let body = json!({
            "status": "completed",
            "model": self.model,
            "output": std::mem::take(&mut self.output),
            "usage": {
                "input_tokens": input,
                "input_tokens_details": {"cached_tokens": cached, "cache_write_tokens": written},
                "output_tokens": output,
            },
        });
        let pieces = Responses::new(self.model.clone()).body(&body.to_string())?;
        for piece in &pieces {
            if let Piece::Block(block) = piece {
                let recorded = psys_outlets::wire::responses_block(block)?;
                self.known.push(mark(recorded.as_bytes()));
            }
        }
        self.heard = false;
        self.state = match pieces.last() {
            Some(Piece::End(Stop::Done | Stop::Calls)) => state,
            _ => State::Spent,
        };
        Ok(pieces)
    }

    /// The provider's text can name an account or offer to sell usage. It
    /// never leaves this function.
    fn failure(&self, error: &Value) -> Halt {
        let info = &error["codexErrorInfo"];
        let detail = info.as_object().and_then(|kinds| kinds.iter().next());
        let kind = detail.map(|(name, _)| name.as_str()).or(info.as_str());
        let status = detail.and_then(|(_, detail)| detail["httpStatusCode"].as_u64());
        match kind.unwrap_or_default() {
            "contextWindowExceeded" => ModelError::TooLong.into(),
            "usageLimitExceeded" | "sessionBudgetExceeded" => self.exhausted(),
            kind if kind.ends_with("SpendLimitExceeded") => self.exhausted(),
            _ if status == Some(429) && self.slot.limited(&self.model).is_some() => Halt::Exhausted,
            "unauthorized" => self.signed_out(),
            _ if matches!(status, Some(401 | 403)) => self.signed_out(),
            "modelNotFound" => ModelError::Refused("Unknown model".into()).into(),
            "badRequest" => ModelError::Refused("Invalid model input".into()).into(),
            "cyberPolicy" | "bioPolicy" | "misalignmentPolicyViolation" => {
                ModelError::Refused("Content refused".into()).into()
            }
            _ => later().into(),
        }
    }

    fn exhausted(&self) -> Halt {
        // The client usually reports the limit and its reset just before.
        if self.slot.limited(&self.model).is_none() {
            self.slot.report(Report::RateLimit {
                family: None,
                reset_at: None,
            });
        }
        Halt::Exhausted
    }

    fn signed_out(&self) -> Halt {
        self.slot.report(Report::AuthError);
        Halt::SignedOut
    }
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
        match &self.state {
            State::Idle => {
                !new.is_empty() && new.iter().all(|m| m.role == Role::User && !m.answers_tools)
            }
            // Anything beyond the results has no exact place in an open turn.
            State::Calls(calls) => {
                let results = || new.iter().filter_map(|m| m.results.as_ref()).flatten();
                new.len() == calls.len()
                    && results().count() == calls.len()
                    && calls.iter().all(|id| results().any(|r| r.id == *id))
            }
            State::Busy | State::Spent => false,
        }
    }

    fn resume<'a>(&'a mut self, turn: &'a Turn) -> BoxFuture<'a, Result<(), Halt>> {
        Box::pin(async move {
            // The client reports use after an answer, and only once the tools
            // are done. Close to a limit that is too late.
            if self.slot.standing().used.is_some_and(|used| used >= CLOSE) {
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
            if let State::Calls(_) = self.state {
                self.state = State::Busy;
                let results = new.iter().filter_map(|m| m.results.as_ref()).flatten();
                self.results = results.map(|r| (r.id.clone(), r.text.clone())).collect();
                self.release();
                return Ok(());
            }
            self.state = State::Busy;
            self.ask(items(new.iter().flat_map(|m| m.blocks.iter().copied()))?)
                .await
        })
    }

    fn next(&mut self) -> BoxFuture<'_, Result<Vec<Piece>, Halt>> {
        Box::pin(self.step())
    }

    fn ready(&self) -> bool {
        matches!(self.state, State::Idle | State::Calls(_))
            && self.slot.limited(&self.model).is_none()
    }
}
