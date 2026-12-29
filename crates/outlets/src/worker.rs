// SPDX-License-Identifier: AGPL-3.0-only
//! Product-independent external work. Only the opaque launch ID crosses
//! the process boundary. Session and act identity stay on the host.
use psyche_types::{Act, RunId, SessionKey};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Protocol {
    JsonLines,
    /// One session/prompt request, session/update notifications and a result.
    JsonRpc,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Progress {
    pub session: SessionKey,
    pub run: RunId,
    pub act: Act,
    pub id: String,
    pub percent: u8,
}

/// A proposed text file. A core decides whether to publish verified bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Artifact {
    pub path: String,
    pub text: String,
}
