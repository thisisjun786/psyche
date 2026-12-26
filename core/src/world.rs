//! World domain: agents.

pub mod agent;
pub mod assignments;
#[path = "../../world-engine/src/world/character.rs"]
pub mod character;
#[path = "../../world-engine/src/world/encounters.rs"]
pub mod encounters;
#[path = "../../world-engine/src/world/events.rs"]
pub mod events;
pub(crate) mod folders;
#[path = "../../world-engine/src/world/models.rs"]
pub mod models;
pub(crate) mod others;
pub mod read;
pub mod responsibilities;
#[path = "../../world-engine/src/world/runner.rs"]
pub mod runner;
#[path = "../../world-engine/src/world/switch.rs"]
pub mod switch;
#[path = "../../world-engine/src/world/whereabouts.rs"]
pub mod whereabouts;
