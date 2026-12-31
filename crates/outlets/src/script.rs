// SPDX-License-Identifier: AGPL-3.0-only
//! A program that a model wrote to call its tools. The program only proposes
//! calls. Icarus judges, records and runs each one like any other, then hands
//! the results back. An implementation executes the program somewhere that can
//! reach nothing but this exchange.
use crate::BoxFuture;
use psys_types::Json;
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
/// Time the program itself may compute. Waiting for a tool does not count.
pub const MAX_TIME: Duration = Duration::from_secs(30);

/// One proposed call. It carries no authority.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScriptCall {
    pub tool: String,
    pub args: Json,
}

/// What became of one proposed call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScriptReply {
    pub ok: bool,
    /// The tool's output, or why there is none.
    pub text: String,
    /// The call may have taken effect although nobody saw it finish.
    pub uncertain: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScriptStep {
    /// Answer these in order with the next [`RunningScript::next`].
    Calls(Vec<ScriptCall>),
    /// The program ended. `output` is all that the conversation sees of it.
    Done { output: String },
    /// The program could not start or finish. `output` is what it printed first.
    Failed { reason: String, output: String },
}

/// Starts programs. A host without one offers no such tool.
pub trait Scripts: Send + Sync {
    /// # Errors
    ///
    /// Says why no program can run now.
    fn start(&self, code: &str) -> Result<Box<dyn RunningScript>, String>;
}

/// One program. Dropping it ends the program and leaves nothing running.
pub trait RunningScript: Send {
    /// Pass the replies to the calls of the last step, or none at first, and
    /// wait for the next step. Nothing follows `Done` or `Failed`.
    fn next(&mut self, replies: Vec<ScriptReply>) -> BoxFuture<'_, ScriptStep>;
}
