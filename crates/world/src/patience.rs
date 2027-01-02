// SPDX-License-Identifier: AGPL-3.0-only
//! How long World waits for a model. One send and the whole request have separate
//! limits, so a slow send does not use up the time its retries need.
use psys_outlets::run::{CallKind, CallProfile, Limits, Private};

const MINUTE: u64 = 60_000;

/// `(one send, the whole request)`. A deep thinker may be silent for minutes and
/// still fill a long output limit. A failed step stays claimed for the sum of its
/// requests, so the total stays short enough for three tries within the default
/// two hours of grace.
fn built_in(profile: &CallProfile) -> (u64, u64) {
    let quick = profile.thinking.is_none() && matches!(profile.effort.as_str(), "none" | "low");
    if quick {
        (5 * MINUTE / 2, 6 * MINUTE)
    } else {
        (6 * MINUTE, 10 * MINUTE)
    }
}

/// Fills in the time limits of a request. The product's choice in `profile` wins.
pub(crate) fn wait(run: Private, profile: &CallProfile) -> Private {
    let (attempt, total) = built_in(profile);
    // A total chosen alone gives one send at most half of it, so that a retry fits.
    let attempt = profile
        .attempt_ms
        .unwrap_or_else(|| profile.total_ms.map_or(attempt, |t| attempt.min(t / 2)))
        .max(1);
    let total = profile.total_ms.unwrap_or(total.max(attempt)).max(1);
    Private {
        attempt_ms: Some(attempt.min(total)),
        limits: Limits {
            ms: total,
            ..run.limits
        },
        ..run
    }
}

/// Sends a request of a held meeting where the product wants those answered.
pub(crate) fn meeting(run: &mut Private, profile: &CallProfile) {
    run.call = Some(CallKind::WorldMeeting);
    own(run, profile);
}

/// Asks somebody who has a model of their own.
pub(crate) fn own(run: &mut Private, profile: &CallProfile) {
    let asked = Private {
        model: profile.model.clone(),
        effort: profile.effort.clone(),
        thinking: profile.thinking.clone(),
        max_output: profile.max_output,
        ..run.clone()
    };
    *run = wait(asked, profile);
}

#[cfg(test)]
mod tests {
    use super::*;
    use psys_outlets::{Json, Owner, run::*};

    fn waits(change: impl Fn(&mut CallProfile)) -> (u64, u64) {
        let mut profile = CallProfile::new("model", "low");
        change(&mut profile);
        let run = Private {
            looks: vec![],
            files: vec![],
            owner: Owner::new("app", "user", "world").unwrap(),
            label: "step".into(),
            lane: Lane("step".into()),
            call: Some(CallKind::World),
            model: profile.model.clone(),
            effort: profile.effort.clone(),
            thinking: profile.thinking.clone(),
            max_output: None,
            attempt_ms: None,
            instructions: String::new(),
            input: String::new(),
            shape: Shape {
                name: "step".into(),
                schema: Json("{}".into()),
                tries: 1,
            },
            urgency: Urgency::Idle,
            limits: Limits {
                turns: 1,
                retries: 2,
                deaths: 0,
                all_deaths: 0,
                ms: 0,
            },
        };
        let run = wait(run, &profile);
        (run.attempt_ms.unwrap(), run.limits.ms)
    }

    #[test]
    fn a_retry_always_has_time_left_and_the_product_can_choose_both_limits() {
        for effort in ["", "none", "low", "medium", "high", "max"] {
            let (attempt, total) = waits(|p| p.effort = effort.into());
            assert!(attempt > 120_000 && total >= attempt + 120_000, "{effort}");
        }
        let low = waits(|_| {});
        let high = waits(|p| p.effort = "high".into());
        assert!(high.0 > low.0 && high.1 > low.1);
        let budgeted = waits(|p| p.thinking = Some(Json(r#"{"budget_tokens":2048}"#.into())));
        assert_eq!(budgeted, high);

        assert_eq!(waits(|p| p.total_ms = Some(60_000)), (30_000, 60_000));
        assert_eq!(waits(|p| p.attempt_ms = Some(700_000)), (700_000, 700_000));
        let both = waits(|p| (p.attempt_ms, p.total_ms) = (Some(9_000), Some(20_000)));
        assert_eq!(both, (9_000, 20_000));
    }
}
