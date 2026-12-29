// SPDX-License-Identifier: AGPL-3.0-only
//! What one model send adds to a budget. Unknown amounts never read as free.
use psyche_types::{Usage, judgment::JudgmentUsage};

/// Known spending for one send. `tokens` is a lower bound while `incomplete`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Charge {
    pub tokens: u64,
    /// Millionths of a US dollar, absent if the provider reported no usable cost.
    pub cost_micros: Option<u64>,
    /// The provider omitted the input or output count. An absent cache count
    /// or cost does not set this.
    pub incomplete: bool,
}

impl Charge {
    /// Judgment counts are disjoint: `input` excludes cached tokens.
    pub fn judgment(usage: Option<&JudgmentUsage>) -> Self {
        let Some(usage) = usage else {
            return Self {
                incomplete: true,
                ..Self::default()
            };
        };
        Self::new(&usage.tokens, None, usage.cost_micros)
    }

    /// `prompt_tokens` is RIYA's inclusive count, so it replaces the plain and
    /// cached parts. `cost_usd` is the provider's decimal charge.
    pub fn measured(usage: &Usage, prompt_tokens: Option<u64>, cost_usd: Option<&str>) -> Self {
        Self::new(usage, prompt_tokens, cost_usd.and_then(micros))
    }

    fn new(usage: &Usage, prompt: Option<u64>, cost_micros: Option<u64>) -> Self {
        let input = prompt.unwrap_or_else(|| {
            [usage.input, usage.cache_read, usage.cache_write]
                .into_iter()
                .flatten()
                .fold(0, u64::saturating_add)
        });
        Self {
            tokens: input.saturating_add(usage.output.unwrap_or(0)),
            cost_micros,
            incomplete: prompt.or(usage.input).is_none() || usage.output.is_none(),
        }
    }
}

/// Convert decimal dollars exactly, rounding any remainder up so a charge is
/// never understated. A charge too large to represent saturates, so it still
/// exceeds any cap. Malformed or negative text is unknown.
fn micros(usd: &str) -> Option<u64> {
    let (mantissa, exponent) = match usd.split_once(['e', 'E']) {
        Some((mantissa, exponent)) => (mantissa, parse_exponent(exponent)?),
        None => (usd, 0),
    };
    let (whole, fraction) = match mantissa.split_once('.') {
        Some((whole, fraction)) => (whole, digits(fraction)?),
        None => (mantissa, ""),
    };
    let whole = digits(whole)?;

    // How many leading digits remain left of the point once scaled to micros.
    let mut kept = exponent
        .saturating_add(6)
        .saturating_add(i64::try_from(whole.len()).ok()?);
    let mut value = 0_u64;
    for digit in whole.bytes().chain(fraction.bytes()).map(|b| b - b'0') {
        if kept > 0 {
            value = value.saturating_mul(10).saturating_add(digit.into());
            kept -= 1;
        } else if digit != 0 {
            return Some(value.saturating_add(1));
        }
    }
    // Pad with zeros. Any nonzero value saturates within twenty steps.
    while kept > 0 && value != 0 && value != u64::MAX {
        value = value.saturating_mul(10);
        kept -= 1;
    }
    Some(value)
}

/// Clamp an oversized exponent. No mantissa in memory is long enough to offset it.
fn parse_exponent(text: &str) -> Option<i64> {
    let (negative, text) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    let size = digits(text)?.bytes().fold(0_i64, |n, b| {
        n.saturating_mul(10).saturating_add((b - b'0').into())
    });
    Some(if negative { -size } else { size })
}

fn digits(text: &str) -> Option<&str> {
    (!text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usage(
        input: Option<u64>,
        cache_read: Option<u64>,
        cache_write: Option<u64>,
        output: Option<u64>,
    ) -> Usage {
        Usage {
            input,
            cache_read,
            cache_write,
            output,
            ..Usage::default()
        }
    }

    fn judged(tokens: Usage, cost_micros: Option<u64>) -> Charge {
        Charge::judgment(Some(&JudgmentUsage {
            tokens,
            cost_micros,
        }))
    }

    fn cost(usd: &str) -> Option<u64> {
        Charge::measured(&Usage::default(), None, Some(usd)).cost_micros
    }

    #[test]
    fn judgment_sums_disjoint_counts_and_keeps_the_reported_cost() {
        assert_eq!(
            judged(usage(Some(100), Some(20), Some(3), Some(7)), Some(42)),
            Charge {
                tokens: 130,
                cost_micros: Some(42),
                incomplete: false,
            }
        );
    }

    #[test]
    fn absent_cache_counts_and_cost_do_not_make_tokens_incomplete() {
        let expected = Charge {
            tokens: 12,
            cost_micros: None,
            incomplete: false,
        };
        let counts = usage(Some(10), None, None, Some(2));
        assert_eq!(judged(counts.clone(), None), expected);
        assert_eq!(Charge::measured(&counts, None, None), expected);
    }

    #[test]
    fn partial_usage_keeps_every_known_count() {
        for (counts, tokens) in [
            (usage(None, Some(20), Some(3), Some(7)), 30),
            (usage(Some(10), Some(20), Some(3), None), 33),
            (Usage::default(), 0),
        ] {
            let expected = Charge {
                tokens,
                cost_micros: Some(5),
                incomplete: true,
            };
            assert_eq!(judged(counts.clone(), Some(5)), expected);
            assert_eq!(Charge::measured(&counts, None, Some("0.000005")), expected);
        }
    }

    #[test]
    fn a_send_without_usage_is_unknown_rather_than_free() {
        assert_eq!(
            Charge::judgment(None),
            Charge {
                tokens: 0,
                cost_micros: None,
                incomplete: true,
            }
        );
    }

    #[test]
    fn an_inclusive_prompt_replaces_its_cached_and_plain_parts() {
        for counts in [
            usage(Some(80), Some(20), None, Some(5)),
            usage(Some(80), Some(20), Some(30), Some(5)),
            // RIYA leaves plain input unknown until cache hits are reported.
            usage(None, None, None, Some(5)),
        ] {
            assert_eq!(
                Charge::measured(&counts, Some(100), Some("0.25")),
                Charge {
                    tokens: 105,
                    cost_micros: Some(250_000),
                    incomplete: false,
                }
            );
        }
    }

    #[test]
    fn a_prompt_without_output_is_partial() {
        let charge = Charge::measured(&usage(Some(80), Some(20), None, None), Some(100), None);
        assert_eq!((charge.tokens, charge.incomplete), (100, true));
    }

    #[test]
    fn a_reported_zero_is_known() {
        let zero = usage(Some(0), None, None, Some(0));
        assert_eq!(judged(zero.clone(), Some(0)).cost_micros, Some(0));
        assert!(!judged(zero.clone(), None).incomplete);
        assert!(!Charge::measured(&zero, Some(0), None).incomplete);
    }

    #[test]
    fn token_overflow_saturates() {
        let huge = usage(Some(u64::MAX), Some(1), Some(1), Some(1));
        assert_eq!(judged(huge.clone(), None).tokens, u64::MAX);
        assert_eq!(Charge::measured(&huge, None, None).tokens, u64::MAX);
        assert_eq!(
            Charge::measured(&huge, Some(u64::MAX), None).tokens,
            u64::MAX
        );
    }

    #[test]
    fn dollars_convert_exactly_and_round_any_remainder_up() {
        for (usd, micros) in [
            ("0", 0),
            ("0.000", 0),
            ("0e999", 0),
            ("1", 1_000_000),
            ("1.25", 1_250_000),
            // Rounding up a binary float would charge 124.
            ("0.000123", 123),
            ("1.1", 1_100_000),
            ("0.0000011", 2),
            ("0.0000010000", 1),
            ("0.00000100000000000000000000000000000001", 2),
            ("0.999999000001", 1_000_000),
            ("1e-5", 10),
            ("1.5E-6", 2),
            ("1e-9", 1),
            ("12.5e+2", 1_250_000_000),
            ("1234567e-7", 123_457),
            ("0.00000000012e+10", 1_200_000),
            ("1e00000000000000000000000000001", 10_000_000),
        ] {
            assert_eq!(cost(usd), Some(micros), "{usd}");
        }
    }

    #[test]
    fn malformed_and_negative_dollars_are_unknown() {
        for usd in [
            "", " ", ".", "-0", "-1", "-1e-9", "+1", ".5", "5.", "1.2.3", "1e", "1e+", "1e+-2",
            "1e2.5", "1e2e3", "e5", " 1", "1 ", "1,5", "$1", "0x10", "1_000", "NaN", "inf", "١",
        ] {
            assert_eq!(cost(usd), None, "{usd:?}");
        }
    }

    #[test]
    fn huge_dollars_saturate_without_panicking() {
        for (usd, micros) in [
            ("18446744073709.551614", u64::MAX - 1),
            ("18446744073709.551615", u64::MAX),
            ("18446744073709.5516141", u64::MAX),
            ("18446744073709.551616", u64::MAX),
            ("1e30", u64::MAX),
            ("1e99999999999999999999999999999999999999999", u64::MAX),
            ("1e-99999999999999999999999999999999999999999", 1),
            ("0e99999999999999999999999999999999999999999", 0),
        ] {
            assert_eq!(cost(usd), Some(micros), "{usd}");
        }
        let digits = "9".repeat(100_000);
        assert_eq!(cost(&digits), Some(u64::MAX));
        assert_eq!(cost(&format!("0.{digits}")), Some(1_000_000));
        // A long mantissa can cancel a large exponent in either direction.
        let zeros = "0".repeat(100_000);
        assert_eq!(cost(&format!("1{zeros}e-100000")), Some(1_000_000));
        assert_eq!(cost(&format!("0.{zeros}1e100001")), Some(1_000_000));
    }
}
