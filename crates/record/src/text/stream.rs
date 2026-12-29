// SPDX-License-Identifier: AGPL-3.0-only
use super::{configured, escapes, mask_input, stored};

/// One answer's visible text, split at arbitrary UTF-8 boundaries.
/// Feed only text deltas. Consume the stream once with `finish`.
pub struct StreamingMasker {
    hidden: Vec<String>,
    mask: fn(&str, &[String]) -> String,
    raw: String,
    sent: String,
    scan_at: usize,
    joined_line: bool,
    long_field: bool,
    #[cfg(test)]
    scanned: usize,
}

impl StreamingMasker {
    /// Conservative default for callers screening user input and identifiers.
    pub fn new(hidden: Vec<String>) -> Self {
        Self {
            mask: mask_input,
            ..Self::model(hidden)
        }
    }

    /// Match the policy used to journal a completed model answer.
    pub fn model(hidden: Vec<String>) -> Self {
        // Compile the shared patterns once at construction, before the
        // first provider delta needs an immediate response.
        static INIT: std::sync::Once = std::sync::Once::new();
        INIT.call_once(|| {
            psyche_masking::model_content("");
            psyche_masking::undecided_start("");
            psyche_masking::continues_line("");
        });
        Self {
            hidden,
            mask: |text, hidden| stored(text, hidden, None),
            raw: String::new(),
            sent: String::new(),
            scan_at: 0,
            joined_line: false,
            long_field: false,
            #[cfg(test)]
            scanned: 0,
        }
    }

    /// Return newly decided text, batching small pieces on long lines.
    /// A later piece can still extend a hidden value, complete an escape,
    /// or decide a key's right boundary.
    pub fn push(&mut self, piece: &str) -> String {
        let mut out = String::new();
        for part in piece.split_inclusive('\n') {
            self.raw.push_str(part);
            // No need to rescan a long open field while it simply grows.
            // Remember a delimiter even if this piece is batched.
            if self.long_field && part.bytes().all(|b| b.is_ascii_alphanumeric()) {
                continue;
            }
            self.long_field = false;
            let line_end = part.ends_with('\n');
            // A newline can release the entire buffer. Allow one early scan
            // per batch, even if a multiline field keeps the buffer alive.
            if self.raw.len() >= self.scan_at || (line_end && !self.joined_line) {
                self.emit(&mut out);
                self.joined_line = line_end && !self.raw.is_empty();
                // Keep the writer's context intact. For every 128 retained
                // bytes, require one new byte before scanning them again.
                let retained = self.raw.len();
                self.scan_at = retained + retained.div_ceil(128);
            }
        }
        out
    }

    fn emit(&mut self, out: &mut String) {
        #[cfg(test)]
        {
            self.scanned += self.raw.len();
        }
        let cut = escapes::pending(&self.raw, &self.hidden, 8);
        let configured = configured(&self.raw[..cut], &self.hidden, None);
        let ready = psyche_masking::undecided_start(&configured);
        // A pending configured literal or escape can be decided even by
        // a single letter. Only skip continuations of a recognized field.
        self.long_field = cut == self.raw.len()
            && configured.len() - ready > 512
            && configured.ends_with(char::is_alphanumeric);
        let mut safe = (self.mask)(&configured[..ready], &self.hidden);
        // An undecided match may overlap a completed one. Emit only bytes
        // that both interpretations already share.
        if cut < self.raw.len() || ready < configured.len() {
            let full = (self.mask)(&self.raw, &self.hidden);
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
        // Only unchanged text has the same offsets in both buffers.
        if self.sent.len() >= 128
            && self.sent == configured
            && ready == cut
            && configured == self.raw[..cut]
        {
            let keep = psyche_masking::discardable_prefix(&configured);
            self.raw.drain(..keep);
            self.sent.drain(..keep);
        }
    }

    /// Flush the last undecided suffix using the writer's final policy.
    pub fn finish(self) -> String {
        (self.mask)(&self.raw, &self.hidden)
            .strip_prefix(&self.sent)
            .unwrap_or_default()
            .to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_lines_keep_streaming_with_linear_scan_work() {
        let prose = ["vio", "let meadow and gh", "p_12345678901234 done!\n"];
        let json = [
            "{\"note\":\"vio",
            "let meadow and gh",
            "p_12345678901234\"}]\n",
        ];
        for (head, piece, hidden, tail) in [
            ("Summary: ", "words! ", vec![], prose),
            ("요약: ", "한글. ", vec!["violet meadow".into()], prose),
            ("[", r#"{"id":1},"#, vec!["violet meadow".into()], json),
        ] {
            let mut stream = StreamingMasker::new(hidden);
            let mut input = head.to_owned();
            let mut shown = stream.push(head);
            for _ in 0..1024 {
                input.push_str(piece);
                shown.push_str(&stream.push(piece));
                assert!(input.starts_with(&shown));
                assert!(input.len() - shown.len() <= input.len().div_ceil(128));
            }
            // Count bytes handed to the scanner, independent of machine speed.
            assert!(
                stream.scanned <= 129 * input.len(),
                "{head} scanned {} bytes for {} input bytes",
                stream.scanned,
                input.len()
            );
            let expected = stored(&format!("{input}{}", tail.concat()), &stream.hidden, None);
            for piece in tail {
                shown.push_str(&stream.push(piece));
                assert!(expected.starts_with(&shown));
            }
            assert_eq!(shown, expected);
            assert!(stream.hidden.is_empty() || !shown.contains("vio"));
            assert!(!shown.contains("12345678901234"));
            assert_eq!(stream.push("next "), "next ");
            assert_eq!(stream.finish(), "");
        }
    }

    #[test]
    fn newlines_inside_an_open_field_do_not_force_repeated_scans() {
        let mut stream = StreamingMasker::new(vec![]);
        let head = format!("password=\"{}", "x".repeat(2048));
        assert_eq!(stream.push(&head), "password=\"");
        assert_eq!(stream.push(&"\n".repeat(512)), "");
        assert!(stream.scanned <= 2 * 129 * (head.len() + 512));
        assert_eq!(stream.finish(), "«redacted-secret»");
    }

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
