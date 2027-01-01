// SPDX-License-Identifier: AGPL-3.0-only
//! Bind attachment names to the same durable arrival, including in forks.
//! A path is never sent to the model or opened to resolve a withdrawal.
use psys_outlets::store::StoreError;
use psys_types::Json;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    path::Path,
    sync::{Arc, Mutex},
};

#[derive(Clone, Default)]
pub struct Files(Arc<Mutex<Index>>);

/// One piece of a first message, in order.
#[derive(Clone, Copy)]
pub enum Part<'a> {
    /// Words the person typed for this message.
    Typed(&'a str),
    File(&'a Path),
    /// Text from elsewhere that has no name, such as a pipe.
    Unnamed,
}

#[derive(Default)]
struct Index {
    next: Option<Names>,
    instructions: String,
    by_seq: HashMap<u64, Names>,
}

#[derive(Serialize, Deserialize)]
struct Names {
    hashes: Vec<String>,
    combined: bool,
}

fn digest(name: &str) -> String {
    base16ct::lower::encode_string(&Sha256::digest(name.as_bytes()))
}

impl Files {
    pub fn new(parts: &[Part<'_>]) -> Self {
        let files = Self::default();
        files.expect(parts);
        files
    }

    /// The next message holds these parts.
    pub fn expect(&self, parts: &[Part<'_>]) {
        let mut hashes = Vec::new();
        for part in parts {
            if let Part::File(path) = part {
                for name in [path.to_str(), path.file_name().and_then(|s| s.to_str())]
                    .into_iter()
                    .flatten()
                {
                    hashes.push(digest(name));
                }
            }
        }
        let next = parts
            .iter()
            .any(|part| !matches!(part, Part::Typed(_)))
            .then_some(Names {
                hashes,
                combined: parts.len() > 1,
            });
        let mut files = self.0.lock().unwrap();
        files.instructions = if next.is_some() {
            let typed = parts.iter().filter_map(|part| match part {
                Part::Typed(text) => Some(*text),
                _ => None,
            });
            typed.collect::<Vec<_>>().join("\n")
        } else {
            String::new()
        };
        files.next = next;
    }

    pub fn attachment_instructions(&self) -> Option<String> {
        let mut files = self.0.lock().unwrap();
        files.next.as_ref()?;
        Some(std::mem::take(&mut files.instructions))
    }

    pub fn pending(&self) -> bool {
        self.0.lock().unwrap().next.is_some()
    }

    /// The message that these names belong to was refused.
    pub fn discard_pending(&self) {
        let mut files = self.0.lock().unwrap();
        files.next = None;
        files.instructions.clear();
    }

    pub fn restore(&self, lines: &[Json]) -> Result<(), StoreError> {
        let mut files = self.0.lock().unwrap();
        for (i, line) in lines.iter().enumerate() {
            if !line.0.contains("\"input_files\"") {
                continue;
            }
            let seq = i as u64 + 1;
            let bad = || StoreError::Damaged { seq };
            let mut value: Value = serde_json::from_str(&line.0).map_err(|_| bad())?;
            if let Some(names) = value.get_mut("input_files") {
                files.by_seq.insert(
                    seq,
                    serde_json::from_value(names.take()).map_err(|_| bad())?,
                );
            }
        }
        Ok(())
    }

    pub fn attach(&self, seq: u64, envelope: &mut Value) {
        let mut files = self.0.lock().unwrap();
        if let Some(names) = files.next.take() {
            envelope["input_files"] = serde_json::json!(&names);
            files.by_seq.insert(seq, names);
        }
    }

    pub(super) fn matches(&self, seq: u64, name: &str) -> bool {
        self.0
            .lock()
            .unwrap()
            .by_seq
            .get(&seq)
            .is_some_and(|f| f.hashes.contains(&digest(name)))
    }
    pub(super) fn combined(&self, seq: u64) -> bool {
        self.0
            .lock()
            .unwrap()
            .by_seq
            .get(&seq)
            .is_some_and(|f| f.combined)
    }
}
