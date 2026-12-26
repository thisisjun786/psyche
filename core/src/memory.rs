//! Memory domain: pages, briefings, collector intake, linking, refinement, and sources.

pub(crate) mod admission;
#[path = "../../crates/cognition/src/memory/ask.rs"]
pub mod ask;
#[path = "../../crates/cognition/src/memory/bonds.rs"]
pub mod bonds;
pub mod briefing;
pub(crate) mod corrections;
pub mod exclusion;
#[path = "../../crates/cognition/src/memory/expand.rs"]
pub mod expand;
pub mod feed;
pub mod forget;
#[path = "../../crates/cognition/src/memory/friendships.rs"]
pub mod friendships;
#[path = "../../crates/cognition/src/memory/habits.rs"]
pub mod habits;
pub mod impact;
#[path = "../../crates/cognition/src/memory/inner.rs"]
pub mod inner;
#[path = "../../crates/cognition/src/memory/inner_deriver.rs"]
pub mod inner_deriver;
#[path = "../../crates/cognition/src/memory/interpretations.rs"]
pub mod interpretations;
pub mod keep;
#[path = "../../crates/cognition/src/memory/learn.rs"]
pub mod learn;
pub(crate) mod lines;
pub(crate) mod mail_period;
pub mod milestones;
#[path = "../../crates/cognition/src/memory/notebook.rs"]
pub(crate) mod notebook;
pub use lina_cognition::ontology;
pub(crate) mod own_words;
pub mod pages;
pub mod people;
pub mod reads;
#[path = "../../crates/cognition/src/memory/recall.rs"]
pub(crate) mod recall;
#[path = "../../crates/cognition/src/memory/reembed.rs"]
pub mod reembed;
#[path = "../../crates/cognition/src/memory/refine.rs"]
pub(crate) mod refine;
#[path = "../../crates/cognition/src/memory/relationship.rs"]
pub(crate) mod relationship;
#[cfg(feature = "test-tools")]
pub use refine::{
    Refiner,
    consolidate::Consolidate,
    extract::{Extract, Outcome as ExtractionOutcome},
    peer::{Outcome as PeerOutcome, Peer},
    person::{Outcome as PersonOutcome, Person},
    promote::Promote,
    summary::Summary,
};
#[path = "../../crates/cognition/src/memory/rhythm.rs"]
pub mod rhythm;
pub mod routine_outputs;
pub(crate) mod source_times;
pub(crate) mod sources;
#[path = "../../crates/cognition/src/memory/style.rs"]
pub mod style;
#[path = "../../crates/cognition/src/memory/summaries.rs"]
pub(crate) mod summaries;
#[path = "../../crates/cognition/src/memory/tastes.rs"]
pub mod tastes;
pub mod terms;
#[path = "../../crates/cognition/src/memory/trust.rs"]
pub mod trust;
