// SPDX-License-Identifier: AGPL-3.0-only
//! What was sent or put aside from the composer. It lives in memory only.
use crate::editor::Draft;
use std::collections::BTreeMap;

#[derive(Default)]
pub struct History {
    entries: Vec<Draft>,
    /// The entry in the composer. One past the last is the unsent draft.
    at: usize,
    /// Texts that were left unsent while looking around, by place.
    kept: BTreeMap<usize, Draft>,
}

impl History {
    /// Remember a text that left the composer.
    pub fn push(&mut self, draft: Draft) {
        // A draft that an older entry took the place of is not lost either.
        if self.at < self.entries.len()
            && let Some(unsent) = self.kept.remove(&self.entries.len())
        {
            self.add(unsent);
        }
        self.add(draft);
        self.kept.clear();
        self.at = self.entries.len();
    }

    fn add(&mut self, draft: Draft) {
        let word = draft.text.split_whitespace().next();
        // A name after `/login` can be a key, and a withdrawal is not repeated.
        let private = matches!(word, None | Some("/login" | "/forget"));
        if !private && self.entries.last() != Some(&draft) {
            self.entries.push(draft);
        }
    }

    /// The next older or newer text, in exchange for the one in the composer.
    pub fn step(&mut self, newer: bool, now: Draft) -> Option<Draft> {
        let to = if newer {
            self.at + 1
        } else {
            self.at.checked_sub(1)?
        };
        if to > self.entries.len() {
            return None;
        }
        self.kept.insert(self.at, now);
        self.at = to;
        let kept = self.kept.get(&to).or_else(|| self.entries.get(to));
        Some(kept.cloned().unwrap_or_default())
    }

    /// Drop every text that sent a message which is withdrawn now.
    pub fn forget(&mut self, message: &str) {
        let message = message.trim();
        if message.is_empty() {
            return;
        }
        let sent = |draft: &Draft| {
            let before = draft.text.trim().strip_suffix(message);
            before.is_some_and(|before| before.is_empty() || names_command(before))
        };
        let gone: Vec<_> = self.entries.iter().map(sent).collect();
        let place = |n: usize| gone[..n].iter().filter(|gone| !**gone).count();
        self.at = place(self.at);
        self.kept = std::mem::take(&mut self.kept)
            .into_iter()
            .filter(|(n, _)| gone.get(*n) != Some(&true))
            .map(|(n, draft)| (place(n), draft))
            .collect();
        self.entries.retain(|draft| !sent(draft));
    }
}

/// Whether only a command stands before a message, as in `/follow` or `fw`.
fn names_command(before: &str) -> bool {
    let named =
        before.starts_with('/') || psys::lines::slashless(&format!("{before}x"), 1).is_some();
    named && before.ends_with(char::is_whitespace) && before.split_whitespace().count() <= 2
}

#[cfg(test)]
mod tests {
    use super::*;

    fn back(history: &mut History, now: &str) -> Option<String> {
        history.step(false, now.into()).map(|draft| draft.text)
    }

    fn on(history: &mut History, now: &str) -> Option<String> {
        history.step(true, now.into()).map(|draft| draft.text)
    }

    #[test]
    fn looking_around_keeps_the_draft_and_every_change_on_the_way() {
        let mut history = History::default();
        assert_eq!(back(&mut history, "draft"), None);
        for text in ["one", "two", "two", "  "] {
            history.push(text.into());
        }
        assert_eq!(on(&mut history, "draft"), None);
        assert_eq!(back(&mut history, "draft").unwrap(), "two");
        assert_eq!(back(&mut history, "two, changed").unwrap(), "one");
        assert_eq!(back(&mut history, "one"), None);
        assert_eq!(on(&mut history, "one").unwrap(), "two, changed");
        assert_eq!(on(&mut history, "two, changed").unwrap(), "draft");
        // Sending an older text puts the draft before it.
        assert_eq!(back(&mut history, "draft").unwrap(), "two, changed");
        history.push("two, changed".into());
        assert_eq!(back(&mut history, "").unwrap(), "two, changed");
        assert_eq!(back(&mut history, "two, changed").unwrap(), "draft");
        assert_eq!(back(&mut history, "draft").unwrap(), "two");
    }

    #[test]
    fn keys_and_withdrawn_messages_never_come_back() {
        let mut history = History::default();
        for text in ["/login claude sk-1", "/forget 3", "/login"] {
            history.push(text.into());
        }
        assert_eq!(back(&mut history, ""), None);
        for text in [
            "keep my plum",
            "plum",
            "/follow plum",
            "/skill tdd plum",
            "fw plum",
            "last",
        ] {
            history.push(text.into());
        }
        assert_eq!(back(&mut history, "draft").unwrap(), "last");
        history.forget("plum");
        assert_eq!(on(&mut history, "last").unwrap(), "draft");
        assert_eq!(back(&mut history, "draft").unwrap(), "last");
        assert_eq!(back(&mut history, "last").unwrap(), "keep my plum");
        assert_eq!(back(&mut history, "keep my plum"), None);
    }
}
