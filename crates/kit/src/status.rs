// SPDX-License-Identifier: AGPL-3.0-only
//! A tool that tells the model how the engines of this process are. The product
//! describes it and reads the state, for example from
//! [`Activities`](crate::background::Activities).
use psys_outlets::BoxFuture;
use psys_session_journal::tools::Tools;
use psys_types::ActResult;
use std::sync::Arc;

pub const STATUS: &str = "engine_status";

/// Serve [`STATUS`] beside the session's other tools. It is a read and takes no
/// arguments, so `answer` must change nothing.
#[must_use]
pub fn wrap(
    tools: Arc<dyn Tools>,
    answer: impl Fn() -> BoxFuture<'static, ActResult> + Send + Sync + 'static,
) -> Arc<dyn Tools> {
    crate::actions::answered_later(tools, STATUS, move |_| answer())
}
