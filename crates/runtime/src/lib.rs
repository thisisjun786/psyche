// SPDX-License-Identifier: AGPL-3.0-only
pub mod advice;
pub mod children;
pub mod compact;
pub mod drive;
#[cfg(target_os = "linux")]
pub mod external;
mod failure;
pub use failure::{Module, RunHealth};
pub mod host;
pub mod judgment;

mod live;
pub use children::{
    CODE_TOOL, ChildConnection, ChildConnections, ChildModel, MAX_CHILD_NAME, WorkerAct,
    WorkerMode, WorkerModel, WorkerReceipt, WorkerSpec, WorkerUsage, code_tool, delegate_tool,
    worker::Worker,
};
pub use live::{
    Arrival, ChildBrief, ChildCarry, ChildHands, Decision, Earlier, Error, Event, EventKind,
    Events, How, Icarus, Live, Outline, Parts, Printed, Reason, Routes, SPINS, SessionSeat, Shown,
    Status, Stopped, SummaryModel, TASK_OUTPUT, TASK_STOP, TaskEnds, WorkGuards, current_opening,
    estimate_tokens, forget_message, task_detached, task_started, task_tools,
};

// Both drivers ask before the reducer counts this failure. Five doublings
// already exceed the one-minute default ceiling. Provider hints may be zero.
fn retry_ms(previous_failures: u64, after_ms: Option<u64>) -> u64 {
    match after_ms {
        Some(ms) => ms.min(300_000),
        None => (2_000_u64 << previous_failures.min(5)).min(60_000),
    }
}
