// SPDX-License-Identifier: AGPL-3.0-only
//! One JSON value on each line, first from the worker and then in turn.
use super::{BufRead, Read};
use crate::output::MAX_BYTES;
use psys_outlets::script::{
    Fault, MAX_BATCH, ScriptCall, ScriptReply, ScriptStep, StoreChanges, Stored,
};
use psys_types::Json;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use std::collections::BTreeMap;

/// Both programs come from the same build.
pub const HELLO: &str = concat!(
    "psyche-code-mode/3 ",
    env!("CARGO_PKG_VERSION"),
    " ",
    env!("PSYCHE_TOOLS_BUILD")
);

#[derive(Serialize, Deserialize)]
pub struct Start {
    pub code: String,
    /// Computing time in milliseconds.
    pub ms: u64,
    pub stored: Stored,
}

/// What a script gets back from a call. A field that says nothing is absent.
/// `error` comes last, so what a script can act on survives a cut.
#[derive(Default, Serialize)]
pub struct Reply {
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    retryable: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    effect_started: Option<Effect>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    uncertain: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_step: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    expected_signature: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    warning: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    data: Option<Box<RawValue>>,
    /// Absent beside `data` that says the same.
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum Effect {
    Known(bool),
    Open(&'static str),
}

impl From<ScriptReply> for Reply {
    fn from(reply: ScriptReply) -> Self {
        // A cut or masked text may no longer be JSON.
        let data = reply
            .data
            .and_then(|data| RawValue::from_string(data.0).ok());
        let mut told = Self {
            ok: reply.ok,
            uncertain: reply.uncertain,
            warning: reply.warning,
            ..Self::default()
        };
        if reply.ok {
            told.text = Some(reply.text).filter(|text| data.is_none() || !text.is_empty());
        } else {
            told.error = Some(reply.text);
        }
        if let Some(fault) = reply.fault {
            let Fault {
                code,
                retryable,
                effect_started,
                next_step,
                expected_signature,
            } = fault;
            told.code = Some(code);
            told.retryable = Some(retryable);
            told.effect_started =
                Some(effect_started.map_or(Effect::Open("unknown"), Effect::Known));
            told.next_step = Some(next_step);
            told.expected_signature = expected_signature;
        }
        told.data = data;
        told
    }
}

pub fn replies(replies: Vec<ScriptReply>) -> Vec<Reply> {
    replies.into_iter().map(Into::into).collect()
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
    Done {
        output: String,
        set: BTreeMap<String, Option<String>>,
        read: Vec<String>,
    },
    Failed {
        reason: String,
        output: String,
    },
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
            Step::Done { output, set, read } => Self::Done {
                output,
                store: StoreChanges { set, read },
            },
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
