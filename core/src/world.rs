//! World domain: agents.

pub mod agent;
pub mod assignments;
#[path = "../../crates/world/src/world/character.rs"]
pub mod character;
#[path = "../../crates/world/src/world/encounters.rs"]
pub mod encounters;
#[path = "../../crates/world/src/world/events.rs"]
pub mod events;
pub(crate) mod folders;
#[path = "../../crates/world/src/world/models.rs"]
pub mod models;
pub(crate) mod others;
pub mod read;
pub mod responsibilities;
#[path = "../../crates/world/src/world/runner.rs"]
pub mod runner;
#[path = "../../crates/world/src/world/switch.rs"]
pub mod switch;
#[path = "../../crates/world/src/world/whereabouts.rs"]
pub mod whereabouts;
