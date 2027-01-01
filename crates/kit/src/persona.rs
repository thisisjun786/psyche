// SPDX-License-Identifier: AGPL-3.0-only
//! A tool with which the model tidies up its own mood, closeness, preferences
//! and memories. The behavior engine describes the actions, and the product
//! decides whether to offer it.
use psys_outlets::BoxFuture;
use psys_session_journal::tools::Tools;
use psys_types::ActResult;
use std::sync::Arc;

pub const PERSONA: &str = "persona";

/// Serve [`PERSONA`] beside the session's other tools. It touches only the
/// agent's own records, so no person has to approve it.
#[must_use]
pub fn wrap(
    tools: Arc<dyn Tools>,
    answer: impl Fn(String) -> BoxFuture<'static, ActResult> + Send + Sync + 'static,
) -> Arc<dyn Tools> {
    crate::actions::answered_later(tools, PERSONA, move |call| answer(call.args.clone()))
}
