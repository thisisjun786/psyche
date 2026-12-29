// SPDX-License-Identifier: AGPL-3.0-only
//! One request per batch. The host supplies live lines in session order.
//! Only the original snapshot can supply a source or a speaker.
mod batch;
mod calendar;
mod evidence;
mod request;
#[cfg(test)]
mod tests;

use super::claim::{Claim, Moment};
pub(crate) use batch::grouped_chunks;
pub use batch::{Chunk, chunks};
use psyche_types::{Asked, CallProfile, Owner};
use serde::Serialize;
use serde_json::Value;

pub struct Model<'a> {
    pub owner: &'a Owner,
    /// A reply is read only against the settings its request was made with.
    pub profile: &'a CallProfile,
    /// Ask which statements belong to the person rather than the workspace.
    /// Off, the request is the same as without workspaces.
    pub layers: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    WrongRequest,
    Unreadable,
    TooManyClaims,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub enum Reason {
    NotNewLine,
    MissingSource,
    InvalidClaim,
    WrongSpeaker,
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
    pub fn read(
        &self,
        model: &Model<'_>,
        asked: &Asked<'_>,
        learned_at: Moment,
    ) -> Result<Formed, Error> {
        if asked.run != &self.request(model) {
            return Err(Error::WrongRequest);
        }
        let reply: Value = serde_json::from_str(&asked.answer.0).map_err(|_| Error::Unreadable)?;
        let items = reply["claims"].as_array().ok_or(Error::Unreadable)?;
        if reply.as_object().is_none_or(|o| o.len() != 1) {
            return Err(Error::Unreadable);
        }
        if items.len() > self.claim_limit() {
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
                .filter(|i| self.new.contains(i))
                .ok_or(Reason::NotNewLine)
                .and_then(|i| self.extract(i, raw, learned_at, model.layers));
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
