// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Bind attachment names to the same durable arrival, including in forks.
//! A path is never sent to the model or opened to resolve a withdrawal.
use crate::cli::Input;
use psyche_outlets::store::StoreError;
use psyche_types::Json;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

#[derive(Clone, Default)]
pub(crate) struct Files(Arc<Mutex<Index>>);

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
    pub fn new(parts: &[Input]) -> Self {
        let mut hashes = Vec::new();
        for part in parts {
            if let Input::File(path) = part {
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
            .any(|part| !matches!(part, Input::Text(_)))
            .then_some(Names {
                hashes,
                combined: parts.len() > 1,
            });
        Self(Arc::new(Mutex::new(Index {
            instructions: if next.is_some() {
                parts
                    .iter()
                    .filter_map(|part| match part {
                        Input::Text(text) => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            } else {
                String::new()
            },
            next,
            ..Index::default()
        })))
    }

    pub fn attachment_instructions(&self) -> Option<String> {
        let mut files = self.0.lock().unwrap();
        files.next.as_ref()?;
        Some(std::mem::take(&mut files.instructions))
    }

    pub fn pending(&self) -> bool {
        self.0.lock().unwrap().next.is_some()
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

    pub fn attach(&self, after: u64, lines: &[Json]) -> Result<Option<Vec<Json>>, StoreError> {
        let mut files = self.0.lock().unwrap();
        if files.next.is_none() {
            return Ok(None);
        }
        for (i, line) in lines.iter().enumerate() {
            let seq = after + i as u64 + 1;
            let mut value: Value =
                serde_json::from_str(&line.0).map_err(|_| StoreError::Damaged { seq })?;
            if value["item"]["kind"] == "words" {
                let names = files.next.take().unwrap();
                value["input_files"] = serde_json::json!(&names);
                let mut edited = lines.to_vec();
                edited[i] = Json(value.to_string());
                files.by_seq.insert(seq, names);
                return Ok(Some(edited));
            }
        }
        Ok(None)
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
