// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use psyche_types::{Affinity, Instructions, Json, Lane};

fn request(max_output: u32, thinking: Option<u32>) -> Request {
    Request {
        model: "fixture".into(),
        thinking: thinking.map(|n| Json(format!(r#"{{"type":"enabled","budget_tokens":{n}}}"#))),
        effort: String::new(),
        max_output,
        lane: Lane("chat".into()),
        affinity: Affinity::Lane(Lane("chat".into())),
        tools: vec![],
        instructions: Instructions::default(),
        messages: vec![],
        shape: None,
    }
}

fn fitted(window: Option<u64>, used: u64, max_output: u32, thinking: Option<u32>) -> u32 {
    let mut request = request(max_output, thinking);
    fit_output(window, used, &mut request);
    request.max_output
}

#[test]
fn output_shrinks_in_halves_to_the_room_its_prompt_leaves() {
    for (window, used, expected) in [
        // Without a known window the provider decides.
        (None, u64::MAX, 32_768),
        (Some(0), 1, 32_768),
        (Some(200_000), 100_000, 32_768),
        // The limit may use all the room up to the margin, and no more.
        (Some(100_000), 63_136, 32_768),
        (Some(100_000), 63_137, 16_384),
        // A growing prompt keeps the same limit until the next halving.
        (Some(100_000), 79_520, 16_384),
        (Some(100_000), 79_521, 8_192),
        (Some(100_000), 91_808, 4_096),
        // Too little for an answer. A length refusal starts recovery instead.
        (Some(100_000), 91_809, 32_768),
        (Some(2_048), 100, 32_768),
        (Some(100_000), u64::MAX, 32_768),
    ] {
        let limit = fitted(window, used, 32_768, None);
        assert_eq!(limit, expected, "{window:?} {used}");
    }
    // A small limit is never raised.
    assert_eq!(fitted(Some(100_000), 0, 700, None), 700);
    assert_eq!(fitted(Some(100_000), 95_000, 700, None), 700);
}

#[test]
fn output_never_shrinks_into_the_thinking_budget() {
    let window = Some(100_000);
    assert_eq!(fitted(window, 75_000, 32_768, Some(10_000)), 16_384);
    assert_eq!(fitted(window, 80_000, 32_768, Some(10_000)), 14_096);
    assert_eq!(fitted(window, 85_000, 32_768, Some(10_000)), 32_768);
    // Disabled thinking needs no room.
    let mut off = request(32_768, Some(10_000));
    off.effort = "none".into();
    fit_output(window, 85_000, &mut off);
    assert_eq!(off.max_output, 8_192);
}

#[test]
fn shortening_leaves_room_for_the_full_output_only_in_a_large_window() {
    for (window, max_output, reserve) in [
        (200_000, 8_192, 16_384),
        (200_000, 32_768, 36_864),
        (200_000, 64_000, 68_096),
        // A larger output limit cannot take most of a small window.
        (40_000, 32_768, 20_000),
        (18_384, 32_768, 16_384),
        (8_000, 32_768, 4_000),
    ] {
        assert_eq!(budget(window, &request(max_output, None)).reserve, reserve);
    }
}
