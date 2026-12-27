// SPDX-License-Identifier: MIT
use super::{Body, Claim, Document, Index, Item, Moment, Scope, Span, Standing, Why};

// Inclusive millisecond endpoints let a point at i64::MAX participate too.
#[derive(Clone, Copy)]
pub(super) struct Interval {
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

    fn point(t: Moment) -> Self {
        Self {
            start: t.0,
            last: t.0,
        }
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

    pub(super) fn visible(&self, doc: &Document, scope: Scope) -> Option<Interval> {
        let interval = match &doc.body {
            Body::Line(line) => {
                if scope.known_by.is_some_and(|at| line.at > at) {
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
                let state = self.state(*seq, claim, scope.known_by);
                if !scope.replaced && state.successor.is_some() {
                    return None;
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
