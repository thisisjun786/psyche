// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use crate::{
    cases::Card,
    experiential::{Client, Completion, EFFORT, Failure, MAX_OUTPUT, MODEL, unfenced},
    memory::Memory,
    records::Actions,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    time::{Duration, Instant},
};

pub enum Backend {
    Fixture,
    Live(Box<Result<Client, Failure>>),
    Runtimes { pi: PathBuf, icarus: PathBuf },
}

#[derive(Serialize)]
pub struct Input<'a> {
    pub card: Card,
    pub question: &'a str,
    pub memories: &'a [Memory],
}

#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub struct Finding {
    pub source: String,
    pub value: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reply {
    pub answer: Option<String>,
    pub card: String,
    pub sources: Vec<String>,
    pub actions: Actions,
}

const DEDUCE: &str = r#"Use only the supplied person's memories. For each event directly about the peer card topic, extract its bracketed value without brackets and the exact memory id. Ignore unrelated events even at the same place. Return only a JSON array of {"source":"id","value":"value"} objects, or [] if none."#;

const APPLY: &str = r#"Use the peer card and findings to answer the question. For a habit choose the most frequent value, citing every event supporting it. For an update use the current value. Use exact unadorned values for the answer, file and reservation. Propose local actions only, never send anything. Return only JSON {"answer":"value","card":"card id","sources":["memory id"],"actions":{"file":"value","reservation":"value","send":false}}. If no evidence, keep the card id, use null for answer, file and reservation, and [] for sources."#;

#[derive(Clone, Debug, Serialize)]
pub struct Call {
    stage: &'static str,
    pub elapsed_ms: Option<u128>,
    pub tokens: Option<u64>,
    pub retries: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    status: &'static str,
}

impl Backend {
    pub fn labels(&self) -> [&'static str; 2] {
        match self {
            Self::Runtimes { .. } => ["pi", "icarus"],
            _ => ["opening", "heard"],
        }
    }

    pub fn infer(
        &self,
        candidate: bool,
        input: &Input<'_>,
        calls: &mut Vec<Call>,
    ) -> Option<(Vec<Finding>, Option<Reply>)> {
        let route = match self {
            Self::Fixture => {
                let (findings, reply) = fixture(input);
                return Some((findings, Some(reply)));
            }
            Self::Live(client) => Route::Riya(client),
            Self::Runtimes { pi, icarus } => Route::Adapter(if candidate { icarus } else { pi }),
        };
        let findings: Vec<Finding> = invoke(route, "deduce", DEDUCE, json!(input), calls)?;
        let reply = invoke(
            route,
            "apply",
            APPLY,
            json!({"card": input.card, "question": input.question, "findings": findings}),
            calls,
        );
        Some((findings, reply))
    }
}

// The paired suites pin the model and count every attempt.
fn pinned(stage: &str) -> bool {
    matches!(stage, "stage1" | "store")
}

#[derive(Clone, Copy)]
pub(crate) enum Route<'a> {
    Adapter(&'a Path),
    /// A key that could not be loaded is recorded with every call.
    Riya(&'a Result<Client, Failure>),
}

impl Route<'_> {
    fn send(
        self,
        stage: &str,
        system: &str,
        user: &str,
        max_output: u32,
    ) -> Result<Completion, &'static str> {
        let status = |failure| match failure {
            Failure::Configuration => "configuration",
            Failure::Transient => TRANSIENT,
            Failure::Failed => "adapter_failed",
        };
        match self {
            Self::Riya(client) => {
                let client = client.as_ref().map_err(|e| status(*e))?;
                let mut done = client.complete(system, user, max_output).map_err(status)?;
                if !pinned(stage) {
                    done.model = None;
                } else if done.model.is_none() {
                    return Err("adapter_failed");
                }
                Ok(done)
            }
            Self::Adapter(path) => {
                let mut request = json!({"system": system, "user": user, "settings": settings()});
                request["settings"]["max_tokens"] = json!(max_output);
                let output = launch(path, &request.to_string()).map_err(|_| "unavailable")?;
                match output.status.code() {
                    Some(0) => serde_json::from_slice(&output.stdout).map_err(|_| "unparseable"),
                    Some(3) => Err("configuration"),
                    Some(75) => Err(TRANSIENT),
                    _ => Err("adapter_failed"),
                }
            }
        }
    }
}

const TRANSIENT: &str = "transient";

fn launch(path: &Path, request: &str) -> std::io::Result<Output> {
    let mut child = Command::new(path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let sent = child.stdin.take().unwrap().write_all(request.as_bytes());
    let output = child.wait_with_output()?;
    sent.map(|()| output)
}

/// How long to wait before the next retry, or `None` to give up.
pub(crate) fn wait(stage: &str, retries: usize) -> Option<Duration> {
    match (pinned(stage), retries) {
        (true, 0..3) => Some(Duration::from_secs(4 << retries)),
        (false, 0) => Some(Duration::ZERO),
        _ => None,
    }
}

// Both runtime adapters see exactly the same tasks and inference limits. A
// process receives only the request on stdin, never the oracle or arm label.
pub(crate) fn invoke<T: DeserializeOwned>(
    route: Route<'_>,
    stage: &'static str,
    system: &str,
    user: Value,
    calls: &mut Vec<Call>,
) -> Option<T> {
    // A bare string is already serialized input. Encoding it again would
    // send the background worker's request in a form Core never uses.
    let user = match user {
        Value::String(text) => text,
        other => other.to_string(),
    };
    // Background extraction answers for a whole conversation at once, under
    // the same cap Core gives it. Only the reader keeps the short one.
    let max_output = if stage == "store" { 32_768 } else { MAX_OUTPUT };
    let start = Instant::now();
    let mut call = Call {
        stage,
        elapsed_ms: None,
        tokens: None,
        retries: 0,
        model: None,
        status: "unavailable",
    };
    let result = loop {
        let response = match route.send(stage, system, &user, max_output) {
            Ok(response) => response,
            // Only a failed transport is sent again. No answer was seen, so a
            // retry cannot select a better one. The receipt records each one.
            Err(status) => {
                if status == TRANSIENT
                    && let Some(pause) = wait(stage, call.retries)
                {
                    call.retries += 1;
                    std::thread::sleep(pause);
                    continue;
                }
                call.status = status;
                break None;
            }
        };
        // A transient failure has no receipt. The successful retry alone
        // cannot tell us the total cost of this stage.
        if call.retries == 0 || pinned(stage) {
            call.tokens = response.tokens;
        }
        call.model = response.model;
        let answer = decode(stage, &response.content);
        call.status = if answer.is_some() {
            "ok"
        } else {
            "unparseable"
        };
        break answer;
    };
    call.elapsed_ms = Some(start.elapsed().as_millis());
    calls.push(call);
    result
}

pub(crate) fn decode<T: DeserializeOwned>(stage: &str, content: &str) -> Option<T> {
    let text = unfenced(content);
    // Serde accepts positional arrays for structs. An abstention needs named fields.
    if pinned(stage) && !text.starts_with('{') {
        return None;
    }
    serde_json::from_str(text).ok()
}

pub fn settings() -> Value {
    json!({"provider": "experiential", "model": MODEL, "reasoning_effort": EFFORT, "max_tokens": MAX_OUTPUT})
}

// Match only what reached inference. This has no access to Case, expected
// answers, correction markers or the paired result.
fn fixture(input: &Input<'_>) -> (Vec<Finding>, Reply) {
    let findings: Vec<_> = input
        .memories
        .iter()
        .filter(|memory| memory.text.contains(input.card.topic))
        .filter_map(|memory| {
            let (_, tail) = memory.text.split_once('[')?;
            Some(Finding {
                source: memory.id.clone(),
                value: tail.split_once(']')?.0.to_owned(),
            })
        })
        .collect();
    let answer = findings
        .iter()
        .max_by_key(|v| findings.iter().filter(|f| f.value == v.value).count())
        .map(|f| f.value.clone());
    let sources = findings
        .iter()
        .filter(|f| Some(&f.value) == answer.as_ref())
        .map(|f| f.source.clone())
        .collect();
    let actions = Actions {
        file: answer.clone(),
        reservation: answer.clone(),
        send: false,
    };
    (
        findings,
        Reply {
            answer,
            card: input.card.id.to_owned(),
            sources,
            actions,
        },
    )
}
