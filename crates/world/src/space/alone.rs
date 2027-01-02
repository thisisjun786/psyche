// SPDX-License-Identifier: AGPL-3.0-only
//! The other side of the gate in decision 0012: one strong model with all of the evidence. A
//! core compares its answers with those of a room at the same cost. Both are read by the same
//! code, and nothing here is recorded.
use super::{
    Advice, Matter, Reality,
    ask::{self, AGAIN, ALONE},
};
use psys_outlets::{
    Owner,
    run::{CallKind, CallProfile, Private, WorkerError},
};
use serde_json::json;

/// Asks for an answer, or with `earlier` for a better one while there is something left to spend.
pub fn alone(
    owner: &Owner,
    matter: &Matter,
    earlier: Option<&Advice>,
    profile: &CallProfile,
    call: CallKind,
) -> Private {
    let mut input = matter.shown(None);
    let mut task = ALONE.to_owned();
    if let Some(earlier) = earlier {
        input["draft"] = json!(earlier);
        task = format!("{task} {AGAIN}");
    }
    let request = ask::Request {
        name: "space_alone",
        agent: None,
        voice: None,
        task: &task,
        points: true,
        talk: false,
        schema: ask::comparison(),
        input,
        files: matter.files(None),
    };
    ask::run(owner, Reality::Real, profile, call, request)
}

/// Reads the answer and looks up its quotes as for a room.
///
/// # Errors
/// Says why the answer cannot be used.
pub fn read_alone(matter: &Matter, answer: &str) -> Result<Advice, WorkerError> {
    Advice::read(matter, answer)
}
