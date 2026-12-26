// SPDX-License-Identifier: MIT
use super::{configured, escapes, stored};

/// One answer's visible text, split at arbitrary UTF-8 boundaries.
/// Feed only text deltas. Consume the stream once with `finish`.
pub struct StreamingMasker {
    hidden: Vec<String>,
    raw: String,
    sent: usize,
}

impl StreamingMasker {
    pub fn new(hidden: Vec<String>) -> Self {
        Self {
            hidden,
            raw: String::new(),
            sent: 0,
        }
    }

    /// Return newly decided text. A later piece can still extend a hidden
    /// value, complete an escape, or decide a key's right boundary.
    pub fn push(&mut self, piece: &str) -> String {
        if piece.is_empty() {
            return String::new();
        }
        self.raw.push_str(piece);
        let cut = escapes::pending(&self.raw, &self.hidden, 8);
        let configured = configured(&self.raw[..cut], &self.hidden, None);
        let ready = psyche_masking::undecided_start(&configured);
        let mut safe = stored(&configured[..ready], &self.hidden, None);
        // An undecided match may overlap a completed one. Emit only bytes
        // that both interpretations already share.
        if cut < self.raw.len() || ready < configured.len() {
            let full = stored(&self.raw, &self.hidden, None);
            let same = full
                .bytes()
                .zip(safe.bytes())
                .take_while(|(a, b)| a == b)
                .count();
            safe.truncate(safe.floor_char_boundary(same));
        }
        if safe.len() <= self.sent {
            return String::new();
        }
        let delta = safe.split_off(self.sent);
        self.sent += delta.len();
        // A plain, unchanged prefix with a word break can be discarded.
        // Keep the last four words for multiword code labels. Quoted fields
        // and escape layers can span lines, so never cut through those.
        if self.sent >= 512
            && self.sent == cut
            && ready == cut
            && configured == self.raw[..cut]
            && !configured.contains(['"', '\'', '\\', ':', '=', '&', '：', '«', '['])
            && let Some(word) = configured.split_whitespace().rev().nth(4)
        {
            let keep = word.as_ptr() as usize - configured.as_ptr() as usize;
            if keep > 0 && self.raw[..keep].ends_with(char::is_whitespace) {
                self.raw.drain(..keep);
                self.sent -= keep;
            }
        }
        delta
    }

    /// Flush the last undecided suffix using the writer's final policy.
    pub fn finish(self) -> String {
        stored(&self.raw, &self.hidden, None).split_off(self.sent)
    }
}
