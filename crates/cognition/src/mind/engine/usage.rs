// SPDX-License-Identifier: AGPL-3.0-only
//! Per-owner accounting. Supply one final usage or receipt per send, never both.
use psys_outlets::model::{Receipt, Usage};
use std::collections::BTreeMap;

/// Number of attempts missing each provider count. Reported zeros are present.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Missing {
    /// Plain input.
    pub input: u64,
    /// Input written to cache.
    pub cache_write: u64,
    /// Input read from cache.
    pub cache_read: u64,
    /// Generated tokens.
    pub output: u64,
}

/// Reported tokens for one talk and step kind. Counters saturate at their maximum.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Totals {
    /// One per supplied observation, including rejected receipts.
    pub attempts: u64,
    /// Plain input plus cache writes.
    pub new: u64,
    /// Cache reads.
    pub cached: u64,
    /// Output tokens.
    pub answered: u64,
    /// Unreported counts on non-rejected attempts.
    pub missing: Missing,
}

fn add(total: &mut u64, missing: &mut u64, count: Option<u64>) {
    match count {
        Some(n) => *total = total.saturating_add(n),
        None => *missing = missing.saturating_add(1),
    }
}

/// The host assigns talks. Only the part of the step key before `/` is retained.
#[derive(Debug, Default)]
pub struct Tally(BTreeMap<(String, String), Totals>);

impl Tally {
    fn attempt(&mut self, talk: &str, step: &str) -> &mut Totals {
        let kind = step.split_once('/').map_or(step, |(kind, _)| kind);
        let row = self.0.entry((talk.into(), kind.into())).or_default();
        row.attempts = row.attempts.saturating_add(1);
        row
    }

    /// Record a single attempt from the host's usage list.
    pub fn usage(&mut self, talk: &str, step: &str, usage: &Usage) {
        let row = self.attempt(talk, step);
        add(&mut row.new, &mut row.missing.input, usage.input);
        add(
            &mut row.new,
            &mut row.missing.cache_write,
            usage.cache_write,
        );
        add(
            &mut row.cached,
            &mut row.missing.cache_read,
            usage.cache_read,
        );
        add(&mut row.answered, &mut row.missing.output, usage.output);
    }

    /// A rejected send counts as an attempt only. Its counts are diagnostic.
    pub fn receipt(&mut self, talk: &str, step: &str, receipt: &Receipt) {
        if receipt.rejected {
            self.attempt(talk, step);
            return;
        }
        let usage = Usage {
            input: receipt.plain,
            cache_write: receipt.written,
            cache_read: receipt.read,
            output: receipt.output,
            ..Usage::default()
        };
        self.usage(talk, step, &usage);
    }

    /// Iterate in talk order, then step kind order.
    pub fn rows(&self) -> impl Iterator<Item = (&str, &str, &Totals)> {
        self.0
            .iter()
            .map(|((talk, kind), row)| (talk.as_str(), kind.as_str(), row))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use psys_outlets::model::Format;

    #[test]
    fn chunks_share_a_kind_but_talks_and_kinds_stay_separate() {
        let mut tally = Tally::default();
        let usage = Usage {
            input: Some(7),
            cache_write: Some(3),
            cache_read: Some(11),
            output: Some(2),
            ..Usage::default()
        };
        tally.usage("b", "form/v1/s/1/0", &usage);
        tally.usage("a", "form/v1/s/1/0", &usage);
        tally.usage("a", "check/v1/hash", &Usage::default());
        tally.usage(
            "a",
            "form/v1/s/1/1",
            &Usage {
                input: Some(5),
                cache_read: Some(0),
                ..Usage::default()
            },
        );

        let rows: Vec<_> = tally
            .rows()
            .map(|(talk, kind, row)| (talk, kind, *row))
            .collect();
        assert_eq!(
            rows,
            [
                (
                    "a",
                    "check",
                    Totals {
                        attempts: 1,
                        missing: Missing {
                            input: 1,
                            cache_write: 1,
                            cache_read: 1,
                            output: 1
                        },
                        ..Totals::default()
                    }
                ),
                (
                    "a",
                    "form",
                    Totals {
                        attempts: 2,
                        new: 15,
                        cached: 11,
                        answered: 2,
                        missing: Missing {
                            cache_write: 1,
                            output: 1,
                            ..Missing::default()
                        },
                    }
                ),
                (
                    "b",
                    "form",
                    Totals {
                        attempts: 1,
                        new: 10,
                        cached: 11,
                        answered: 2,
                        ..Totals::default()
                    }
                ),
            ]
        );
    }

    #[test]
    fn rejected_receipt_adds_only_an_attempt_before_retry() {
        let mut tally = Tally::default();
        let mut receipt = Receipt {
            rejected: true,
            request: 1,
            attempt: 1,
            model: "model".into(),
            format: Format::Messages,
            sent_ms: 1,
            first_piece_ms: None,
            ended_ms: 2,
            plain: Some(20),
            read: None,
            written: Some(4),
            output: None,
            actual_model: None,
            account: None,
            front_len: 0,
            front: [0; 32],
            reset: None,
            miss_reason: None,
            cost_usd: None,
            http_status: None,
            retry_after_ms: None,
            route: None,
        };
        tally.receipt("a", "think/v1/period/q", &receipt);
        receipt.rejected = false;
        receipt.attempt = 2;
        receipt.read = Some(12);
        receipt.output = Some(6);
        tally.receipt("a", "think/v1/period/q", &receipt);

        assert_eq!(
            tally.rows().next(),
            Some((
                "a",
                "think",
                &Totals {
                    attempts: 2,
                    new: 24,
                    cached: 12,
                    answered: 6,
                    missing: Missing::default(),
                }
            ))
        );
    }
}
