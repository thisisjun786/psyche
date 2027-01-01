// SPDX-License-Identifier: AGPL-3.0-only
//! One request per batch. The host supplies live lines in session order.
//! Only the original snapshot can supply a source or a speaker.
mod batch;
mod calendar;
mod evidence;
mod reply;
mod request;
mod source;
#[cfg(test)]
mod tests;

use super::claim::{Claim, Moment};
use batch::MAX_NEW_LINES;
pub(crate) use batch::grouped_chunks;
pub use batch::{Chunk, chunks};
use psys_types::{CallProfile, Json, Owner};
use serde::Serialize;
use serde_json::Value;
pub use source::ExtractSourceFilter;
pub(crate) use source::{Acts, Lens};

pub struct Model<'a> {
    pub owner: &'a Owner,
    pub profile: &'a CallProfile,
    /// Ask which statements belong to the person rather than the workspace.
    /// Off, the request is the same as without workspaces.
    pub layers: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Unreadable,
    TooManyClaims,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub enum Reason {
    NotNewLine,
    MissingSource,
    InvalidClaim,
    WrongSpeaker,
    /// It says something about the person, but the agent said it.
    PersonFromReply,
    /// The agent only explained or reported. It did, promised or agreed nothing.
    GeneralReply,
}

#[derive(Clone, Debug, Serialize)]
pub struct Dropped {
    pub item: usize,
    pub line: Option<usize>,
    pub reason: Reason,
}

#[derive(Clone, Default, Debug, Serialize)]
pub struct Coverage {
    pub dropped: Vec<Dropped>,
    pub undrawn: Vec<usize>,
}

#[derive(Debug)]
pub struct Formed {
    pub claims: Vec<Claim>,
    pub coverage: Coverage,
}

impl Chunk<'_> {
    /// Read the reply to this chunk's own request. `Engine::read` has already
    /// refused a reply to any other. `layers` is as in the request.
    pub fn read(&self, answer: &Json, layers: bool, learned_at: Moment) -> Result<Formed, Error> {
        let reply: Value = serde_json::from_str(&answer.0).map_err(|_| Error::Unreadable)?;
        let items = reply["claims"].as_array().ok_or(Error::Unreadable)?;
        if reply.as_object().is_none_or(|o| o.len() != 1) {
            return Err(Error::Unreadable);
        }
        // `limit` in the input asks for fewer. The schema allows this many.
        if items.len() > MAX_NEW_LINES {
            return Err(Error::TooManyClaims);
        }
        let mut claims = Vec::new();
        let mut coverage = Coverage {
            undrawn: self.new.clone().map(|i| i + 1).collect(),
            ..Coverage::default()
        };
        for (item, raw) in items.iter().enumerate() {
            let line = raw["line"].as_u64().and_then(|n| usize::try_from(n).ok());
            let result = line
                .and_then(|n| n.checked_sub(1))
                .filter(|&i| self.new.contains(&i) && self.lens.shows(&self.lines[i]))
                .ok_or(Reason::NotNewLine)
                .and_then(|i| self.extract(i, raw, learned_at, layers));
            match result {
                Ok(claim) => {
                    coverage.undrawn.retain(|&n| Some(n) != line);
                    claims.push(claim);
                }
                Err(reason) => coverage.dropped.push(Dropped { item, line, reason }),
            }
        }
        Ok(Formed { claims, coverage })
    }
}
