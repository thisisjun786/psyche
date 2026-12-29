// SPDX-License-Identifier: AGPL-3.0-only
//! Host-selected capabilities on a shared receipt stream. A proposed kind
//! never selects its own writer. The host owns original lines.
use super::{
    claim::{Claim, Kind as ClaimKind, Verdict},
    engine::{NAME, kind},
    hypothesis::Method,
};
use psyche_outlets::{
    At, Owner,
    commit::{
        Claim as Lease, Claimed, Commit, Committed, Proposal, Refusal, Step, Unsure,
        WriteAuthority, Writer,
    },
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Past,
    Present,
    Future,
}

/// Method records have no representation as searchable claims.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Fact,
    Memory,
    Method,
}

impl Kind {
    fn of(step: &Step, p: &Proposal) -> Option<Self> {
        match p.kind.as_str() {
            kind::CLAIM => {
                let c: Claim = serde_json::from_str(&p.body.0).ok()?;
                if c.rests_on() != p.made_from || p.made_from.is_empty() {
                    return None;
                }
                Some(match c.kind {
                    ClaimKind::Fact | ClaimKind::Event => Self::Fact,
                    _ => Self::Memory,
                })
            }
            kind::VERDICT => {
                let v: Verdict = serde_json::from_str(&p.body.0).ok()?;
                (v.rests_on() == p.made_from).then_some(Self::Memory)
            }
            _ if super::engine::valid_metadata(step, p) => Some(Self::Memory),
            kind::METHOD => Method::decode(p).map(|_| Self::Method),
            _ => None,
        }
    }
}

impl Role {
    pub fn writer<'a>(self, seat: &'a dyn Commit, owner: &'a Owner) -> Writer<'a, Self> {
        Writer::new(seat, owner, self)
    }
}

impl WriteAuthority for Role {
    fn permits_step(&self, step: &Step) -> bool {
        if step.engine != NAME || step.seen.is_none() {
            return false;
        }
        let Some((action, rest)) = step.key.0.split_once('/') else {
            return false;
        };
        match self {
            Self::Past => {
                matches!(
                    action,
                    "form" | "check" | "think" | "turn" | "compare" | "deduce" | "induce"
                ) && !rest.starts_with("edit:")
            }
            Self::Present => false,
            Self::Future => {
                action == "method"
                    && !step.basis.is_empty()
                    && step
                        .basis
                        .iter()
                        .all(|s| s.id.starts_with("record:") && s.revision == 1)
            }
        }
    }

    fn permits_batch(&self, step: &Step, rows: &[Proposal]) -> bool {
        match self {
            Self::Past if super::engine::peer::is_step(step) => {
                super::engine::peer::permits(step, rows)
            }
            Self::Past => rows.iter().all(|p| {
                matches!(Kind::of(step, p), Some(Kind::Fact | Kind::Memory))
                    && p.made_from.iter().all(|r| step.basis.contains(r))
            }),
            Self::Present => false,
            Self::Future => {
                !rows.is_empty()
                    && rows.iter().all(|p| {
                        Kind::of(step, p) == Some(Kind::Method)
                            && p.made_from.iter().all(|r| step.basis.contains(r))
                    })
            }
        }
    }
}

// An extraction observes immutable lines. Questions within a frozen turn
// observe the same material. Neither can refresh across an editor's receipt.
fn independent(key: &str, other: &str) -> bool {
    let extraction = |k: &str| k.starts_with("form/1/") || k.starts_with("check/2/");
    if extraction(key) && extraction(other) {
        return true;
    }
    if key.starts_with("think/1/") && key.contains("/question/") {
        return key
            .rsplit_once('/')
            .zip(other.rsplit_once('/'))
            .is_some_and(|((a, _), (b, _))| a == b);
    }
    key.starts_with("turn/2/") && other.starts_with("turn/2/")
}

/// Publish a parallel worker's result. Refresh the lease only across
/// independent receipts. Any edit, unknown step, source change or stop
/// requires a fresh selection. The seat compares the new cursor atomically.
pub async fn publish_past(
    seat: &dyn Commit,
    lease: Lease,
    rows: Vec<Proposal>,
    now: At,
    hold_ms: u64,
    max_tries: u8,
) -> Result<Committed, Unsure> {
    let mut step = lease.step().clone();
    let owner = step.owner.clone();
    let writer = Role::Past.writer(seat, &owner);
    let Some(mut through) = step.seen.filter(|_| Role::Past.permits_step(&step)) else {
        return Ok(Committed::Refused(Refusal::NotAllowed));
    };
    loop {
        let page = seat.done(NAME, &owner, through, 256).await?;
        for (seq, key) in &page {
            if key == &step.key {
                return writer.commit(lease, rows).await;
            }
            if *seq <= through || !independent(&step.key.0, &key.0) {
                seat.release(lease).await?;
                return Ok(Committed::Refused(Refusal::Changed));
            }
            through = *seq;
        }
        if page.len() < 256 {
            break;
        }
    }
    if Some(through) == step.seen {
        return writer.commit(lease, rows).await;
    }
    let generation = lease.generation();
    seat.release(lease).await?;
    step.seen = Some(through);
    match writer.claim(step, now, hold_ms, max_tries).await? {
        Claimed::Yours(current) if current.generation() == generation => {
            writer.commit(current, rows).await
        }
        Claimed::Yours(current) | Claimed::GiveUp(current) => {
            seat.release(current).await?;
            Ok(Committed::Refused(Refusal::Changed))
        }
        Claimed::No(reason) => Ok(Committed::Refused(reason)),
        // A peer completed the step after release. There is no lease or
        // receipt here to replay. Discard our output and select again.
        Claimed::Already => Ok(Committed::Refused(Refusal::Changed)),
        Claimed::Held(_) => Ok(Committed::Refused(Refusal::NotHeld)),
    }
}
