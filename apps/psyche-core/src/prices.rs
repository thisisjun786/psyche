// SPDX-License-Identifier: AGPL-3.0-only
//! What the tokens of a call would cost at the list price of its model. A
//! subscription bills nothing per token, so this only tells how much was used. A
//! charge that the provider reports always wins, and an unknown name has no price.

/// Dollars for a million tokens: plain input, read from the cache, written to it
/// and output. Without a price of its own, a write costs what plain input does.
type Rates = [f64; 4];

struct Price {
    names: &'static [&'static str],
    rates: Rates,
    /// More input than this, the cached part included, puts the whole call on
    /// these rates.
    long: Option<(u64, Rates)>,
}

const fn flat(names: &'static [&'static str], rates: Rates) -> Price {
    Price {
        names,
        rates,
        long: None,
    }
}

const fn tiered(names: &'static [&'static str], rates: Rates, above: u64, long: Rates) -> Price {
    Price {
        names,
        rates,
        long: Some((above, long)),
    }
}

/// The standard tier in the price lists of the providers, read on 2 January 2027:
/// platform.claude.com/docs/en/about-claude/pricing (writes for five minutes),
/// developers.openai.com/api/docs/pricing, aistudio.google.com/docs/pricing,
/// api-docs.deepseek.com/quick_start/pricing (off-peak), coralbricks.ai/docs and
/// docs.grok.com/docs/models.
const PRICES: &[Price] = &[
    flat(
        &["claude-fable-5-2", "claude-mythos-5-2"],
        [8.0, 0.2, 10.0, 40.0],
    ),
    flat(
        &["claude-fable-5-1", "claude-mythos-5-1"],
        [10.0, 0.25, 12.5, 50.0],
    ),
    flat(
        &["claude-fable-5", "claude-mythos-5"],
        [10.0, 1.0, 12.5, 50.0],
    ),
    flat(
        &["claude-opus-5-6", "claude-opus-5-5"],
        [4.0, 0.2, 5.0, 20.0],
    ),
    flat(
        &[
            "claude-opus-5",
            "claude-opus-4-8",
            "claude-opus-4-7",
            "claude-opus-4-6",
        ],
        [5.0, 0.5, 6.25, 25.0],
    ),
    flat(
        &["claude-sonnet-5-6", "claude-sonnet-5-5"],
        [2.0, 0.1, 2.5, 10.0],
    ),
    flat(&["claude-sonnet-5"], [2.0, 0.2, 2.5, 10.0]),
    flat(&["claude-sonnet-4-6"], [3.0, 0.3, 3.75, 15.0]),
    tiered(
        &["claude-haiku-5-5"],
        [0.1, 0.01, 0.125, 0.5],
        100_000,
        [0.5, 0.05, 0.625, 2.5],
    ),
    flat(&["claude-haiku-4-5"], [1.0, 0.1, 1.25, 5.0]),
    tiered(
        &["gpt-6.3-astra", "gpt-6.2-astra"],
        [8.0, 0.4, 10.0, 40.0],
        272_000,
        [16.0, 0.8, 20.0, 60.0],
    ),
    tiered(
        &["gpt-6-astra"],
        [10.0, 1.0, 12.5, 50.0],
        272_000,
        [20.0, 2.0, 25.0, 75.0],
    ),
    tiered(
        &["gpt-6.2-sol", "gpt-6.1-sol"],
        [2.0, 0.1, 2.5, 10.0],
        272_000,
        [4.0, 0.2, 5.0, 15.0],
    ),
    tiered(
        &["gpt-6-sol"],
        [2.0, 0.2, 2.5, 10.0],
        272_000,
        [4.0, 0.4, 5.0, 15.0],
    ),
    tiered(
        &["gpt-6.1-terra"],
        [1.0, 0.05, 1.25, 5.0],
        272_000,
        [2.0, 0.1, 2.5, 7.5],
    ),
    tiered(
        &["gpt-6-luna"],
        [0.1, 0.01, 0.125, 0.5],
        272_000,
        [0.2, 0.02, 0.25, 0.75],
    ),
    flat(&["gemini-4-carbon"], [4.0, 0.2, 4.0, 20.0]),
    flat(&["gemini-4-neon"], [3.0, 0.15, 3.0, 15.0]),
    flat(
        &["gemini-4-hydrogen", "gemini-helium"],
        [1.5, 0.075, 1.5, 7.5],
    ),
    flat(
        &["deepseek-flash", "deepseek-flash-latest"],
        [0.15, 0.003, 0.15, 0.6],
    ),
    flat(&["deepseek-v4.1-flash"], [0.1, 0.002, 0.1, 0.4]),
    flat(
        &["deepseek-v4.1-flash-value"],
        [0.0037, 0.00165, 0.0037, 0.1615],
    ),
    flat(&["deepseek-v4.1-flash-fast"], [0.22, 0.0045, 0.22, 0.9]),
    flat(
        &["deepseek-v4.1-flash-abliterated"],
        [0.29, 0.029, 0.29, 0.99],
    ),
    flat(
        &["deepseek-v4.1-flash-abliterated-value"],
        [0.0938, 0.003, 0.0938, 0.375],
    ),
    flat(
        &["deepseek-v4.1-flash-abliterated-fast"],
        [0.6, 0.06, 0.6, 1.99],
    ),
    tiered(
        &["grok-4.5"],
        [2.0, 0.3, 2.0, 6.0],
        199_999,
        [4.0, 0.6, 4.0, 12.0],
    ),
    tiered(
        &["grok-4.6"],
        [2.0, 0.5, 2.0, 6.0],
        199_999,
        [4.0, 1.0, 4.0, 12.0],
    ),
];

/// `name-20261201` and `name-2026-12-01` without their dates.
fn undated(name: &str) -> &str {
    for form in ["-dddddddd", "-dddd-dd-dd"] {
        let Some(at) = name.len().checked_sub(form.len()) else {
            continue;
        };
        let (head, date) = name.as_bytes().split_at(at);
        let fits = |(b, f): (&u8, u8)| match f {
            b'd' => b.is_ascii_digit(),
            mark => *b == mark,
        };
        if !head.is_empty() && date.iter().zip(form.bytes()).all(fits) {
            return &name[..at];
        }
    }
    name
}

fn find(model: &str) -> Option<&'static Price> {
    let name = model.rsplit('/').next().unwrap_or(model);
    // The long window of the official Claude client is the same model.
    let name = name.strip_suffix("[1m]").unwrap_or(name);
    // Its short names mean the current generation.
    let name = match name {
        "opus" => "claude-opus-5-6",
        "sonnet" => "claude-sonnet-5-6",
        "haiku" => "claude-haiku-5-5",
        name => name,
    };
    // A dated snapshot costs what its model does.
    let name = undated(name);
    PRICES.iter().find(|price| price.names.contains(&name))
}

/// Billionths of a dollar for the tokens of one call: plain input, read, written
/// and output.
pub(crate) fn estimate(model: &str, tokens: [u64; 4]) -> Option<u64> {
    let price = find(model)?;
    let input = tokens[..3]
        .iter()
        .fold(0_u64, |sum, n| sum.saturating_add(*n));
    let rates = match price.long {
        Some((above, rates)) if input > above => rates,
        _ => price.rates,
    };
    let of = |(count, rate): (u64, f64)| count as f64 * rate * 1000.0;
    Some(tokens.into_iter().zip(rates).map(of).sum::<f64>().round() as u64)
}

/// Billionths of a dollar in the decimal charge of a provider.
pub(crate) fn charged(cost_usd: &str) -> Option<u64> {
    let dollars: f64 = cost_usd.parse().ok()?;
    (dollars.is_finite() && dollars >= 0.0).then(|| (dollars * 1e9).round() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_costs_the_list_price_of_each_kind_of_token() {
        let million = [1_000_000, 0, 0, 0];
        assert_eq!(estimate("claude-opus-5-6", million), Some(4_000_000_000));
        let mixed = [1000, 10_000, 2000, 500];
        // 0.004 + 0.002 + 0.01 + 0.01 dollars.
        assert_eq!(estimate("claude-opus-5-6", mixed), Some(26_000_000));
        for same in ["opus", "claude-opus-5-6[1m]", "anthropic/claude-opus-5-6"] {
            assert_eq!(estimate(same, mixed), Some(26_000_000), "{same}");
        }
        assert_eq!(
            estimate("claude-haiku-4-5-20251001", million),
            estimate("claude-haiku-4-5", million)
        );
        assert_eq!(
            estimate("gpt-6.2-sol-2026-12-01", million),
            estimate("gpt-6.2-sol", million)
        );
        assert_eq!(
            estimate("deepseek-v4.1-flash-value", [0, 1000, 0, 0]),
            Some(1650)
        );
        for unknown in ["fixture", "gpt-5", "claude-opus-9", ""] {
            assert_eq!(estimate(unknown, million), None, "{unknown}");
        }
    }

    #[test]
    fn a_long_prompt_moves_the_whole_call_to_the_higher_rates() {
        assert_eq!(
            estimate("gpt-6.2-sol", [2000, 270_000, 0, 0]),
            Some(31_000_000)
        );
        assert_eq!(
            estimate("gpt-6.2-sol", [3000, 270_000, 0, 0]),
            Some(66_000_000)
        );
        assert_eq!(estimate("grok-4.6", [200_000, 0, 0, 0]), Some(800_000_000));
    }

    #[test]
    fn no_model_has_two_prices() {
        let mut names: Vec<_> = PRICES.iter().flat_map(|price| price.names).collect();
        let count = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), count);
    }

    #[test]
    fn a_reported_charge_is_read_exactly_and_nonsense_is_none() {
        assert_eq!(charged("0.0123"), Some(12_300_000));
        assert_eq!(charged("0"), Some(0));
        assert_eq!(charged("free"), None);
        assert_eq!(charged("-1"), None);
    }
}
