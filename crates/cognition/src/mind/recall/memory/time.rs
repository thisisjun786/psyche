// SPDX-License-Identifier: AGPL-3.0-only
use super::{Body, Claim, Document, Index, Item, Moment, Scope, Span, Standing, Why};

use crate::mind::{claim::RevisionState, ports::Edition};

// Inclusive millisecond endpoints let a point at i64::MAX participate too.
#[derive(Clone, Copy)]
pub(in crate::mind) struct Interval {
    pub start: i64,
    pub last: i64,
}

impl Interval {
    pub fn span(span: Span) -> Option<Self> {
        let start = span.from.map_or(i64::MIN, |t| t.0);
        let last = match span.to {
            Some(t) => t.0.checked_sub(1)?,
            None => i64::MAX,
        };
        (start <= last).then_some(Self { start, last })
    }

    pub fn point(t: Moment) -> Self {
        Self {
            start: t.0,
            last: t.0,
        }
    }

    pub fn closeness(self, other: Self) -> f32 {
        (1.0 / (1.0 + self.distance(other) as f64)) as f32
    }

    pub fn distance(self, other: Self) -> u64 {
        let start = self.start.max(other.start);
        let last = self.last.min(other.last);
        if start > last {
            start.abs_diff(last)
        } else {
            0
        }
    }
}

pub(super) struct State {
    pub held: Span,
    pub successor: Option<u64>,
}

impl Index {
    // Never write a replacement's end into the stored claim. A withdrawal or
    // a knowledge cutoff can remove that edge from the visible history.
    pub(super) fn state(&self, seq: u64, claim: &Claim, cutoff: Option<Moment>) -> State {
        let mut state = State {
            held: claim.held,
            successor: None,
        };
        for edge in self.standing(seq, cutoff) {
            if edge.earlier != seq {
                continue;
            }
            let Standing::Replaces(why) = edge.standing else {
                continue;
            };
            let next = edge.later;
            state.successor = Some(state.successor.map_or(next, |old| old.min(next)));
            match why {
                Why::Changed | Why::Ended => {
                    if let Some(end) = edge.boundary {
                        state.held.to = Some(state.held.to.map_or(end, |old| old.min(end)));
                    }
                }
                Why::Corrected | Why::Reread => {}
            }
        }
        state
    }

    // An edit supersedes the working copy, but not the last approval.
    // Walk across intermediate edits until the approval itself is superseded.
    fn approved(&self, id: u64, cutoff: Option<Moment>) -> bool {
        let mut pending = vec![id];
        let mut seen = std::collections::HashSet::new();
        while let Some(current) = pending.pop() {
            if !seen.insert(current) {
                continue;
            }
            for e in self
                .standing(current, cutoff)
                .filter(|e| e.earlier == current)
            {
                let Standing::Replaces(why) = e.standing else {
                    continue;
                };
                if e.later == id {
                    continue;
                }
                // A hidden edit is not a visible decision, but a later public
                // approval can still retire this edition through that edit.
                pending.push(e.later);
                if self.hidden.contains(&e.later) {
                    continue;
                }
                if (current == id && matches!(why, Why::Corrected | Why::Ended))
                    || self
                        .claim(e.later)
                        .is_some_and(|c| c.revision_state == Some(RevisionState::Approved))
                {
                    return false;
                }
            }
        }
        true
    }

    pub(super) fn visible(&self, doc: &Document, scope: Scope) -> Option<Interval> {
        let interval = match &doc.body {
            Body::Line(line) => {
                if scope.edition.is_some() && !scope.stated
                    || self.hidden_line(&line.source)
                    || scope.known_by.is_some_and(|at| line.at > at)
                {
                    return None;
                }
                Interval::point(line.at)
            }
            Body::Claim(claim) => {
                if scope.known_by.is_some_and(|at| claim.learned_at > at) {
                    return None;
                }
                let Item::Claim(seq) = &doc.item else {
                    return None;
                };
                if self.hidden.contains(seq) {
                    return None;
                }
                let mut state = self.state(*seq, claim, scope.known_by);
                if scope.stated {
                    state.successor = None;
                    let ended = state.held != claim.held;
                    state.held = if ended && claim.held == Span::default() {
                        Span {
                            from: None,
                            to: Some(Moment(i64::MAX)),
                        }
                    } else {
                        claim.held
                    };
                }
                match scope.edition.filter(|_| !scope.stated) {
                    Some(Edition::Approved) => {
                        if claim.revision_state != Some(RevisionState::Approved)
                            || !self.approved(*seq, scope.known_by)
                        {
                            return None;
                        }
                        state.held = claim.held;
                    }
                    Some(Edition::Latest)
                        if claim.revision_state.is_none()
                            || state.successor.is_some()
                            || self.standing(*seq, scope.known_by).any(|edge| {
                                edge.standing == Standing::Undecided
                                    && !self.hidden.contains(&edge.peer(*seq))
                            }) =>
                    {
                        return None;
                    }
                    None if !scope.replaced && state.successor.is_some() => return None,
                    _ => {}
                }
                if state.held == Span::default() {
                    Interval::point(claim.said_at.unwrap_or(claim.learned_at))
                } else {
                    Interval::span(state.held)?
                }
            }
        };
        if let Some(window) = scope.within
            && interval.distance(Interval::span(window)?) != 0
        {
            return None;
        }
        Some(interval)
    }
}
