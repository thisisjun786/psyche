// SPDX-License-Identifier: AGPL-3.0-only
//! Protect text that leaves this process. The host supplies the rules, because
//! only the host knows what is protected.

pub trait Screen: Send + Sync {
    /// The text with every protected value masked, or nothing if it cannot be
    /// sent safely.
    fn clean(&self, text: &str) -> Option<String>;

    /// Whether the text contains one of the host's own values as it is. Unlike
    /// [`Screen::clean`] it does not guess from the shape of a text, so it can
    /// judge texts that only happen to stand side by side.
    fn holds(&self, text: &str) -> bool;
}
