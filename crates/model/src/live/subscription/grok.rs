// SPDX-License-Identifier: AGPL-3.0-only
//! Grok through the official `grok` command line client.
//!
//! One headless run answers one recorded request and ends. The client keeps the
//! session in its private folder, so the next run resumes it and is told only
//! what is new. The client's own tools are off, and it only sees the
//! conversation as text. A call the model wants comes back as structured output,
//! so Psyche checks and runs it. The client's agent mode, which runs tools
//! itself, is only asked for account usage here.
mod acp;
pub(in crate::live) mod direct;
pub(super) mod oauth;

use super::{
    CLIENT, EXTRA_USAGE, Harness, Provider, Resident, SETTLE, UNMANAGED, clock,
    document::{self, Said},
    fatal,
    process::{self, Process},
    slots::{Halt, Report, Slot},
    turn::{Mark, Role, Turn, said},
};
use crate::live::{
    MAX_CALLS, Thought,
    failure::{self, later, malformed},
    validate_arguments,
};
use psys_outlets::BoxFuture;
use psys_types::{Block, Json, ModelError, Piece, Stop, Usage};
use serde::Serialize;
use serde_json::{Value, json, value::RawValue};
use std::{
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
    time::Duration,
};

const FOLDERS: &[&str] = &[
    "~/.grok/bin",
    "~/.local/bin",
    "~/.npm-global/bin",
    "/opt/homebrew/bin",
    "/usr/local/bin",
];

/// An interrupted client may be saving a renewed sign-in.
const GRACE: Duration = Duration::from_secs(3);

/// The client's private settings folder for one run. The person's own
/// configuration could name an API key, hooks, plugins or MCP servers.
const CONFIG: &str = "[cli]
auto_update = false
session_registry = false
[features]
telemetry = false
feedback = false
campaigns = false
turn_summary = false
title_refresh = false
session_recap = false
remote_fetch = false
[session]
auto_compact_threshold_percent = 100
[managed_mcps]
enabled = false
[models]
max_retries = 0
";

const SETTINGS: &[(&str, &str)] = &[
    // The official switch that refuses every API key, wherever it is set.
    ("GROK_DISABLE_API_KEY_AUTH", "1"),
    ("GROK_DISABLE_AUTOUPDATER", "1"),
    ("GROK_MEMORY", "0"),
    ("GROK_WORKFLOWS", "0"),
];

/// An empty or unknown `--tools` list means every tool. Keep one harmless tool
/// and then remove it. The stream names what is left, which must be nothing.
const BARE: [&str; 13] = [
    "--tools",
    "todo_write",
    "--disallowed-tools",
    "todo_write,search_tool,use_tool,Agent",
    "--max-turns",
    "1",
    "--no-subagents",
    "--no-plan",
    "--disable-web-search",
    "--permission-mode",
    "dontAsk",
    "--output-format",
    "streaming-json",
];

const SYSTEM: &str = "You answer inside another program. The user message is a JSON document. Follow its instructions field as your system prompt and write the next assistant turn of its conversation field. Reply with the turn itself, never with the document. A later document that only has a conversation field goes on with this conversation: the instructions, tools and earlier turns still hold, and it contains what was added. If you asked for calls, it starts with your turn again, now with the ids that the results name.";
const USE_TOOLS: &str = "To use tools, list the calls in calls. Give arguments as a JSON object encoded in a string, following the tool's schema. The program runs them and returns results in a later turn. Leave calls empty to give a final answer.";

pub(super) struct Grok;

fn folder(directory: Option<&Path>) -> Option<PathBuf> {
    match directory {
        Some(directory) => Some(directory.to_owned()),
        None => process::home().map(|home| home.join(".grok")),
    }
}

/// A client that uses this sign-in and nothing else from its folder. The
/// client itself opens and renews the sign-in. Psyche only names the file.
fn command(program: &Path, slot: &Slot, scratch: &Path) -> Result<Command, Halt> {
    let sign_in = folder(slot.directory.as_deref()).map(|folder| folder.join("auth.json"));
    let Some(sign_in) = sign_in.filter(|file| file.is_file()) else {
        slot.report(Report::AuthError);
        return Err(Halt::SignedOut);
    };
    let home = scratch.join("home");
    let mut command = process::command(program);
    command.env("HOME", &home).env("GROK_HOME", &home);
    for name in [
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_CACHE_HOME",
        "XDG_STATE_HOME",
    ] {
        command.env_remove(name);
    }
    command.env("GROK_AUTH_PATH", sign_in);
    command.envs(SETTINGS.iter().copied());
    Ok(command)
}

fn scratch() -> Result<tempfile::TempDir, Halt> {
    let make = || {
        let mut folder = tempfile::Builder::new();
        folder.prefix("psyche-grok-");
        // The default follows the umask, which can let other users read it.
        #[cfg(unix)]
        folder.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700));
        let scratch = folder.tempdir()?;
        for name in ["home", "work"] {
            std::fs::create_dir(scratch.path().join(name))?;
        }
        Ok(scratch)
    };
    make().map_err(|_: std::io::Error| later().into())
}

fn configure(scratch: &Path, max_output: Option<u32>) -> Result<(), Halt> {
    let mut text = CONFIG.to_owned();
    if let Some(tokens) = max_output {
        text += &format!("max_completion_tokens = {tokens}\n");
    }
    std::fs::write(scratch.join("home/config.toml"), text).map_err(|_| later().into())
}

impl Harness for Grok {
    fn program(&self, chosen: Option<&Path>) -> Result<PathBuf, ModelError> {
        match chosen {
            Some(path) => process::chosen(path),
            None => process::find(Provider::Grok.name(), FOLDERS),
        }
        .ok_or_else(|| fatal(CLIENT))
    }

    fn login(&self, program: &Path, directory: Option<&Path>) -> Command {
        let mut command = process::command(program);
        if let Some(directory) = directory {
            command.env("GROK_HOME", directory);
        }
        command.env("GROK_DISABLE_API_KEY_AUTH", "1");
        command.args(["login", "--device-auth"]);
        command
    }

    fn logout(&self, program: &Path, directory: Option<&Path>) -> Option<Command> {
        let mut command = process::command(program);
        if let Some(directory) = directory {
            command.env("GROK_HOME", directory);
        }
        command.arg("logout");
        Some(command)
    }

    fn measure<'a>(&'a self, program: &'a Path, slot: &'a Arc<Slot>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let _ = acp::measure(program, slot).await;
        })
    }

    fn open<'a>(
        &'a self,
        program: &'a Path,
        slot: &'a Arc<Slot>,
        turn: &'a Turn,
    ) -> BoxFuture<'a, Result<Box<dyn Resident>, Halt>> {
        Box::pin(async move {
            let request = Prepared::new(turn)?;
            admit(program, slot, &turn.model).await?;
            let run = Run::start(program, slot, request, turn)?;
            Ok(Box::new(run) as Box<dyn Resident>)
        })
    }
}

/// Only an owner's cutoff needs the use before a request. An unknown use stops
/// nothing.
async fn admit(program: &Path, slot: &Slot, model: &str) -> Result<(), Halt> {
    if slot.guarded()
        && let Err(Halt::SignedOut) = acp::measure(program, slot).await
    {
        return Err(Halt::SignedOut);
    }
    if slot.limited(model).is_some() {
        return Err(Halt::Exhausted);
    }
    Ok(())
}

/// The client takes only a UUID as the name of a new session.
fn session_name() -> Result<String, Halt> {
    let name = oauth::random_name()?;
    let parts = [
        &name[..8],
        &name[8..12],
        &name[13..16],
        &name[17..20],
        &name[20..],
    ];
    let [a, b, c, d, e] = parts;
    Ok(format!("{a}-{b}-4{c}-8{d}-{e}"))
}

/// How the answer comes back.
enum Form {
    Text,
    /// The whole answer follows the caller's schema.
    Shaped {
        nullable: bool,
    },
    /// An envelope of calls and an answer, which may follow a schema itself.
    Calls {
        tools: Vec<String>,
        shaped: bool,
        /// Whether that schema accepts null.
        nullable: bool,
    },
}

struct Prepared {
    asks: Asks,
    max_output: u32,
    form: Form,
    /// The client's own content blocks.
    prompt: String,
}

/// What every run of one session is asked with.
struct Asks {
    model: String,
    effort: Option<String>,
    schema: Option<String>,
}

/// The client's own content blocks for one document and its images.
fn blocks(document: &impl Serialize, images: Vec<Value>) -> Result<String, Halt> {
    let text = serde_json::to_string(document).map_err(|_| Halt::from(failure::invalid_wire()))?;
    let mut prompt = vec![json!({"type":"text", "text":text})];
    prompt.extend(images);
    Ok(Value::Array(prompt).to_string())
}

/// The conversation as data. JSON escaping keeps a message from posing as
/// another turn.
#[derive(Serialize)]
struct Document<'a> {
    instructions: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_use: Option<&'a str>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tools: Vec<Offered<'a>>,
    conversation: Vec<Said>,
}

/// What a resumed session has not heard yet.
#[derive(Serialize)]
struct Added {
    conversation: Vec<Said>,
}

#[derive(Serialize)]
struct Offered<'a> {
    name: &'a str,
    description: &'a str,
    schema: &'a RawValue,
}

impl Prepared {
    fn new(turn: &Turn) -> Result<Self, Halt> {
        let refused = |why: &str| Halt::from(ModelError::Refused(why.into()));
        if turn.model.is_empty()
            || turn.model.starts_with('-')
            || turn.model.contains(char::is_control)
        {
            return Err(refused("Unknown model"));
        }
        let level = turn.level();
        let level = level.map_err(|()| refused(failure::GROK_LEVELS))?;
        let (conversation, images) = document::conversation(&turn.messages)?;
        let offered: Vec<_> = turn.tools.iter().map(|tool| tool.name.clone()).collect();
        let document = Document {
            instructions: &turn.system,
            tool_use: (!offered.is_empty()).then_some(USE_TOOLS),
            tools: turn
                .tools
                .iter()
                .map(|tool| Offered {
                    name: &tool.name,
                    description: &tool.description,
                    schema: tool.input_schema,
                })
                .collect(),
            conversation,
        };
        let prompt = blocks(&document, images)?;
        let (form, schema) = match (&turn.schema, offered.is_empty()) {
            (None, true) => (Form::Text, None),
            (Some(shape), true) => {
                let nullable = nullable(shape);
                (Form::Shaped { nullable }, Some(shape.clone()))
            }
            (shape, false) => {
                let schema = envelope(shape.as_deref())?;
                let form = Form::Calls {
                    tools: offered,
                    shaped: shape.is_some(),
                    nullable: shape.as_deref().is_some_and(nullable),
                };
                (form, Some(schema))
            }
        };
        Ok(Self {
            asks: Asks {
                model: turn.model.clone(),
                effort: level.map(Into::into),
                schema,
            },
            max_output: turn.max_output,
            form,
            prompt,
        })
    }
}

/// Whether the caller's own schema accepts null as an answer.
fn nullable(schema: &str) -> bool {
    fn allows(schema: &Value) -> bool {
        let Value::Object(rules) = schema else {
            return schema != &Value::Bool(false);
        };
        let list = |rule: &Value| rule.as_array().cloned().unwrap_or_default();
        rules.iter().all(|(name, rule)| match name.as_str() {
            "type" => rule == "null" || list(rule).iter().any(|kind| kind == "null"),
            "const" => rule.is_null(),
            "enum" => list(rule).iter().any(Value::is_null),
            "anyOf" | "oneOf" => list(rule).iter().any(allows),
            "allOf" => list(rule).iter().all(allows),
            // Following a reference is not worth it. The answer is asked again.
            "$ref" => false,
            _ => true,
        })
    }
    serde_json::from_str(schema).is_ok_and(|schema| allows(&schema))
}

fn envelope(shape: Option<&str>) -> Result<String, Halt> {
    let answer = match shape {
        None => r#"{"type":"string"}"#.to_owned(),
        // References are relative to the root, which the envelope moves.
        Some(shape) if shape.contains("\"$ref\"") => {
            return Err(
                fatal("The Grok client cannot combine tools with a schema that uses $ref").into(),
            );
        }
        Some(shape) => format!(r#"{{"anyOf":[{shape},{{"type":"null"}}]}}"#),
    };
    Ok(format!(
        r#"{{"type":"object","properties":{{"answer":{answer},"calls":{{"type":"array","items":{{"type":"object","properties":{{"name":{{"type":"string"}},"arguments":{{"type":"string"}}}},"required":["name","arguments"],"additionalProperties":false}}}}}},"required":["answer","calls"],"additionalProperties":false}}"#
    ))
}

/// Where a session stands between its runs.
#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Busy,
    /// It waits for the next message or, if it `asked`, for its results.
    Answered {
        asked: bool,
    },
    /// Its last answer cannot be continued.
    Spent,
}

struct Run {
    process: Process,
    program: PathBuf,
    slot: Arc<Slot>,
    asks: Asks,
    /// The client's name of the session.
    session: String,
    /// What the session has heard and said, to compare with a later request.
    head: Mark,
    known: Vec<Mark>,
    state: State,
    form: Form,
    /// Whether the client reported that it has no tools.
    bare: bool,
    text: String,
    thought: Thought,
}

/// Start the client once, in the private folder of its session.
fn launch(
    program: &Path,
    slot: &Slot,
    scratch: Arc<tempfile::TempDir>,
    asks: &Asks,
    session: [&str; 2],
    prompt: &str,
) -> Result<Process, Halt> {
    let folder = scratch.path();
    let mut command = command(program, slot, folder)?;
    // Other users can read arguments, so the conversation goes in a file.
    let file = folder.join("prompt.json");
    std::fs::write(&file, prompt).map_err(|_| Halt::from(later()))?;
    command.arg("--prompt-file").arg(file);
    command.args(session);
    command.arg("--verbatim").args(BARE);
    command.args(["--system-prompt-override", SYSTEM]);
    command.args(["--model", &asks.model]);
    command.arg("--cwd").arg(folder.join("work"));
    if let Some(effort) = &asks.effort {
        command.args(["--effort", effort]);
    }
    if let Some(schema) = &asks.schema {
        command.args(["--json-schema", schema]);
    }
    let process =
        Process::spawn(command, scratch, |_| {}).map_err(|_| Halt::from(fatal(CLIENT)))?;
    Ok(process.with_grace(GRACE))
}

impl Run {
    fn start(
        program: &Path,
        slot: &Arc<Slot>,
        request: Prepared,
        turn: &Turn,
    ) -> Result<Self, Halt> {
        let scratch = Arc::new(scratch()?);
        configure(scratch.path(), Some(request.max_output))?;
        let session = session_name()?;
        let process = launch(
            program,
            slot,
            scratch,
            &request.asks,
            ["--session-id", &session],
            &request.prompt,
        )?;
        Ok(Self {
            process,
            program: program.to_owned(),
            slot: slot.clone(),
            asks: request.asks,
            session,
            head: turn.head,
            known: turn.messages.iter().map(|message| message.mark).collect(),
            state: State::Busy,
            form: request.form,
            bare: false,
            text: String::new(),
            thought: Thought::default(),
        })
    }

    /// Ask the same session again with what it has not heard.
    async fn go_on(&mut self, turn: &Turn<'_>) -> Result<(), Halt> {
        let asked = self.state == State::Answered { asked: true };
        self.state = State::Spent;
        // The client saves the session before it ends.
        tokio::time::timeout(SETTLE, self.process.ended())
            .await
            .map_err(|_| Halt::Stale)?;
        admit(&self.program, &self.slot, &self.asks.model).await?;
        // The session holds its calls without the ids that Psyche gave them.
        let from = self.known.len() - usize::from(asked);
        let (conversation, images) = document::conversation(&turn.messages[from..])?;
        let prompt = blocks(&Added { conversation }, images)?;
        self.process = launch(
            &self.program,
            &self.slot,
            self.process.scratch.clone(),
            &self.asks,
            ["--resume", &self.session],
            &prompt,
        )?;
        let new = &turn.messages[self.known.len()..];
        self.known.extend(new.iter().map(|message| message.mark));
        self.state = State::Busy;
        self.bare = false;
        self.text.clear();
        self.thought = Thought::default();
        Ok(())
    }

    async fn step(&mut self) -> Result<Vec<Piece>, Halt> {
        let line = self.process.line().await.ok_or_else(later)?;
        let event: Value = serde_json::from_str(&line).map_err(|_| malformed())?;
        match event["type"].as_str().unwrap_or_default() {
            "available_commands" => {
                self.bare = event["tools"].as_array().is_some_and(Vec::is_empty);
                if !self.bare {
                    return Err(fatal(UNMANAGED).into());
                }
                // The client has read the prompt and keeps the session itself.
                let _ = std::fs::remove_file(self.process.folder().join("prompt.json"));
            }
            "tool_call" | "tool_call_update" => return Err(fatal(UNMANAGED).into()),
            "text" => {
                // Without the report, a tool could already have run.
                if !self.bare {
                    return Err(fatal(UNMANAGED).into());
                }
                let text = event["data"].as_str().ok_or_else(malformed)?;
                self.text.push_str(text);
                if matches!(self.form, Form::Text) && !text.is_empty() {
                    return Ok(vec![Piece::Text(text.into())]);
                }
            }
            // Never shown or recorded, but a probe has to know about it.
            "thought" => {
                self.thought.seen |= event["data"].as_str().is_none_or(|text| !text.is_empty());
            }
            "error" => {
                let message = event["message"].as_str().unwrap_or_default();
                return Err(self.failure(message).await);
            }
            "end" => return self.finish(&event),
            // The client would shorten the conversation by itself.
            kind if kind.starts_with("auto_compact") => return Err(ModelError::TooLong.into()),
            "max_turns_reached" => return Err(malformed().into()),
            _ => {}
        }
        Ok(vec![])
    }

    /// The client passes the server's reply on as text, sometimes with JSON.
    /// None of it leaves this function.
    async fn failure(&self, message: &str) -> Halt {
        let reply = message
            .find('{')
            .and_then(|at| {
                serde_json::Deserializer::from_str(&message[at..])
                    .into_iter()
                    .next()
            })
            .and_then(Result::ok)
            .unwrap_or(Value::Null);
        let status = reply["http_status"].as_u64();
        let status = status.and_then(|s| u16::try_from(s).ok()).unwrap_or(500);
        let text = reply["message"].as_str().unwrap_or(message);
        let (error, trouble) = classify(status, &json!({"error":text}), None);
        let Some(trouble) = trouble else {
            return error.into();
        };
        // The refusal names no reset, so the account's own use has to tell.
        if trouble == (Trouble::Limit { after_ms: None }) {
            let _ = acp::measure(&self.program, &self.slot).await;
        }
        trouble.stop(&self.slot)
    }

    fn finish(&mut self, end: &Value) -> Result<Vec<Piece>, Halt> {
        if let Some(models) = end["modelUsage"].as_object()
            && !models.is_empty()
            && !models.keys().any(|name| same_model(&self.asks.model, name))
        {
            return Err(fatal("Rhea received a different model").into());
        }
        let counts = &end["usage"];
        self.thought.tokens = counts["reasoning_tokens"].as_u64();
        let usage = Piece::Usage(Usage {
            route: None,
            input: counts["input_tokens"].as_u64(),
            cache_read: counts["cache_read_input_tokens"].as_u64(),
            cache_write: counts["cache_creation_input_tokens"].as_u64(),
            output: counts["output_tokens"].as_u64(),
            model: Some(self.asks.model.clone()),
            account: None,
            failure: None,
        });
        let stop = match end["stopReason"].as_str() {
            Some("end_turn") => Stop::Done,
            Some("max_tokens") => Stop::CutOff,
            Some("refusal") => Stop::Refused,
            Some("cancelled") => return Err(later().into()),
            _ => return Err(malformed().into()),
        };
        if stop != Stop::Done {
            self.state = State::Spent;
            return Ok(vec![usage, Piece::End(stop)]);
        }
        if !self.bare {
            return Err(fatal(UNMANAGED).into());
        }
        let structured = &end["structuredOutput"];
        let mut pieces = Vec::new();
        let mut answer = |text: String, seen: bool| {
            if !text.is_empty() {
                if !seen {
                    pieces.push(Piece::Text(text.clone()));
                }
                pieces.push(Piece::Block(Block::Text(text)));
            }
        };
        let mut calls = Vec::new();
        match &self.form {
            Form::Text => answer(std::mem::take(&mut self.text), true),
            Form::Shaped { nullable } => {
                let given = end.get("structuredOutput");
                if !given.is_some_and(|value| *nullable || !value.is_null()) {
                    return Err(malformed().into());
                }
                answer(structured.to_string(), false);
            }
            Form::Calls {
                tools,
                shaped,
                nullable,
            } => {
                calls = read_calls(&structured["calls"], tools)?;
                let given = structured.get("answer").ok_or_else(malformed)?;
                match given {
                    // The envelope always allows null, for an answer that only calls.
                    Value::Null if *shaped && !calls.is_empty() => {}
                    Value::Null if *nullable => answer("null".into(), false),
                    Value::String(text) if !shaped => answer(text.clone(), false),
                    // An answer beside calls is only a draft.
                    shape if *shaped && !shape.is_null() => {
                        if calls.is_empty() {
                            answer(shape.to_string(), false);
                        }
                    }
                    _ => return Err(malformed().into()),
                }
            }
        }
        let stop = if calls.is_empty() {
            Stop::Done
        } else {
            Stop::Calls
        };
        pieces.extend(calls);
        self.known.push(said(&pieces)?);
        self.state = State::Answered {
            asked: stop == Stop::Calls,
        };
        pieces.extend([usage, Piece::End(stop)]);
        Ok(pieces)
    }
}

/// Check the whole batch before releasing any call.
fn read_calls(calls: &Value, tools: &[String]) -> Result<Vec<Piece>, ModelError> {
    let calls = calls.as_array().ok_or_else(malformed)?;
    if calls.len() > MAX_CALLS {
        return Err(later());
    }
    let batch = oauth::random_name()?;
    let read = |(i, call): (usize, &Value)| {
        let name = call["name"].as_str().ok_or_else(malformed)?;
        let arguments = call["arguments"].as_str().ok_or_else(malformed)?;
        validate_arguments(arguments)?;
        if !tools.iter().any(|tool| tool == name) {
            return Err(malformed());
        }
        Ok(Piece::Block(Block::Call {
            id: format!("grok_{batch}_{i}"),
            item_id: None,
            tool: name.into(),
            args: Json(arguments.into()),
        }))
    };
    calls.iter().enumerate().map(read).collect()
}

impl Resident for Run {
    fn slot(&self) -> &Arc<Slot> {
        &self.slot
    }

    /// The client process has ended, but its session goes on from here.
    fn continues(&self, turn: &Turn) -> bool {
        let Some((known, new)) = turn.messages.split_at_checked(self.known.len()) else {
            return false;
        };
        matches!(self.state, State::Answered { .. })
            && turn.head == self.head
            && known.iter().map(|m| &m.mark).eq(&self.known)
            && !new.is_empty()
            && new.iter().all(|message| message.role == Role::User)
    }

    fn resume<'a>(&'a mut self, turn: &'a Turn) -> BoxFuture<'a, Result<(), Halt>> {
        Box::pin(self.go_on(turn))
    }

    fn next(&mut self) -> BoxFuture<'_, Result<Vec<Piece>, Halt>> {
        Box::pin(self.step())
    }

    fn thought(&self) -> Thought {
        self.thought
    }

    fn ready(&self) -> bool {
        matches!(self.state, State::Answered { .. })
            && self.slot.limited(&self.asks.model).is_none()
    }
}

/// Why this account cannot answer. Neither reason ever leads to an API key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::live) enum Trouble {
    /// The sign-in is missing, expired, revoked or not entitled to Grok.
    SignIn,
    /// Included usage is spent.
    Limit { after_ms: Option<u64> },
}

impl Trouble {
    /// Tell the account's slot, so that another account can answer.
    pub fn stop(self, slot: &Slot) -> Halt {
        match self {
            Self::SignIn => {
                slot.report(Report::AuthError);
                Halt::SignedOut
            }
            Self::Limit { after_ms } => {
                let reset_at = match after_ms {
                    Some(wait) => Some(clock::now().saturating_add(wait)),
                    None => slot.renewal(),
                };
                slot.report(Report::RateLimit {
                    family: None,
                    reset_at,
                });
                Halt::Exhausted
            }
        }
    }
}

/// xAI reports `{code, error: "text"}` as well as a nested error object.
/// The original text never leaves this function.
pub(in crate::live) fn classify(
    status: u16,
    body: &Value,
    retry: Option<&str>,
) -> (ModelError, Option<Trouble>) {
    let error = body.pointer("/response/error").unwrap_or(&body["error"]);
    let first = |values: [&Value; 3]| {
        let text = values.into_iter().find_map(Value::as_str);
        text.unwrap_or_default().to_owned()
    };
    let code = first([&error["code"], &body["code"], &Value::Null]);
    let message = first([error, &error["message"], &body["message"]]);
    let text = format!("{code} {message}").to_ascii_lowercase();
    let has = |phrases: &[&str]| phrases.iter().any(|phrase| text.contains(phrase));
    let spent = status == 402
        || has(&[
            "spending-limit",
            "free-usage-exhausted",
            "run out of credits",
            "insufficient_quota",
            "usage limit",
        ]);
    let signed_out = matches!(status, 401 | 403)
        || has(&["not signed in", "unauthorized (401)", "invalid_grant"]);
    if spent {
        let limit = Trouble::Limit { after_ms: None };
        return (fatal(EXTRA_USAGE), Some(limit));
    }
    if signed_out {
        return (fatal(super::SIGN_IN), Some(Trouble::SignIn));
    }
    let body = json!({"error":{"code":code, "message":message, "type":error["type"]}});
    let error = failure::classify(status, &body, retry);
    // A short throttle without a wait is retried here. One with a wait moves on.
    let trouble = match error {
        ModelError::Later {
            after_ms: Some(wait),
        } if status == 429 => Some(Trouble::Limit {
            after_ms: Some(wait),
        }),
        _ => None,
    };
    (error, trouble)
}

/// Grok answers an alias such as `grok-4` with a dated name such as `grok-4-0709`.
/// Another ending, as in `grok-4-fast`, names another model.
pub(in crate::live) fn same_model(requested: &str, answered: &str) -> bool {
    answered.strip_prefix(requested).is_some_and(|rest| {
        let dated =
            |date: &str| date.len() >= 4 && date.bytes().all(|b| b.is_ascii_digit() || b == b'-');
        rest.is_empty() || rest.strip_prefix('-').is_some_and(dated)
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_a_schema_that_allows_null_accepts_it() {
        for (schema, allowed) in [
            (r#"{"type":["string","null"]}"#, true),
            (r#"{"anyOf":[{"type":"number"},{"type":"null"}]}"#, true),
            (r#"{"enum":["a",null]}"#, true),
            (r#"{"description":"anything"}"#, true),
            (r#"{"type":"object"}"#, false),
            (r#"{"type":["string","null"],"enum":["a"]}"#, false),
            (r##"{"$ref":"#/x"}"##, false),
        ] {
            assert_eq!(super::nullable(schema), allowed, "{schema}");
        }
    }

    #[test]
    fn only_a_date_can_follow_the_name_of_the_same_model() {
        for (answered, same) in [
            ("grok-4", true),
            ("grok-4-0709", true),
            ("grok-4-2026-07-09", true),
            ("grok-4-fast", false),
            ("grok-4-fast-0709", false),
            ("grok-4-", false),
            ("grok-4.5", false),
            ("grok-3", false),
        ] {
            assert_eq!(super::same_model("grok-4", answered), same, "{answered}");
        }
    }
}
