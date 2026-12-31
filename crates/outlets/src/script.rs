// SPDX-License-Identifier: AGPL-3.0-only
//! A program that a model wrote to call its tools. The program only proposes
//! calls. Icarus judges, records and runs each one like any other, then hands
//! the results back. An implementation executes the program somewhere that can
//! reach nothing but this exchange.
use crate::BoxFuture;
use psys_types::Json;
use std::collections::BTreeMap;
use std::time::Duration;

/// Bytes of source one program may have.
pub const MAX_CODE: usize = 64 * 1024;
/// Bytes of printed and returned text that reach the conversation. Small enough
/// that a program returning raw files is cut before it fills the context.
pub const MAX_OUTPUT: usize = 16 * 1024;
/// Calls of one program, over all tools.
pub const MAX_CALLS: usize = 128;
/// Calls of one program to any single tool that can change something.
pub const MAX_CHANGES: usize = 16;
/// Calls proposed together. Reads among them run at the same time.
pub const MAX_BATCH: usize = 16;
/// Bytes of one key a program keeps for a later one.
pub const MAX_KEY: usize = 128;
/// Bytes of the JSON text of one kept value.
pub const MAX_VALUE: usize = 16 * 1024;
/// Bytes of everything a session keeps for its programs, keys included.
pub const MAX_STORE: usize = 256 * 1024;
/// Time the program itself may compute. Waiting for a tool does not count.
pub const MAX_TIME: Duration = Duration::from_secs(30);

/// One proposed call. It carries no authority.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScriptCall {
    pub tool: String,
    pub args: Json,
}

/// What became of one proposed call.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScriptReply {
    pub ok: bool,
    /// The tool's output, or why there is none.
    pub text: String,
    /// The structured output of a tool that has one.
    pub data: Option<Json>,
    /// What to know about `data`, such as a shape its tool did not declare.
    pub warning: Option<String>,
    /// The call may have taken effect although nobody saw it finish.
    pub uncertain: bool,
    /// Set if the call did not succeed.
    pub fault: Option<Fault>,
}

/// What a program can do about a call that did not succeed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Fault {
    /// A fixed name of the cause, such as `invalid_arguments`.
    pub code: String,
    /// The same call may succeed later, and repeating it is safe.
    pub retryable: bool,
    /// Whether the call may have changed something. `None` if nobody can tell.
    pub effect_started: Option<bool>,
    pub next_step: String,
    /// How to call the tool, after arguments that do not fit it.
    pub expected_signature: Option<String>,
}

/// What a session keeps for its later programs, as JSON text by key.
pub type Stored = BTreeMap<String, String>;

/// What a program did with [`Stored`]. It counts only if the program succeeds.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StoreChanges {
    /// New values as JSON text. `None` removes the key.
    pub set: BTreeMap<String, Option<String>>,
    /// Earlier keys the program looked at.
    pub read: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScriptStep {
    /// Answer these in order with the next [`RunningScript::next`].
    Calls(Vec<ScriptCall>),
    /// The program ended. `output` is all that the conversation sees of it.
    Done { output: String, store: StoreChanges },
    /// The program could not start or finish. `output` is what it printed first.
    Failed { reason: String, output: String },
}

/// Starts programs. A host without one offers no such tool.
pub trait Scripts: Send + Sync {
    /// `stored` is what earlier programs of the session kept.
    ///
    /// # Errors
    ///
    /// Says why no program can run now.
    fn start(&self, code: &str, stored: Stored) -> Result<Box<dyn RunningScript>, String>;
}

/// One program. Dropping it ends the program and leaves nothing running.
pub trait RunningScript: Send {
    /// Pass the replies to the calls of the last step, or none at first, and
    /// wait for the next step. Nothing follows `Done` or `Failed`.
    fn next(&mut self, replies: Vec<ScriptReply>) -> BoxFuture<'_, ScriptStep>;
}
