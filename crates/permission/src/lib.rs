// SPDX-License-Identifier: MIT
#![doc = include_str!("../README.md")]
#![forbid(unsafe_code)]

use psyche_types::{Call, Kind, RunId, SessionKey};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// The host's policy. Return `None` to request a human decision.
pub trait Rules: Send + Sync {
    fn may(&self, who: &SessionKey, call: &Call, said_yes: bool) -> Option<bool>;

    /// A current, explicit grant the host would apply to a new question
    /// for this exact call. Never infer this from a previous approval.
    fn standing_grant(&self, _who: &SessionKey, _call: &Call) -> bool {
        false
    }

    /// Does this invocation independently grant a previously approved,
    /// unstarted action? Interactive hosts ask again by default.
    fn may_resume(&self, _who: &SessionKey, _call: &Call) -> bool {
        false
    }
}

/// The act number and revision are checked separately from the content digest.
pub fn fingerprint(run: RunId, call: &Call) -> [u8; 32] {
    let tag: u8 = match call.act.kind {
        Kind::Outward => 0,
        Kind::Read => 1,
        Kind::Child => 2,
    };
    Sha256::new()
        .chain_update(run.0.to_le_bytes())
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
    pub run: RunId,
    pub id: u64,
    pub rev: u64,
    pub print: [u8; 32],
}

impl Answer {
    pub fn new(session: &SessionKey, run: RunId, call: &Call) -> Self {
        Self {
            session: session.clone(),
            run,
            id: call.act.id,
            rev: call.act.rev,
            print: fingerprint(run, call),
        }
    }
}

#[derive(Debug)]
pub struct Allowed {
    gate: u64,
    said_yes: bool,
    session: SessionKey,
    run: RunId,
    call: Call,
}

impl Allowed {
    pub fn gate(&self) -> u64 {
        self.gate
    }
    pub fn session(&self) -> &SessionKey {
        &self.session
    }
    pub fn run(&self) -> RunId {
        self.run
    }
    pub fn call(&self) -> &Call {
        &self.call
    }
}

#[derive(Debug)]
pub enum Decision {
    Allowed(Allowed),
    Denied,
    Ask,
}

#[derive(Clone)]
pub struct Gate {
    id: u64,
    rules: Arc<dyn Rules>,
}

impl Gate {
    pub fn new(rules: Box<dyn Rules>) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = NEXT
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .expect("gate identifiers exhausted");
        Self {
            id,
            rules: rules.into(),
        }
    }

    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn may_resume(&self, who: &SessionKey, call: &Call) -> bool {
        self.rules.may_resume(who, call)
    }

    /// The adapter consumes the single-use token before it has a worker.
    /// Keep a read-only check on the original decision until release.
    pub fn recheck(
        &self,
        token: &Allowed,
        parent: Option<&SessionKey>,
    ) -> impl Fn() -> bool + use<> {
        let gate = self.clone();
        let same_gate = self.id == token.gate;
        let who = token.session.clone();
        let call = token.call.clone();
        let said_yes = token.said_yes;
        let parent = parent.cloned();
        move || {
            same_gate
                && match &parent {
                    Some(parent) => gate.child_policy(parent, &who, &call),
                    None => gate.rules.may(&who, &call, said_yes),
                } == Some(true)
        }
    }

    // A child's decision never borrows a prior approval of another act.
    fn child_policy(&self, parent: &SessionKey, child: &SessionKey, call: &Call) -> Option<bool> {
        if parent == child
            || parent.owner != child.owner
            || call.act.kind == Kind::Child
            || !self.rules.may(child, call, false)?
        {
            return Some(false);
        }
        match self.rules.may(parent, call, false) {
            None if self.rules.standing_grant(parent, call) => self.rules.may(parent, call, true),
            other => other,
        }
    }

    pub fn decide_child(
        &self,
        parent: &SessionKey,
        child: &SessionKey,
        run: RunId,
        call: Call,
    ) -> Decision {
        let decision = self.child_policy(parent, child, &call);
        self.verdict(child, run, call, false, decision)
    }

    pub fn decide(
        &self,
        who: &SessionKey,
        run: RunId,
        call: Call,
        answer: Option<&Answer>,
    ) -> Decision {
        let said_yes = answer.is_some_and(|a| {
            a.session == *who
                && a.run == run
                && a.id == call.act.id
                && a.rev == call.act.rev
                && a.print == fingerprint(run, &call)
        });
        let decision = self.rules.may(who, &call, said_yes);
        self.verdict(who, run, call, said_yes, decision)
    }

    fn verdict(
        &self,
        who: &SessionKey,
        run: RunId,
        call: Call,
        said_yes: bool,
        decision: Option<bool>,
    ) -> Decision {
        match decision {
            Some(true) => Decision::Allowed(Allowed {
                gate: self.id,
                said_yes,
                session: who.clone(),
                run,
                call,
            }),
            Some(false) => Decision::Denied,
            None => Decision::Ask,
        }
    }
}
