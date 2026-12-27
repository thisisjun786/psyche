// SPDX-License-Identifier: MIT
use super::{configured, escapes, stored};

/// One answer's visible text, split at arbitrary UTF-8 boundaries.
/// Feed only text deltas. Consume the stream once with `finish`.
pub struct StreamingMasker {
    hidden: Vec<String>,
    raw: String,
    sent: String,
    long_field: bool,
}

impl StreamingMasker {
    pub fn new(hidden: Vec<String>) -> Self {
        // Compile the shared patterns once at construction, before the
        // first provider delta needs an immediate response.
        static INIT: std::sync::Once = std::sync::Once::new();
        INIT.call_once(|| {
            psyche_masking::file_content("", false);
            psyche_masking::undecided_start("");
            psyche_masking::continues_line("");
        });
        Self {
            hidden,
            raw: String::new(),
            sent: String::new(),
            long_field: false,
        }
    }

    /// Return newly decided text. A later piece can still extend a hidden
    /// value, complete an escape, or decide a key's right boundary.
    pub fn push(&mut self, piece: &str) -> String {
        let mut out = String::new();
        for part in piece.split_inclusive('\n') {
            self.raw.push_str(part);
            // Skip only plain continuations of a long open field. A quote,
            // space or other delimiter may release the next words immediately.
            if !self.long_field || !part.bytes().all(|b| b.is_ascii_alphanumeric()) {
                self.emit(&mut out);
            }
        }
        out
    }

    fn emit(&mut self, out: &mut String) {
        let cut = escapes::pending(&self.raw, &self.hidden, 8);
        let configured = configured(&self.raw[..cut], &self.hidden, None);
        let ready = psyche_masking::undecided_start(&configured);
        // Measure only the undecided field. A pending configured literal
        // or escape can be decided even by a single letter.
        self.long_field = cut == self.raw.len()
            && configured.len() - ready > 512
            && configured.ends_with(char::is_alphanumeric);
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
        // Compare bytes instead of indexing a newly masked string with an
        // old length. A changed interpretation must never expose a suffix.
        let Some(delta) = safe.strip_prefix(&self.sent) else {
            return;
        };
        out.push_str(delta);
        // A newline consumed by a replacement cannot delimit the next
        // match: touching configured spans must produce a single marker.
        if self.raw.ends_with('\n')
            && safe.ends_with('\n')
            && cut == self.raw.len()
            && ready == configured.len()
            && !psyche_masking::continues_line(&configured)
        {
            self.raw.clear();
            self.sent.clear();
            return;
        }
        self.sent = safe;
        // A plain, unchanged prefix with a word break can be discarded.
        // Keep the last four words for multiword code labels. Quoted fields
        // and escape layers can span lines, so never cut through those.
        if self.sent.len() >= 128
            && self.sent == configured
            && ready == cut
            && configured == self.raw[..cut]
            && !configured.contains(['"', '\'', '\\', '=', '&', '«', '['])
            && let Some(word) = configured.split_whitespace().rev().nth(4)
        {
            let keep = word.as_ptr() as usize - configured.as_ptr() as usize;
            if keep > 0
                && self.raw[..keep].ends_with(char::is_whitespace)
                && !configured[keep..].contains([':', '：'])
            {
                self.raw.drain(..keep);
                self.sent.drain(..keep);
            }
        }
    }

    /// Flush the last undecided suffix using the writer's final policy.
    pub fn finish(self) -> String {
        stored(&self.raw, &self.hidden, None)
            .strip_prefix(&self.sent)
            .unwrap_or_default()
            .to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inconsistent_prefix_never_exposes_a_tail() {
        for previous in ["longer than the new text", "x", "yy"] {
            let mut stream = StreamingMasker::new(vec![]);
            stream.sent = previous.into();
            assert_eq!(stream.push("é!"), "");
            assert_eq!(stream.finish(), "");
        }
    }
}
