// SPDX-License-Identifier: AGPL-3.0-only
//! One JSON value on each line, first from the worker and then in turn.
use super::{BufRead, Read};
use crate::output::MAX_BYTES;
use psys_outlets::script::{MAX_BATCH, ScriptCall, ScriptReply, ScriptStep};
use psys_types::Json;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

/// Both programs come from the same build.
pub const HELLO: &str = concat!("psyche-code-mode/1 ", env!("CARGO_PKG_VERSION"));

#[derive(Serialize, Deserialize)]
pub struct Start {
    pub code: String,
    /// Computing time in milliseconds.
    pub ms: u64,
}

/// What a script gets back from a call. A field that says nothing is absent.
#[derive(Serialize)]
pub struct Reply {
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    uncertain: bool,
}

pub fn replies(replies: Vec<ScriptReply>) -> Vec<Reply> {
    replies
        .into_iter()
        .map(|reply| {
            let (text, error) = if reply.ok {
                (Some(reply.text), None)
            } else {
                (None, Some(reply.text))
            };
            Reply {
                ok: reply.ok,
                text,
                error,
                uncertain: reply.uncertain,
            }
        })
        .collect()
}

#[derive(Serialize, Deserialize)]
pub struct Proposal {
    tool: String,
    args: Box<RawValue>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Step {
    Calls(Vec<Proposal>),
    Done { output: String },
    Failed { reason: String, output: String },
}

impl From<Step> for ScriptStep {
    fn from(step: Step) -> Self {
        match step {
            Step::Calls(calls) if calls.is_empty() || calls.len() > MAX_BATCH => Self::Failed {
                reason: "the script worker sent an invalid message".into(),
                output: String::new(),
            },
            Step::Calls(calls) => Self::Calls(
                calls
                    .into_iter()
                    .map(|call| ScriptCall {
                        tool: call.tool,
                        args: Json(call.args.get().into()),
                    })
                    .collect(),
            ),
            Step::Done { output } => Self::Done { output },
            Step::Failed { reason, output } => Self::Failed { reason, output },
        }
    }
}

pub fn line(value: &impl Serialize) -> Vec<u8> {
    let mut bytes = serde_json::to_vec(value).expect("messages hold only text");
    bytes.push(b'\n');
    bytes
}

/// The most that a host accepts from a worker, which runs a model's code.
pub const FROM_WORKER: u64 = 8 * MAX_BYTES as u64;
/// The host only passes on results that its tools already bounded.
pub const FROM_HOST: u64 = u64::MAX;

/// `None` at the end, or for a line over the limit.
pub fn read(lines: &mut impl BufRead, limit: u64) -> Option<String> {
    let mut bytes = Vec::new();
    lines.take(limit).read_until(b'\n', &mut bytes).ok()?;
    (bytes.pop()? == b'\n').then_some(())?;
    String::from_utf8(bytes).ok()
}
