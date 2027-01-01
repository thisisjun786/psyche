// SPDX-License-Identifier: AGPL-3.0-only
use super::{Arc, BTreeMap, BTreeSet, Deserialize, Digest, Serialize, Sha256, WITHDRAWN};
use std::cell::LazyCell;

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

/// Where a copy may start and end, for every byte offset of one text. Each
/// token needs the same word boundaries, so find them once for all of them.
pub(super) struct Edges(Vec<bool>);

impl Edges {
    pub(super) fn new(text: &str) -> Self {
        let word = |c: char| c.is_alphanumeric() || c == '_';
        let mut edges = vec![false; text.len() + 1];
        let mut before = false;
        for (at, c) in text.char_indices() {
            let after = word(c);
            edges[at] = !(before && after);
            before = after;
        }
        edges[text.len()] = true;
        // No part of a previous replacement is a new quote.
        for (at, _) in text.match_indices(WITHDRAWN) {
            edges[at + 1..at + WITHDRAWN.len()].fill(false);
        }
        Self(edges)
    }

    pub(super) fn allow(&self, start: usize, end: usize) -> bool {
        self.0[start] && self.0[end]
    }
}

impl Token {
    pub(super) fn new(text: &str) -> Self {
        Self(
            text.len(),
            Sha256::digest(text).into(),
            (text.len() >= LONG).then(|| checksum(text.as_bytes())),
        )
    }
}

/// Report every copy of each token. Search for the words of a token as long
/// as this sweep has them. A digest alone has to be compared at every place:
/// tokens of one length share a pass over the text, and each candidate in that
/// pass is hashed at most once.
pub(super) fn collect<'a>(
    tokens: &'a BTreeSet<Token>,
    words: &BTreeMap<Token, Arc<str>>,
    text: &str,
    hash: &mut impl FnMut(&str) -> [u8; 32],
    found: &mut impl FnMut(&'a Token, usize, usize),
) {
    // The set is sorted by length, then by digest.
    let (known, tokens): (Vec<_>, Vec<_>) = tokens
        .iter()
        .skip_while(|t| t.0 == 0)
        .take_while(|t| t.0 <= text.len())
        .partition(|t| words.contains_key(*t));
    let edges = LazyCell::new(|| Edges::new(text));
    for token in known {
        overlapping(text, &words[token], |start, end| {
            if edges.allow(start, end) {
                found(token, start, end);
            }
        });
    }
    for group in tokens.chunk_by(|a, b| a.0 == b.0) {
        same_length(group.to_vec(), text, &edges, hash, found);
    }
}

fn same_length<'a>(
    mut group: Vec<&'a Token>,
    text: &str,
    edges: &Edges,
    hash: &mut impl FnMut(&str) -> [u8; 32],
    found: &mut impl FnMut(&'a Token, usize, usize),
) {
    let size = group[0].0;
    let bytes = text.as_bytes();
    // Only a group in which every token has a hint can skip on the hint.
    let mut sum = group
        .iter()
        .all(|t| t.2.is_some())
        .then(|| checksum(&bytes[..size]));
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
            if !group.iter().any(|t| t.2 == sum) {
                continue;
            }
        }
        if !edges.allow(start, end) {
            continue;
        }
        let digest = hash(&text[start..end]);
        let mut at = group.partition_point(|t| t.1 < digest);
        while let Some(&token) = group.get(at).filter(|t| t.1 == digest) {
            found(token, start, end);
            if size < LONG {
                at += 1;
                continue;
            }
            // After confirming one copy, the text itself supplies a
            // pattern. Find even overlapping repeats without rehashing.
            repeats(text, start, size, |start, end| {
                if edges.allow(start, end) {
                    found(token, start, end);
                }
            });
            group.remove(at);
        }
        if group.is_empty() {
            return;
        }
    }
}

/// Report every copy of `needle`, even one that shares text with the copy
/// before it. A search that resumes after each match would skip those.
pub(super) fn overlapping(text: &str, needle: &str, mut found: impl FnMut(usize, usize)) {
    if needle.is_empty() {
        return;
    }
    if let Some(start) = text.find(needle) {
        found(start, start + needle.len());
        repeats(text, start, needle.len(), found);
    }
}

// KMP keeps the longest matching prefix after each byte. The table and
// the borrowed pattern live only for this scan, never in the journal.
fn repeats(text: &str, start: usize, size: usize, mut found: impl FnMut(usize, usize)) {
    if start + size == text.len() {
        return;
    }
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
            found(end - size, end);
            matched = prefix[size - 1];
        }
    }
}
