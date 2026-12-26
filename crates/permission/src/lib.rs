// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
#![doc = include_str!("../README.md")]
#![forbid(unsafe_code)]

use psyche_types::{Call, Kind, SessionKey};
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicU64, Ordering};

/// The host's policy. Return `None` to request a human decision.
pub trait Rules {
    fn may(&self, who: &SessionKey, call: &Call, said_yes: bool) -> Option<bool>;
}

/// The act number and revision are checked separately from the content digest.
pub fn fingerprint(call: &Call) -> [u8; 32] {
    let tag: u8 = match call.act.kind {
        Kind::Outward => 0,
        Kind::Read => 1,
        Kind::Child => 2,
    };
    Sha256::new()
        .chain_update([tag])
        .chain_update((call.tool.len() as u64).to_le_bytes())
        .chain_update(call.tool.as_bytes())
        .chain_update(call.args.as_bytes())
        .finalize()
        .into()
}

/// A positive answer from a trusted prompt or its persisted record.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Answer {
    pub session: SessionKey,
    pub id: u64,
    pub rev: u64,
    pub print: [u8; 32],
}

impl Answer {
    pub fn new(session: &SessionKey, call: &Call) -> Self {
        Self {
            session: session.clone(),
            id: call.act.id,
            rev: call.act.rev,
            print: fingerprint(call),
        }
    }
}

#[derive(Debug)]
pub struct Allowed {
    gate: u64,
    session: SessionKey,
    call: Call,
}

impl Allowed {
    pub fn gate(&self) -> u64 { self.gate }
    pub fn session(&self) -> &SessionKey { &self.session }
    pub fn call(&self) -> &Call { &self.call }
}

#[derive(Debug)]
pub enum Decision {
    Allowed(Allowed),
    Denied,
    Ask,
}

pub struct Gate {
    id: u64,
    rules: Box<dyn Rules>,
}

impl Gate {
    pub fn new(rules: Box<dyn Rules>) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = NEXT.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .expect("gate identifiers exhausted");
        Self { id, rules }
    }

    pub fn id(&self) -> u64 { self.id }

    pub fn decide(&self, who: &SessionKey, call: Call, answer: Option<&Answer>) -> Decision {
        let said_yes = answer.is_some_and(|a| {
            a.session == *who && a.id == call.act.id && a.rev == call.act.rev
                && a.print == fingerprint(&call)
        });
        match self.rules.may(who, &call, said_yes) {
            Some(true) => Decision::Allowed(Allowed { gate: self.id, session: who.clone(), call }),
            Some(false) => Decision::Denied,
            None => Decision::Ask,
        }
    }
}
