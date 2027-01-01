// SPDX-License-Identifier: AGPL-3.0-only
//! Hashes that name a step and its contents. Every part carries its length, so
//! no two different lists of parts look the same.
use psys_outlets::corpus::{Address, Step, Target};
use sha2::{Digest, Sha256};

pub(crate) struct Print(Sha256);

impl Print {
    pub fn new() -> Self {
        Self(Sha256::new())
    }

    pub fn part(mut self, bytes: impl AsRef<[u8]>) -> Self {
        let bytes = bytes.as_ref();
        self.0.update((bytes.len() as u64).to_be_bytes());
        self.0.update(bytes);
        self
    }

    pub fn number(self, number: u64) -> Self {
        self.part(number.to_be_bytes())
    }

    pub fn end(self) -> [u8; 32] {
        self.0.finalize().into()
    }
}

/// As it is written in a file or a column of text.
#[must_use]
pub fn hex(hash: &[u8; 32]) -> String {
    hash.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[must_use]
pub fn sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

/// The name of a step for good. It is the same after a restart and on every
/// computer.
#[must_use]
pub fn step_id(address: &Address) -> [u8; 32] {
    let print = Print::new().part(&address.stream);
    print
        .number(address.position)
        .number(address.revision)
        .end()
}

/// Everything that is said about a step of this episode.
#[must_use]
pub fn fingerprint(episode: &str, step: &Step) -> [u8; 32] {
    let (route, model) = step
        .call
        .as_ref()
        .map_or(("", ""), |call| (call.route(), call.model()));
    let turn = step.turn.map_or(String::new(), |turn| turn.to_string());
    let mut print = Print::new()
        .part(episode)
        .part(step.module.name())
        .part(step.kind.name())
        .part(turn)
        .part(route)
        .part(model)
        .part(step.outcome.name())
        .part(&step.body.0)
        .number(step.at.0);
    for reference in &step.refs {
        print = print.part(reference.role.as_bytes());
        print = match &reference.target {
            Target::Original(store, source) => print
                .part(store.name())
                .part(&source.id)
                .number(source.revision),
            Target::Text(text) => print.part("blob").part(text),
        };
    }
    print.end()
}
