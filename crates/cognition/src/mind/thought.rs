// SPDX-License-Identifier: AGPL-3.0-only
//! What the mind does with claims when it is idle. Every kind of understanding has this one form, so a new one needs
//! no new store, no new way to withdraw and no new way to be found: it reads claims and offers claims.
use super::{
    claim::{Claim, Moment, Verdict},
    ports::{Item, Kept, Said},
};
use psys_outlets::Json;
use std::sync::Arc;

/// What one thought may see. The host collects it, so a thought never reads a store and never reads a clock.
#[derive(Clone, Debug, Default)]
pub struct Material {
    /// New since this thought last ran, oldest first.
    pub fresh: Vec<Kept>,
    /// Standing claims near the fresh ones, replaced versions included.
    pub near: Vec<Kept>,
    /// Standing verdicts that touch any claim above.
    pub verdicts: Vec<(u64, Verdict)>,
    /// Original lines under both, each once, in order.
    pub said: Vec<Said>,
    /// Pairs of the claims above whose wording is almost the same, by the host's embedding model. Empty without one.
    pub alike: Vec<(u64, u64)>,
    /// Whose understanding this is. An agent never reads another holder's `Reading`.
    pub holder: String,
}

/// One private request. `instructions` are the same bytes for every request of one thought.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Question {
    /// Made from what is asked about and what it now rests on. The same material gives the same key, and a key that is
    /// settled is never asked again. When some of the evidence is withdrawn the key is another one.
    pub key: String,
    pub instructions: String,
    pub input: String,
    pub schema: Json,
}

/// What came out of an answer. Nothing disappears without a word: `left_out` says what was not taken and why.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Offer {
    pub claims: Vec<Claim>,
    pub verdicts: Vec<Verdict>,
    pub left_out: Vec<(Item, String)>,
}

pub trait Thought: Send + Sync {
    /// Stable, lower case. It stands in the step key.
    fn name(&self) -> &str;
    /// Nothing worth asking gives no question. Work that code can settle goes to `settled` and needs no model.
    fn ask(&self, material: &Material, now: Moment) -> Vec<Question>;
    fn settled(&self, _material: &Material, _now: Moment) -> Offer {
        Offer::default()
    }
    /// An item that cannot be read is left out by itself. `Err` only when nothing of the answer can be read.
    fn read(
        &self,
        material: &Material,
        question: &Question,
        answer: &Json,
        now: Moment,
    ) -> Result<Offer, String>;
}

/// What the mind builds on settled statements, in the order that one rests on the other: which
/// names mean the same, what the statements suggest, and the account of each subject. A host
/// and its evaluation register the same ones. [`Period`](super::period::Period) is not among
/// them, because it asks a model about every new statement.
pub fn reflections() -> [Arc<dyn Thought>; 3] {
    [
        Arc::new(super::concept::Concept::default()),
        Arc::new(super::reading::Reading),
        Arc::new(super::page::Page),
    ]
}
