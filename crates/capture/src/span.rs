// SPDX-License-Identifier: AGPL-3.0-only
//! Stretches of time.
use psys_types::At;

/// From the first moment up to the last. Both are the same for a single moment.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Span {
    pub from: At,
    pub until: At,
}

impl Span {
    #[must_use]
    pub const fn new(from: At, until: At) -> Self {
        Self { from, until }
    }

    /// A single moment.
    #[must_use]
    pub const fn at(moment: At) -> Self {
        Self::new(moment, moment)
    }
}

/// The parts of `asked` that `spans` cover, in order. Parts that touch are one.
#[must_use]
pub fn covered(asked: Span, mut spans: Vec<Span>) -> Vec<Span> {
    spans.sort_unstable();
    let mut parts: Vec<Span> = Vec::new();
    for span in spans {
        let (from, until) = (span.from.max(asked.from), span.until.min(asked.until));
        if from >= until {
            continue;
        }
        match parts.last_mut() {
            Some(last) if from <= last.until => last.until = last.until.max(until),
            _ => parts.push(Span::new(from, until)),
        }
    }
    parts
}

/// The parts of `asked` that are missing in the answer of [`covered`].
#[must_use]
pub fn missed(asked: Span, covered: &[Span]) -> Vec<Span> {
    let mut from = asked.from;
    let mut gaps = Vec::new();
    for part in covered.iter().chain([&Span::at(asked.until)]) {
        if from < part.from {
            gaps.push(Span::new(from, part.from));
        }
        from = part.until;
    }
    gaps
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn span(from: u64, until: u64) -> Span {
        Span::new(At(from), At(until))
    }

    #[test]
    fn a_quiet_hour_is_covered_and_an_hour_without_the_device_is_missed() {
        let day = span(0, 24);
        let parts = covered(day, vec![span(20, 30), span(3, 5), span(5, 8), span(4, 6)]);
        assert_eq!(parts, [span(3, 8), span(20, 24)]);
        assert_eq!(missed(day, &parts), [span(0, 3), span(8, 20)]);
        assert_eq!(missed(day, &[]), [day]);
        assert_eq!(missed(day, &[day]), []);
    }

    proptest! {
        #[test]
        fn every_moment_is_either_covered_or_missed(
            asked in (0u64..40, 0u64..40),
            spans in prop::collection::vec((0u64..40, 0u64..40), 0..8),
        ) {
            let order = |(a, b): (u64, u64)| span(a.min(b), a.max(b));
            let asked = order(asked);
            let spans: Vec<_> = spans.into_iter().map(order).collect();
            let parts = covered(asked, spans.clone());
            let gaps = missed(asked, &parts);
            let has = |list: &[Span], at| list.iter().filter(|s| s.from <= at && at < s.until).count();
            for at in (asked.from.0..asked.until.0).map(At) {
                prop_assert_eq!(has(&parts, at), usize::from(has(&spans, at) > 0));
                prop_assert_eq!(has(&parts, at) + has(&gaps, at), 1);
            }
        }
    }
}
