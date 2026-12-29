// SPDX-License-Identifier: AGPL-3.0-only
//! The client's rate limit reports, in the terms every connection shares.
use super::super::slots::{Report, Slot, Window};
use serde_json::Value;

const WEEK: u64 = 7 * 24 * 60;

/// Read one snapshot. A field the client leaves empty says nothing.
pub(super) fn observe(slot: &Slot, limits: &Value) {
    let id = limits["limitId"].as_str().unwrap_or("codex");
    // Every other allowance covers one model.
    let family = (id != "codex").then(|| {
        let name = limits["normalModelSlug"].as_str();
        let name = name.or_else(|| limits["limitName"].as_str());
        name.unwrap_or(id).to_ascii_lowercase()
    });
    let credits = &limits["credits"];
    let payable = credits["hasCredits"] == true || credits["unlimited"] == true;
    let mut resets = None;
    for name in ["primary", "secondary"] {
        let window = &limits[name];
        let Some(percent) = window["usedPercent"].as_f64() else {
            continue;
        };
        let reset_at = window["resetsAt"].as_u64().map(|s| s.saturating_mul(1000));
        if percent >= 100.0 {
            resets = resets.max(reset_at);
        }
        slot.report(Report::Headroom {
            name: format!("{id}.{name}"),
            window: Window {
                family: family.clone(),
                used: percent / 100.0,
                reset_at,
                weekly: window["windowDurationMins"].as_u64() >= Some(WEEK),
            },
            payable,
        });
    }
    if !limits["rateLimitReachedType"].is_null() || limits["spendControlReached"] == true {
        slot.report(Report::RateLimit {
            family,
            reset_at: resets,
        });
    }
}

/// Read the account's full answer. False means that nothing but paid credits
/// could cover a request.
pub(super) fn included(slot: &Slot, answer: &Value) -> bool {
    let main = &answer["rateLimits"];
    observe(slot, main);
    for limits in answer["rateLimitsByLimitId"]
        .as_object()
        .into_iter()
        .flat_map(|all| all.values())
        .filter(|limits| limits["limitId"] != main["limitId"])
    {
        observe(slot, limits);
    }
    match answer["ordinaryUsageAllowed"].as_bool() {
        Some(allowed) => allowed,
        None => ["primary", "secondary"]
            .iter()
            .any(|name| !main[name].is_null()),
    }
}
