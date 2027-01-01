// SPDX-License-Identifier: AGPL-3.0-only
//! Claude through the official `claude` command line client.
//!
//! The client speaks newline-delimited JSON on its pipes. Psyche declares its
//! tools as an in-process MCP server on the same pipes and switches off the
//! client's own tools, so a call the model makes arrives here as a request.
//! It stays open while Psyche checks, runs and records the call, and the
//! recorded result answers it.
mod mcp;
mod transcript;

use super::{
    CLIENT, EXTRA_USAGE, Harness, Provider, Resident, SETTLE, UNMANAGED, clock, fatal,
    process::{self, Process},
    slots::{Halt, Report, Slot, Window},
    turn::{Mark, Role, Thinking, Turn, said},
};
use crate::live::{
    Thought,
    anthropic::Anthropic,
    failure::{THINKING, classify, later, malformed},
};
use mcp::{Declared, Request};
use psys_outlets::BoxFuture;
use psys_types::{Block, ModelError, Piece, Stop};
use serde::Deserialize;
use serde_json::{Value, json, value::RawValue};
use std::{
    collections::HashMap,
    fs::File,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};

/// The client answers through this tool when a schema shapes the answer.
const STRUCTURED: &str = "StructuredOutput";

/// A model name with this ending has the long context. Answers leave it out.
const LONG: &str = "[1m]";
/// What the client warned about while it started, in its private folder. It
/// ignores an effort that it does not know and thinks as usual, so the provider
/// would never hear of the choice.
const NOTES: &str = "notes.txt";
const IGNORED: &str = "Unknown --effort value";

const FOLDERS: &[&str] = &[
    "~/.local/bin",
    "~/.claude/local",
    "~/.npm-global/bin",
    "/opt/homebrew/bin",
    "/usr/local/bin",
    "~/AppData/Roaming/npm",
];

const STARTUP: Duration = Duration::from_secs(60);
/// The limit report follows an answer at once. A tool can finish even sooner.
const REPORT: Duration = Duration::from_millis(100);

const BUDGET: &str = "MAX_THINKING_TOKENS";
const SMALLEST_BUDGET: u64 = 1024;

const QUIET: &str = "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC";

/// Settings that keep the conversation and its cache in Psyche's hands. The
/// client would otherwise add to it, shorten it or switch models.
const SETTINGS: &[(&str, &str)] = &[
    // Psyche shortens conversations. A changing token reminder would also
    // break the prompt cache on every request.
    ("DISABLE_COMPACT", "1"),
    ("DISABLE_AUTO_COMPACT", "1"),
    ("CLAUDE_CODE_TOTAL_TOKENS_REMINDER", "off"),
    // Every declared tool stays in the cached prefix, whole and unmixed with
    // tools from the person's account.
    ("ENABLE_TOOL_SEARCH", "false"),
    ("ENABLE_CLAUDEAI_MCP_SERVERS", "false"),
    ("CLAUDE_CODE_MAX_MCP_DESCRIPTION_LENGTH", "65536"),
    ("MAX_MCP_OUTPUT_TOKENS", "1000000"),
    // A call waits as long as a person needs to approve it.
    ("MCP_TOOL_TIMEOUT", "86400000"),
    ("CLAUDE_CODE_DISABLE_MCP_TASK_BACKGROUND", "1"),
    ("CLAUDE_CODE_DISABLE_BACKGROUND_TASKS", "1"),
    // Psyche decides whether to ask again and which model answers.
    ("CLAUDE_CODE_MAX_RETRIES", "0"),
    ("CLAUDE_CODE_DISABLE_NONSTREAMING_FALLBACK", "1"),
    ("CLAUDE_CODE_NO_MODEL_FALLBACK", "1"),
    ("CLAUDE_CODE_DISABLE_REFUSAL_FALLBACK", "1"),
    // Nothing from this computer or an earlier session joins the request.
    ("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1"),
    ("CLAUDE_CODE_DISABLE_CLAUDE_MDS", "1"),
    ("CLAUDE_CODE_DISABLE_ENVIRONMENT_INFO", "1"),
    ("CLAUDE_CODE_DISABLE_CURRENT_DATE", "1"),
    (QUIET, "1"),
    ("DISABLE_AUTOUPDATER", "1"),
];

const PIPES: [&str; 6] = [
    "-p",
    "--input-format",
    "stream-json",
    "--output-format",
    "stream-json",
    "--verbose",
];
/// None of the client's tools, and none from its configuration.
const BARE: [&str; 7] = [
    "--tools",
    "",
    "--strict-mcp-config",
    "--setting-sources",
    "",
    "--disable-slash-commands",
    "--no-session-persistence",
];

const USAGE_HELLO: &str = r#"{"type":"control_request","request_id":"psyche-start","request":{"subtype":"initialize","hooks":null}}"#;
const USAGE: &str =
    r#"{"type":"control_request","request_id":"psyche-usage","request":{"subtype":"get_usage"}}"#;
/// Choosing a sign-in is not worth a longer wait.
const MEASURE: Duration = Duration::from_secs(5);

pub(super) struct Claude;

fn command(program: &Path, directory: Option<&Path>) -> Command {
    let mut command = process::command(program);
    // The client looks its default sign-in up differently when the same path
    // is spelled out, so leave the default unnamed.
    let default = process::home().map(|home| home.join(".claude"));
    if let Some(directory) = directory.filter(|dir| Some(*dir) != default.as_deref()) {
        command.env("CLAUDE_CONFIG_DIR", directory);
    }
    command
}

impl Harness for Claude {
    fn program(&self, chosen: Option<&Path>) -> Result<PathBuf, ModelError> {
        match chosen {
            Some(path) => process::chosen(path),
            None => process::find(Provider::Claude.name(), FOLDERS),
        }
        .ok_or_else(|| fatal(CLIENT))
    }

    fn login(&self, program: &Path, directory: Option<&Path>) -> Command {
        let mut command = command(program, directory);
        // Never `--console`: that signs in to pay-as-you-go API billing.
        command.args(["auth", "login", "--claudeai"]);
        command
    }

    fn logout(&self, program: &Path, directory: Option<&Path>) -> Option<Command> {
        let mut command = command(program, directory);
        command.args(["auth", "logout"]);
        Some(command)
    }

    fn measure<'a>(&'a self, program: &'a Path, slot: &'a Arc<Slot>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let _ = tokio::time::timeout(MEASURE, measure(program, slot)).await;
        })
    }

    fn open<'a>(
        &'a self,
        program: &'a Path,
        slot: &'a Arc<Slot>,
        turn: &'a Turn,
    ) -> BoxFuture<'a, Result<Box<dyn Resident>, Halt>> {
        Box::pin(async move {
            if !slot.checked.load(Ordering::Relaxed) {
                check_sign_in(program, slot).await?;
            }
            let session = Session::start(program, slot, turn).await?;
            Ok(Box::new(session) as Box<dyn Resident>)
        })
    }
}

fn scratch() -> Result<tempfile::TempDir, Halt> {
    let mut folder = tempfile::Builder::new();
    // It holds the instructions and the conversation, and /tmp is shared.
    #[cfg(unix)]
    folder.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700));
    folder
        .prefix("psyche-claude-")
        .tempdir()
        .map_err(|_| later().into())
}

/// Ask the client who is signed in. It answers without calling a model. Only
/// a subscription passes, because the person chose one for this connection.
async fn check_sign_in(program: &Path, slot: &Slot) -> Result<(), Halt> {
    let mut command = command(program, slot.directory.as_deref());
    command.args(["auth", "status", "--json"]);
    let mut process =
        Process::spawn(command, scratch()?, |_| {}).map_err(|_| Halt::from(fatal(CLIENT)))?;
    let mut text = String::new();
    let read = async {
        while let Some(line) = process.line().await {
            text.push_str(&line);
        }
    };
    if tokio::time::timeout(STARTUP, read).await.is_err() {
        return Err(later().into());
    }
    let status: Value = serde_json::from_str(&text).map_err(|_| Halt::from(fatal(CLIENT)))?;
    let subscribed = status["loggedIn"] == true
        && status["authMethod"] == "claude.ai"
        && status["apiProvider"] == "firstParty";
    if subscribed {
        slot.checked.store(true, Ordering::Relaxed);
        Ok(())
    } else {
        slot.report(Report::AuthError);
        Err(Halt::SignedOut)
    }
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
    process: Process,
    slot: Arc<Slot>,
    model: String,
    head: Mark,
    /// Every message the client knows, by its recorded bytes.
    known: Vec<Mark>,
    tools: Declared,
    structured: bool,
    /// The message to send once the client is ready.
    prompt: Option<String>,
    /// Whether the client accepted the declared tools.
    started: bool,
    decoder: Option<Anthropic>,
    /// The finished answer, held until the client settles.
    answer: Vec<Piece>,
    thinking_tokens: Option<u64>,
    state: State,
    /// Tool requests the client has open.
    open: Vec<Request>,
    results: HashMap<String, Value>,
    answered: Instant,
    reported: bool,
}

#[derive(Deserialize)]
struct Envelope<'a> {
    #[serde(rename = "type")]
    kind: String,
    #[serde(borrow)]
    event: Option<&'a RawValue>,
    parent_tool_use_id: Option<String>,
}

/// The model family a window is limited to. Its name ends with the family.
fn family(window: &str) -> Option<String> {
    let name = window.strip_prefix("seven_day_")?;
    ["opus", "sonnet", "haiku"]
        .contains(&name)
        .then(|| name.to_owned())
}

/// Read one `rate_limit_info`, which follows every answer and refusal.
fn observe(slot: &Slot, info: &Value) {
    let name = info["rateLimitType"].as_str().unwrap_or_default();
    let family = family(name);
    let reset_at = info["resetsAt"].as_u64().map(|s| s.saturating_mul(1000));
    let used = info["utilization"].as_f64();
    let paid = info["isUsingOverage"] == true || info["overageInUse"] == true;
    // The provider continues on extra usage past the limit.
    let payable = paid
        || matches!(
            info["overageStatus"].as_str(),
            Some("allowed" | "allowed_warning")
        );
    let rejected = info["status"] == "rejected";
    if rejected && !payable {
        slot.report(Report::RateLimit { family, reset_at });
        return;
    }
    // Extra usage begins where the allowance ends. If the provider refuses it
    // as well, the answer itself says so.
    if let Some(used) = used.or((rejected || paid).then_some(1.0)) {
        slot.report(Report::Headroom {
            name: name.to_owned(),
            window: Window {
                family,
                used,
                reset_at,
                weekly: name.starts_with("seven_day"),
            },
            payable,
        });
    }
}

/// Read the client's own usage report, whose percentages run to 100.
fn headroom(slot: &Slot, limits: &Value) {
    let payable = limits["extra_usage"]["is_enabled"] == true;
    for (name, window) in limits.as_object().into_iter().flatten() {
        let family = family(name);
        if family.is_none() && !matches!(name.as_str(), "five_hour" | "seven_day") {
            continue;
        }
        if let Some(percent) = window["utilization"].as_f64() {
            slot.report(Report::Headroom {
                name: name.clone(),
                window: Window {
                    family,
                    used: percent / 100.0,
                    reset_at: window["resets_at"].as_str().and_then(clock::parse),
                    weekly: name.starts_with("seven_day"),
                },
                payable,
            });
        }
    }
}

/// Ask the client for the account's use. It sends no model request.
async fn measure(program: &Path, slot: &Slot) -> Option<()> {
    let mut command = command(program, slot.directory.as_deref());
    command.args(PIPES).args(BARE);
    // This switch also stops the usage report, so name the rest one by one.
    let settings = SETTINGS.iter().copied();
    command.envs(settings.filter(|(name, _)| *name != QUIET));
    command.envs([("DISABLE_TELEMETRY", "1"), ("DISABLE_ERROR_REPORTING", "1")]);
    let mut process = Process::spawn(command, scratch().ok()?, |_| {}).ok()?;
    process.send(USAGE_HELLO.into());
    process.send(USAGE.into());
    while let Some(line) = process.line().await {
        let event: Value = serde_json::from_str(&line).ok()?;
        let response = &event["response"];
        if event["type"] == "control_response" && response["request_id"] == "psyche-usage" {
            headroom(slot, &response["response"]["rate_limits"]);
            return Some(());
        }
    }
    None
}

fn watch(slot: Arc<Slot>) -> impl Fn(&str) + Send + 'static {
    move |line| {
        // Model text can contain the name, so the event type decides.
        if line.contains("rate_limit_event")
            && let Ok(event) = serde_json::from_str::<Value>(line)
            && event["type"] == "rate_limit_event"
        {
            observe(&slot, &event["rate_limit_info"]);
        }
    }
}

fn user(blocks: &[&RawValue]) -> Result<String, Halt> {
    let content = serde_json::value::to_raw_value(blocks).map_err(|_| Halt::from(malformed()))?;
    #[derive(serde::Serialize)]
    struct Said<'a> {
        role: &'a str,
        content: &'a RawValue,
    }
    #[derive(serde::Serialize)]
    struct Line<'a> {
        #[serde(rename = "type")]
        kind: &'a str,
        message: Said<'a>,
        parent_tool_use_id: Option<&'a str>,
        session_id: &'a str,
    }
    serde_json::to_string(&Line {
        kind: "user",
        message: Said {
            role: "user",
            content: &content,
        },
        parent_tool_use_id: None,
        session_id: "",
    })
    .map_err(|_| malformed().into())
}

impl Session {
    async fn start(program: &Path, slot: &Arc<Slot>, turn: &Turn<'_>) -> Result<Self, Halt> {
        if turn.model.starts_with('-') || turn.model.contains(char::is_control) {
            return Err(ModelError::Refused("Unknown model".into()).into());
        }
        let tools = Declared::new(&turn.tools)?;
        let scratch = scratch()?;
        let write = |name: &str, text: &str| {
            let path = scratch.path().join(name);
            std::fs::write(&path, text)
                .map(|()| path)
                .map_err(|_| Halt::from(later()))
        };
        let mut command = command(program, slot.directory.as_deref());
        command.args(PIPES).args(BARE);
        command.args([
            "--include-partial-messages",
            // The client asks nobody. Psyche's own check follows every call.
            "--permission-mode",
            "dontAsk",
            "--allowedTools",
            mcp::ALLOWED,
            "--mcp-config",
            mcp::CONFIG,
            "--model",
            &turn.model,
        ]);
        command.envs(SETTINGS.iter().copied());
        command.env("CLAUDE_CODE_MAX_OUTPUT_TOKENS", turn.max_output.to_string());
        // Instructions go through a private file. Other users can read arguments.
        if turn.system.is_empty() {
            command.args(["--system-prompt", ""]);
        } else {
            command.arg("--system-prompt-file");
            command.arg(write("system.txt", &turn.system)?);
        }
        match turn.thinking {
            Thinking::Unset => {}
            // CLAUDE_CODE_DISABLE_THINKING only leaves the setting out, and a
            // model that thinks by default would go on thinking.
            Thinking::Off => {
                command.env(BUDGET, "0");
            }
            Thinking::Budget(tokens) => {
                // The client would silently move any other budget into range.
                if tokens < SMALLEST_BUDGET || tokens >= u64::from(turn.max_output) {
                    let why = "The Claude client changes a thinking budget below 1024 or not below the output limit. Choose one in between or an effort";
                    return Err(ModelError::Refused(why.into()).into());
                }
                command.env(BUDGET, tokens.to_string());
                // Models that offer both would otherwise ignore the budget.
                command.env("CLAUDE_CODE_DISABLE_ADAPTIVE_THINKING", "1");
            }
            Thinking::Other => {
                let why = "The Claude client accepts only a thinking budget, adaptive or off";
                return Err(ModelError::Refused(why.into()).into());
            }
        }
        if let Some(effort) = &turn.effort {
            command.args(["--effort", effort]);
        }
        if let Some(schema) = &turn.schema {
            command.args(["--json-schema", schema]);
        }
        // The last answer splits what the client should know from what it
        // should answer. Results answer calls inside the history, so a request
        // that ends with them continues an interrupted turn instead.
        let new = turn
            .messages
            .iter()
            .rposition(|message| message.role == Role::Assistant)
            .map_or(0, |last| last + 1);
        let (history, tail) = turn.messages.split_at(new);
        let interrupted = tail.iter().any(|message| message.answers_tools);
        let history = if interrupted { &turn.messages } else { history };
        if !history.is_empty() {
            let seed = transcript::seed(history, &turn.model, scratch.path())?;
            command.arg("--resume").arg(write("history.jsonl", &seed)?);
        }
        let prompt = if interrupted {
            command.env("CLAUDE_CODE_RESUME_INTERRUPTED_TURN", "1");
            None
        } else {
            let blocks: Vec<_> = tail.iter().flat_map(|m| m.blocks.iter().copied()).collect();
            Some(user(&blocks)?)
        };
        let notes = File::create(scratch.path().join(NOTES)).map_err(|_| Halt::from(later()))?;
        let process = Process::spawn_noting(command, notes.into(), scratch, watch(slot.clone()))
            .map_err(|_| Halt::from(fatal(CLIENT)))?;
        process.send(mcp::HELLO.into());
        let mut session = Self {
            process,
            slot: slot.clone(),
            model: turn.model.clone(),
            head: turn.head,
            known: turn.messages.iter().map(|message| message.mark).collect(),
            tools,
            structured: turn.schema.is_some(),
            prompt,
            started: false,
            decoder: None,
            answer: Vec::new(),
            thinking_tokens: None,
            state: State::Busy,
            open: Vec::new(),
            results: HashMap::new(),
            answered: Instant::now(),
            reported: false,
        };
        let ready = async {
            while !session.started {
                session.step().await?;
            }
            Ok(())
        };
        match tokio::time::timeout(STARTUP, ready).await {
            Ok(ready) => ready.map(|()| session),
            Err(_) => Err(later().into()),
        }
    }

    /// Answer every open tool request whose result Psyche has recorded.
    fn release(&mut self) {
        let results = &mut self.results;
        let process = &self.process;
        self.open.retain(|request| {
            let Some(result) = results.remove(&request.call) else {
                return true;
            };
            process.send(request.answer(&result));
            false
        });
    }

    async fn step(&mut self) -> Result<Vec<Piece>, Halt> {
        let Some(line) = self.process.line().await else {
            return Err(if self.started {
                later().into()
            } else {
                fatal(CLIENT).into()
            });
        };
        let envelope: Envelope =
            serde_json::from_str(&line).map_err(|_| Halt::from(malformed()))?;
        // Only a subagent answers under another call, and none is allowed.
        if envelope.parent_tool_use_id.is_some() {
            return Err(fatal(UNMANAGED).into());
        }
        if envelope.kind == "stream_event" {
            let event = envelope.event.ok_or_else(|| Halt::from(malformed()))?;
            return self.stream(event.get());
        }
        let event = || serde_json::from_str::<Value>(&line).map_err(|_| Halt::from(malformed()));
        match envelope.kind.as_str() {
            "control_request" => match self.tools.request(&event()?) {
                mcp::Reply::Now(reply) => self.process.send(reply),
                mcp::Reply::Call(request) => {
                    self.open.push(request);
                    self.release();
                }
                mcp::Reply::Unsupported => return Err(fatal(CLIENT).into()),
            },
            "control_response" => {
                if event()?["response"]["subtype"] != "success" {
                    return Err(fatal(CLIENT).into());
                }
                // The client reads its arguments before it answers this.
                let notes = std::fs::read(self.process.folder().join(NOTES));
                let notes = notes.unwrap_or_default();
                if String::from_utf8_lossy(&notes).contains(IGNORED) {
                    return Err(ModelError::Refused(THINKING.into()).into());
                }
                self.started = true;
                if let Some(prompt) = self.prompt.take() {
                    self.process.send(prompt);
                }
            }
            "system" => {
                let event = event()?;
                if event["subtype"] == "init" && !self.managed(&event) {
                    return Err(fatal(UNMANAGED).into());
                }
            }
            "rate_limit_event" => self.reported = true,
            "result" => return self.settle(&event()?),
            _ => {}
        }
        Ok(vec![])
    }

    /// Whether the client offers exactly the declared tools and answers through
    /// the chosen sign-in instead of an API key. It reports this before its
    /// first request.
    fn managed(&self, init: &Value) -> bool {
        let Some(offered) = init["tools"].as_array() else {
            return false;
        };
        let known = |name: &Value| {
            name.as_str().is_some_and(|name| {
                self.tools.local(name).is_some() || (self.structured && name == STRUCTURED)
            })
        };
        let declared = offered.iter().filter(|name| *name != STRUCTURED).count();
        offered.iter().all(known)
            && declared == self.tools.len()
            && init["apiKeySource"]
                .as_str()
                .is_none_or(|key| key == "none")
    }

    fn stream(&mut self, raw: &str) -> Result<Vec<Piece>, Halt> {
        #[derive(Deserialize)]
        struct Event {
            #[serde(rename = "type")]
            kind: String,
            message: Option<Value>,
        }
        let event: Event = serde_json::from_str(raw).map_err(|_| Halt::from(malformed()))?;
        if event.kind == "message_start" {
            // A request the client made without every recorded result is not
            // the conversation in the journal.
            if self.state != State::Busy || !self.results.is_empty() || self.decoder.is_some() {
                return Err(Halt::Stale);
            }
            let actual = event.message.as_ref().and_then(|m| m["model"].as_str());
            // Aliases such as `opus` resolve to a full name. A full name may
            // only gain a date.
            let asked = self.model.strip_suffix(LONG).unwrap_or(&self.model);
            if asked.starts_with("claude-") && actual.is_some_and(|name| !name.starts_with(asked)) {
                return Err(ModelError::Fatal("RIYA received a different model".into()).into());
            }
            self.decoder = Some(Anthropic::new(self.model.clone()));
        }
        let decoder = self
            .decoder
            .as_mut()
            .ok_or_else(|| Halt::from(malformed()))?;
        let mut pieces = decoder.event(raw)?;
        self.thinking_tokens = decoder.thinking_tokens;
        if self.structured {
            shape(&mut pieces);
        }
        let mut calls = Vec::new();
        let mut unknown = false;
        for piece in &mut pieces {
            if let Piece::Block(Block::Call { id, tool, .. }) = piece {
                match self.tools.local(tool) {
                    Some(name) => *tool = name.to_owned(),
                    // The client answers this call itself. Psyche refuses the
                    // unknown tool in the next, separate request.
                    None => unknown = true,
                }
                calls.push(id.clone());
            }
        }
        let Some(Piece::End(stop)) = pieces.last() else {
            return Ok(pieces);
        };
        let stop = stop.clone();
        self.decoder = None;
        self.answered = Instant::now();
        self.known.push(said(&pieces)?);
        self.state = match stop {
            Stop::Calls if !unknown => State::Calls(calls),
            Stop::Done => {
                // The limit report comes before the client settles.
                self.answer = pieces;
                return Ok(vec![]);
            }
            _ => State::Spent,
        };
        Ok(pieces)
    }

    /// The client finished a request.
    fn settle(&mut self, result: &Value) -> Result<Vec<Piece>, Halt> {
        if !self.answer.is_empty() {
            self.state = if result["is_error"] == true || self.structured {
                State::Spent
            } else {
                State::Idle
            };
            return Ok(std::mem::take(&mut self.answer));
        }
        if self.state != State::Busy {
            return Err(Halt::Stale);
        }
        Err(self.failure(result))
    }

    /// Reuse the HTTP classification. Provider text never leaves this function.
    fn failure(&self, result: &Value) -> Halt {
        if result["terminal_reason"] == "prompt_too_long" {
            return ModelError::TooLong.into();
        }
        let status = result["api_error_status"].as_u64().unwrap_or(500);
        let text = result["result"].as_str().unwrap_or_default();
        if self.slot.limited(&self.model).is_some() {
            return Halt::Exhausted;
        }
        if result["api_error"] == "usage_limit_reached" {
            self.slot.refused(&self.model);
            return Halt::Exhausted;
        }
        if text.to_ascii_lowercase().contains("extra usage") {
            return fatal(EXTRA_USAGE).into();
        }
        let status = u16::try_from(status).unwrap_or(500);
        if matches!(status, 401 | 403) {
            self.slot.report(Report::AuthError);
            return Halt::SignedOut;
        }
        let kind = result["api_error_type"].as_str().unwrap_or_default();
        classify(
            status,
            &json!({"error":{"type":kind, "message":text}}),
            None,
        )
        .into()
    }
}

/// Turn the client's answer tool back into the answer text that a schema
/// request returns elsewhere.
fn shape(pieces: &mut Vec<Piece>) {
    let answer = pieces.iter().find_map(|piece| match piece {
        Piece::Block(Block::Call { tool, args, .. }) if tool == STRUCTURED => Some(args.0.clone()),
        _ => None,
    });
    pieces.retain(|piece| match piece {
        // Prose before the answer tool would corrupt the shaped answer.
        Piece::Text(_) => false,
        Piece::Block(Block::Text(_) | Block::Call { .. }) => answer.is_none(),
        _ => true,
    });
    if let Some(answer) = answer {
        let end = pieces.iter().position(|p| matches!(p, Piece::End(_)));
        pieces.truncate(end.unwrap_or(pieces.len()));
        pieces.extend([
            Piece::Text(answer.clone()),
            Piece::Block(Block::Text(answer)),
            Piece::End(Stop::Done),
        ]);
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
        match (&self.state, new) {
            (State::Idle, new) => {
                !new.is_empty() && new.iter().all(|m| m.role == Role::User && !m.answers_tools)
            }
            // Anything beyond the results has no exact place in an open turn.
            (State::Calls(calls), [message]) => message.results.as_ref().is_some_and(|results| {
                results.len() == calls.len()
                    && calls.iter().all(|id| results.iter().any(|r| r.id == *id))
                    && results.iter().map(|r| r.text.len()).sum::<usize>() <= mcp::MAX_RESULTS
            }),
            _ => false,
        }
    }

    fn resume<'a>(&'a mut self, turn: &'a Turn) -> BoxFuture<'a, Result<(), Halt>> {
        Box::pin(async move {
            while !self.reported
                && let Some(left) = REPORT.checked_sub(self.answered.elapsed())
            {
                match tokio::time::timeout(left, self.step()).await {
                    Ok(step) => drop(step?),
                    Err(_) => break,
                }
            }
            if self.slot.limited(&self.model).is_some() {
                return Err(Halt::Exhausted);
            }
            let new = &turn.messages[self.known.len()..];
            self.reported = false;
            if let State::Calls(_) = self.state {
                let results = new.iter().filter_map(|m| m.results.as_ref()).flatten();
                self.results = results.map(|r| (r.id.clone(), mcp::result(r))).collect();
                self.release();
            } else {
                let blocks: Vec<_> = new.iter().flat_map(|m| m.blocks.iter().copied()).collect();
                self.process.send(user(&blocks)?);
            }
            self.known.extend(new.iter().map(|message| message.mark));
            self.state = State::Busy;
            Ok(())
        })
    }

    fn next(&mut self) -> BoxFuture<'_, Result<Vec<Piece>, Halt>> {
        Box::pin(async {
            if self.answer.is_empty() {
                let pieces = self.step().await?;
                if !pieces.is_empty() && self.process.scratch.path().join("history.jsonl").exists()
                {
                    // The client has read the conversation. Do not keep a copy.
                    let _ = std::fs::remove_file(self.process.scratch.path().join("history.jsonl"));
                }
                return Ok(pieces);
            }
            match tokio::time::timeout(SETTLE, self.step()).await {
                Ok(Ok(pieces)) => Ok(pieces),
                // The answer is complete even if the client then failed.
                Ok(Err(_)) | Err(_) => {
                    self.state = State::Spent;
                    Ok(std::mem::take(&mut self.answer))
                }
            }
        })
    }

    fn thought(&self) -> Thought {
        Thought {
            tokens: self.thinking_tokens,
            seen: false,
        }
    }

    fn ready(&self) -> bool {
        matches!(self.state, State::Idle | State::Calls(_))
            && self.slot.limited(&self.model).is_none()
    }
}
