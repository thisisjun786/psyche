// SPDX-License-Identifier: MIT
//! Protect text that leaves this process.
use std::sync::Arc;

/// Returns the text with every protected value masked, or nothing if it cannot
/// be sent safely. The host supplies it, because only the host knows what is
/// protected.
pub type Screen = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;
