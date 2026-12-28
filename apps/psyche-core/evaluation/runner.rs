// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use crate::{cases::Card, memory::Memory, records::Actions};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Instant,
};

pub enum Backend {
    Fixture,
    Live,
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

#[derive(Deserialize)]
struct Completion {
    model: Option<String>,
    content: String,
    tokens: Option<u64>,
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
        let adapter: Option<&Path> = match self {
            Self::Fixture => {
                let (findings, reply) = fixture(input);
                return Some((findings, Some(reply)));
            }
            Self::Live => None,
            Self::Runtimes { pi, icarus } => Some(if candidate { icarus } else { pi }),
        };
        let findings: Vec<Finding> = invoke(adapter, "deduce", DEDUCE, json!(input), calls)?;
        let reply = invoke(
            adapter,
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

// Both runtime adapters see exactly the same tasks and inference limits. A
// process receives only the request on stdin, never the oracle or arm label.
pub(crate) fn invoke<T: DeserializeOwned>(
    adapter: Option<&Path>,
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
    let mut request = json!({"system": system, "user": user});
    if adapter.is_some() || pinned(stage) {
        request["settings"] = settings();
        if stage == "store" {
            request["settings"]["max_tokens"] = json!(32_768);
        }
    }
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
        let mut command = match adapter {
            Some(path) => Command::new(path),
            None => {
                let mut python = Command::new("python3");
                python.arg(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/evaluation/experiential.py"
                ));
                if pinned(stage) {
                    python
                        .arg(format!("--{stage}"))
                        .env_remove("EXPERIENTIAL_API_KEY");
                }
                python
            }
        };
        let output = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .and_then(|mut child| {
                let sent = child
                    .stdin
                    .take()
                    .unwrap()
                    .write_all(request.to_string().as_bytes());
                let output = child.wait_with_output()?;
                sent.map(|_| output)
            });
        let Ok(output) = output else { break None };
        // Only a failed transport is sent again. No answer was seen, so a
        // retry cannot select a better one. The receipt records each one.
        let allowed = if pinned(stage) { 3 } else { 1 };
        if output.status.code() == Some(75) && call.retries < allowed {
            call.retries += 1;
            if pinned(stage) {
                std::thread::sleep(std::time::Duration::from_secs(2 << call.retries));
            }
            continue;
        }
        if !output.status.success() {
            call.status = match output.status.code() {
                Some(3) => "configuration",
                Some(75) => "transient",
                _ => "adapter_failed",
            };
            break None;
        }
        call.status = "unparseable";
        let Ok(response) = serde_json::from_slice::<Completion>(&output.stdout) else {
            break None;
        };
        // A transient failure has no receipt. The successful retry alone
        // cannot tell us the total cost of this stage.
        if call.retries == 0 || pinned(stage) {
            call.tokens = response.tokens;
        }
        call.model = response.model;
        let Some(answer) = decode(stage, &response.content) else {
            break None;
        };
        call.status = "ok";
        break Some(answer);
    };
    call.elapsed_ms = Some(start.elapsed().as_millis());
    calls.push(call);
    result
}

pub(crate) fn decode<T: DeserializeOwned>(stage: &str, content: &str) -> Option<T> {
    let content = content.trim();
    let text = content
        .strip_prefix("```json")
        .and_then(|s| s.strip_suffix("```"))
        .unwrap_or(content)
        .trim();
    // Serde accepts positional arrays for structs. An abstention needs named fields.
    if pinned(stage) && !text.starts_with('{') {
        return None;
    }
    serde_json::from_str(text).ok()
}

pub fn settings() -> Value {
    json!({"provider": "experiential", "model": "deepseek-flash-latest", "reasoning_effort": "high", "max_tokens": 2048})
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
