// SPDX-License-Identifier: AGPL-3.0-only
#![doc = include_str!("../README.md")]
#![forbid(unsafe_code)]

use psys_types::{Call, Kind, RunId, SessionKey};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// The host's policy. Return `None` to request a human decision.
pub trait Rules: Send + Sync {
    fn may(&self, who: &SessionKey, call: &Call, said_yes: bool) -> Option<bool>;

    /// Judge one call of a program that the model of its parent session wrote.
    /// The program has no authority of its own: the parent's rules decide about
    /// the call as well. By default it may do what a delegated child may.
    fn may_program(&self, who: &SessionKey, call: &Call) -> Option<bool> {
        self.may(who, call, false)
    }

    /// The host identifies acts in the person's name from its trusted tool
    /// contract. Only the person's answer to this final draft can allow one.
    fn in_persons_name(&self, _who: &SessionKey, _call: &Call) -> bool {
        false
    }

    /// A current, explicit grant the host would apply to a new question
    /// for this exact call. Never infer this from a previous approval.
    fn standing_grant(&self, _who: &SessionKey, _call: &Call) -> bool {
        false
    }

    /// Whether the parent's own rights cover this call of its child. A host that
    /// binds a child to a place of its own, such as a disposable copy, can judge
    /// the call by what it does there. By default the parent could make it itself.
    fn may_lend(&self, parent: &SessionKey, _child: &SessionKey, call: &Call) -> Option<bool> {
        match self.may(parent, call, false) {
            None if self.standing_grant(parent, call) => self.may(parent, call, true),
            other => other,
        }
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Consent {
    Policy,
    Confirmed,
    Renewed,
}

#[derive(Debug)]
pub struct Allowed {
    gate: u64,
    consent: Consent,
    /// A program proposed the call.
    program: bool,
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
        !self.rules.in_persons_name(who, call) && self.rules.may_resume(who, call)
    }

    /// The caller must first verify the prior approval in the journal.
    /// A new standing grant can lapse before the worker is released.
    pub fn resume(&self, who: &SessionKey, run: RunId, call: Call) -> Decision {
        let policy = self.policy(who, &call, Consent::Renewed);
        self.verdict(who, run, call, Consent::Renewed, policy)
    }

    fn policy(&self, who: &SessionKey, call: &Call, consent: Consent) -> Option<bool> {
        let valid = match consent {
            Consent::Confirmed => true,
            Consent::Policy => !self.rules.in_persons_name(who, call),
            Consent::Renewed => self.may_resume(who, call),
        };
        match self
            .rules
            .may(who, call, valid && consent != Consent::Policy)
        {
            Some(true) if !valid => None,
            other => other,
        }
    }

    /// The adapter consumes the single-use token before it has a worker.
    /// Compare the worker's immutable final draft against the original grant.
    /// A personal delivery must supply the draft again at release.
    pub fn recheck(
        &self,
        token: &Allowed,
        parent: Option<&SessionKey>,
    ) -> impl Fn(Option<&Call>) -> bool + use<> {
        let gate = self.clone();
        let same_gate = self.id == token.gate;
        let who = token.session.clone();
        let call = token.call.clone();
        let (consent, program) = (token.consent, token.program);
        let parent = parent.cloned();
        move |prepared| {
            let exact = match prepared {
                Some(actual) => actual == &call,
                None => !gate.rules.in_persons_name(&who, &call),
            };
            same_gate
                && exact
                && match &parent {
                    Some(parent) => gate.child_policy(parent, &who, &call, consent, program),
                    None => gate.policy(&who, &call, consent),
                } == Some(true)
        }
    }

    // A child's decision never borrows a prior approval of another act.
    fn child_policy(
        &self,
        parent: &SessionKey,
        child: &SessionKey,
        call: &Call,
        consent: Consent,
        program: bool,
    ) -> Option<bool> {
        let own = || match program {
            true => self.rules.may_program(child, call),
            false => self.rules.may(child, call, false),
        };
        if parent == child
            || parent.owner != child.owner
            || call.act.kind == Kind::Child
            || self.rules.in_persons_name(parent, call)
            || self.rules.in_persons_name(child, call)
            || (consent == Consent::Renewed && !self.may_resume(child, call))
            || !own()?
        {
            return Some(false);
        }
        self.rules.may_lend(parent, child, call)
    }

    /// A recovered child needs both a current resume grant and ordinary
    /// delegated permission. A human answer cannot substitute for either.
    pub fn resume_child(
        &self,
        parent: &SessionKey,
        child: &SessionKey,
        run: RunId,
        call: Call,
    ) -> Decision {
        let decision = self.child_policy(parent, child, &call, Consent::Renewed, false);
        self.verdict(child, run, call, Consent::Renewed, decision)
    }

    pub fn decide_child(
        &self,
        parent: &SessionKey,
        child: &SessionKey,
        run: RunId,
        call: Call,
    ) -> Decision {
        let decision = self.child_policy(parent, child, &call, Consent::Policy, false);
        self.verdict(child, run, call, Consent::Policy, decision)
    }

    /// Judge a call of a program. The caller knows that `child` runs one, which
    /// no name or call can claim.
    pub fn decide_program(
        &self,
        parent: &SessionKey,
        child: &SessionKey,
        run: RunId,
        call: Call,
    ) -> Decision {
        let decision = self.child_policy(parent, child, &call, Consent::Policy, true);
        match self.verdict(child, run, call, Consent::Policy, decision) {
            Decision::Allowed(token) => Decision::Allowed(Allowed {
                program: true,
                ..token
            }),
            other => other,
        }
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
        let consent = if said_yes {
            Consent::Confirmed
        } else {
            Consent::Policy
        };
        let decision = self.policy(who, &call, consent);
        // A stale answer must never silently fall back to a blanket grant.
        if answer.is_some() && !said_yes && decision == Some(true) {
            return Decision::Ask;
        }
        self.verdict(who, run, call, consent, decision)
    }

    fn verdict(
        &self,
        who: &SessionKey,
        run: RunId,
        call: Call,
        consent: Consent,
        decision: Option<bool>,
    ) -> Decision {
        match decision {
            Some(true) => Decision::Allowed(Allowed {
                gate: self.id,
                consent,
                program: false,
                session: who.clone(),
                run,
                call,
            }),
            Some(false) => Decision::Denied,
            None => Decision::Ask,
        }
    }
}

#[cfg(test)]
mod tests;
