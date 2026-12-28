// SPDX-License-Identifier: MIT
//! Read what the provider says is left of the plan.
use crate::live::subscription::slots::{Report, Slot, Window};
use reqwest::header::HeaderMap;
use serde_json::Value;

const PLAN: &str = "codex";
const WEEKLY: f64 = 6.0 * 24.0 * 60.0;

/// One reading of the plan's shared windows and any the model has of its own.
#[derive(Debug, PartialEq)]
pub(super) struct Reading {
    pub windows: Vec<(String, Window)>,
    /// Whether the account could pay past the plan. Unknown counts as yes.
    pub payable: bool,
    /// The provider said the plan is used up.
    pub reached: bool,
}

fn window(percent: f64, reset: Option<f64>, minutes: Option<f64>) -> Option<Window> {
    percent.is_finite().then(|| Window {
        family: None,
        used: percent / 100.0,
        reset_at: reset.and_then(milliseconds),
        weekly: minutes.is_some_and(|minutes| minutes >= WEEKLY),
    })
}

fn milliseconds(seconds: f64) -> Option<u64> {
    (seconds.is_finite() && seconds > 0.0).then_some((seconds * 1000.0) as u64)
}

/// The allowance that only this model's requests draw from, if it has one.
fn separate(headers: &HeaderMap) -> Option<&str> {
    let limit = headers.get("x-codex-active-limit")?.to_str().ok()?.trim();
    (!limit.is_empty() && !limit.eq_ignore_ascii_case(PLAN)).then_some(limit)
}

impl Reading {
    /// The `x-codex-` windows always describe the shared plan. A separate
    /// allowance sends the same fields under its own name.
    pub fn headers(headers: &HeaderMap, model: &str) -> Option<Self> {
        let text = |name: &str| headers.get(name)?.to_str().ok().map(str::trim);
        let number = |name: String| text(&name)?.parse::<f64>().ok();
        let read = |limit: &str, family: Option<&str>| {
            let limit = limit.to_ascii_lowercase().replace('_', "-");
            let window = |name: &str| {
                let read = |field: &str| number(format!("x-{limit}-{name}-{field}"));
                let used = read("used-percent")?;
                let mut window = window(used, read("reset-at"), read("window-minutes"))?;
                window.family = family.map(Into::into);
                let name = family.map_or_else(|| name.into(), |model| format!("{model} {name}"));
                Some((name, window))
            };
            ["primary", "secondary"].map(window).into_iter().flatten()
        };
        let own = separate(headers).map(|limit| read(limit, Some(model)));
        let windows: Vec<_> = read(PLAN, None).chain(own.into_iter().flatten()).collect();
        let credit = |name: &str| text(name).map(|value| value.eq_ignore_ascii_case("true"));
        (!windows.is_empty()).then(|| Self {
            windows,
            payable: payable(
                credit("x-codex-credits-has-credits"),
                credit("x-codex-credits-unlimited"),
            ),
            reached: false,
        })
    }

    /// The body of a usage request. An unknown shape is not a reading.
    pub fn usage(body: &Value) -> Option<Self> {
        let rate = &body["rate_limit"];
        let windows: Vec<_> = [
            ("primary", &rate["primary_window"]),
            ("secondary", &rate["secondary_window"]),
        ]
        .into_iter()
        .filter_map(|(name, value)| {
            let minutes = value["limit_window_seconds"].as_f64().map(|s| s / 60.0);
            let used = value["used_percent"].as_f64()?;
            Some((
                name.into(),
                window(used, value["reset_at"].as_f64(), minutes)?,
            ))
        })
        .collect();
        let reached = rate["limit_reached"] == true || rate["allowed"] == false;
        let credits = &body["credits"];
        (reached || !windows.is_empty() || rate["allowed"] == true).then(|| Self {
            windows,
            payable: payable(
                credits["has_credits"].as_bool(),
                credits["unlimited"].as_bool(),
            ),
            reached,
        })
    }

    /// Record this for the account it was read from.
    pub fn tell(self, slot: &Slot, owner: &str) {
        if self.reached {
            // Only a full window says when the plan opens again.
            let full = self.windows.iter().filter(|(_, w)| w.used >= 1.0);
            let reset_at = full.filter_map(|(_, w)| w.reset_at).max();
            let family = None;
            slot.report_for(owner, Report::RateLimit { family, reset_at });
        }
        let mut windows = self.windows;
        if windows.is_empty() {
            // A plan without windows was still read just now.
            windows.push(("plan".into(), Window::default()));
        }
        for (name, window) in windows {
            let payable = self.payable;
            slot.report_for(
                owner,
                Report::Headroom {
                    name,
                    window,
                    payable,
                },
            );
        }
    }
}

fn payable(credits: Option<bool>, unlimited: Option<bool>) -> bool {
    unlimited == Some(true) || credits != Some(false)
}

/// A reply that ends the plan's included use. Anything asking for credits or
/// an upgrade counts, because paying more is never an option here.
pub(super) fn spent(body: &Value, headers: &HeaderMap, model: &str) -> Option<Report> {
    let error = body
        .pointer("/response/error")
        .or_else(|| body.get("error"))
        .unwrap_or(body);
    let named = |names: &[&str]| {
        [&error["type"], &error["code"]]
            .into_iter()
            .any(|name| name.as_str().is_some_and(|name| names.contains(&name)))
    };
    // This plan never included the model. Other models can still work.
    let excluded = named(&["usage_not_included"]);
    if !excluded
        && !named(&[
            "usage_limit_reached",
            "insufficient_quota",
            "credit_balance_exhausted",
            "organization_usage_limit_exceeded",
            "spend_limit_reached",
        ])
    {
        return None;
    }
    Some(Report::RateLimit {
        family: (excluded || separate(headers).is_some()).then(|| model.to_owned()),
        reset_at: error["resets_at"].as_f64().and_then(milliseconds),
    })
}
