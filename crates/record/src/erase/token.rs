// SPDX-License-Identifier: AGPL-3.0-only
use super::{Deserialize, Digest, Serialize, Sha256, WITHDRAWN};

const LONG: usize = 256;
const BASE: u64 = 1_000_003;

/// The optional third field is a rolling search hint for long inputs.
/// Existing two-field tokens still require the same exact digest match.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Token(
    usize,
    [u8; 32],
    #[serde(default, skip_serializing_if = "Option::is_none")] Option<u64>,
);

fn checksum(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0u64, |sum, &byte| {
        sum.wrapping_mul(BASE).wrapping_add(u64::from(byte))
    })
}

fn eligible(text: &str, start: usize, end: usize) -> bool {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let Some(candidate) = text.get(start..end) else {
        return false;
    };
    if (candidate.starts_with(word) && text[..start].ends_with(word))
        || (candidate.ends_with(word) && text[end..].starts_with(word))
    {
        return false;
    }
    // A previous replacement is never a new quote. Only a marker
    // overlapping this start matters, so do not scan the entire prefix.
    let before = &text.as_bytes()[..start];
    let from = start.saturating_sub(WITHDRAWN.len() - 1);
    !before[from..]
        .iter()
        .rposition(|&b| b == b'[')
        .is_some_and(|i| text[from + i..].starts_with(WITHDRAWN))
}

impl Token {
    pub(super) fn new(text: &str) -> Self {
        Self(
            text.len(),
            Sha256::digest(text).into(),
            (text.len() >= LONG).then(|| checksum(text.as_bytes())),
        )
    }

    pub(super) fn collect(
        &self,
        text: &str,
        hash: &mut impl FnMut(&str) -> [u8; 32],
        spans: &mut Vec<(usize, usize)>,
    ) {
        let Self(size, digest, hint) = *self;
        if size == 0 || size > text.len() {
            return;
        }
        let bytes = text.as_bytes();
        let mut sum = hint.map(|_| checksum(&bytes[..size]));
        let factor = BASE.wrapping_pow(size as u32);
        for start in 0..=text.len() - size {
            let end = start + size;
            if let Some(value) = &mut sum {
                if start != 0 {
                    *value = value
                        .wrapping_mul(BASE)
                        .wrapping_sub(u64::from(bytes[start - 1]).wrapping_mul(factor))
                        .wrapping_add(u64::from(bytes[end - 1]));
                }
                if sum != hint {
                    continue;
                }
            }
            if !eligible(text, start, end) || hash(&text[start..end]) != digest {
                continue;
            }
            spans.push((start, end));
            if size >= LONG {
                // After confirming one copy, the text itself supplies a
                // pattern. Find even overlapping repeats without rehashing.
                if end < text.len() {
                    repeats(text, start, size, spans);
                }
                return;
            }
        }
    }
}

// KMP keeps the longest matching prefix after each byte. The table and
// the borrowed pattern live only for this scan, never in the journal.
fn repeats(text: &str, start: usize, size: usize, spans: &mut Vec<(usize, usize)>) {
    let bytes = &text.as_bytes()[start..];
    let mut prefix = vec![0; size];
    let mut matched = 0;
    for i in 1..bytes.len() {
        while matched > 0 && bytes[i] != bytes[matched] {
            matched = prefix[matched - 1];
        }
        matched += usize::from(bytes[i] == bytes[matched]);
        if i < size {
            prefix[i] = matched;
        } else if matched == size {
            let end = start + i + 1;
            if eligible(text, end - size, end) {
                spans.push((end - size, end));
            }
            matched = prefix[size - 1];
        }
    }
}
