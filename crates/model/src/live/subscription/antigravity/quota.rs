// SPDX-License-Identifier: AGPL-3.0-only
//! The client's own `/usage` report. It answers without a model request, as
//! Markdown that people read, so an unknown line only means an unknown limit.
use super::super::{
    clock,
    slots::{Report, Slot, Window},
};
use serde_json::Value;
use std::path::Path;

/// Parts of the model names that one of the report's groups covers.
const FAMILIES: [&str; 3] = ["gemini", "claude", "gpt"];

/// The limit that a model draws from.
pub(super) fn family(model: &str) -> Option<String> {
    let known = FAMILIES.into_iter().find(|family| model.contains(family));
    known.map(Into::into)
}

/// Whether the person lets the client go on with paid credits past a limit.
/// `folder` is the client's own settings folder. This is its public setting
/// and not a credential.
pub(super) fn payable(folder: &Path) -> bool {
    let read = std::fs::read(folder.join("antigravity-cli").join("settings.json"));
    let settings = read
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
    settings.is_some_and(|settings| settings["useG1Credits"] == true)
}

/// `2027-01-02 22:36 UTC` in milliseconds.
fn reset(text: &str) -> Option<u64> {
    let (day, time) = text.strip_suffix(" UTC")?.split_once(' ')?;
    clock::parse(&format!("{day}T{time}:00Z"))
}

/// Report every limit in the text. `false` if there is none.
pub(super) fn observe(slot: &Slot, text: &str, payable: bool) -> bool {
    let windows = read(text);
    let found = !windows.is_empty();
    for (name, window) in windows {
        slot.report(Report::Headroom {
            name,
            window,
            payable,
        });
    }
    found
}

fn read(text: &str) -> Vec<(String, Window)> {
    let mut windows = Vec::new();
    let mut families = Vec::new();
    for line in text.lines() {
        let Some(line) = line.trim_start().strip_prefix("- ") else {
            continue;
        };
        if let Some(group) = line.strip_prefix("**").and_then(|l| l.strip_suffix("**")) {
            let group = group.to_ascii_lowercase();
            let covered = FAMILIES.into_iter().filter(|name| group.contains(name));
            families = covered.map(|name| Some(name.to_owned())).collect();
            if families.is_empty() {
                // Nobody knows which models it limits, so it limits all.
                families.push(None);
            }
            continue;
        }
        let Some((name, rest)) = line.split_once(" Remaining: ") else {
            continue;
        };
        let (left, rest) = rest.split_once('%').unwrap_or_default();
        let Ok(left) = left.trim().parse::<f64>() else {
            continue;
        };
        let reset_at = rest
            .trim()
            .strip_prefix("(resets ")
            .and_then(|rest| reset(rest.strip_suffix(')')?));
        for family in &families {
            let scope = family.as_deref().unwrap_or("all");
            let window = Window {
                family: family.clone(),
                used: (1.0 - left / 100.0).clamp(0.0, 1.0),
                reset_at,
                weekly: name.starts_with("Weekly"),
            };
            windows.push((format!("{scope} {name}"), window));
        }
    }
    windows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_group_limits_its_own_models() {
        let text = "### Session\n- Context: 0 / 1048576 tokens (0%)\n- Total tokens: 0\n\n### Quota\n- **Gemini Models**\n  - Weekly Limit Remaining: 80% (resets 2027-01-02 22:36 UTC)\n  - Five Hour Limit Remaining: 0% (resets 2026-12-31 21:57 UTC)\n- **Claude and GPT models**\n  - Weekly Limit Remaining: 100%\n- **Others**\n  - Weekly Limit Remaining: 50% (resets soon)\n  - Weekly Limit Remaining: some%";
        let found: Vec<_> = read(text)
            .into_iter()
            .map(|(name, w)| {
                (
                    name,
                    w.family,
                    (w.used * 100.0).round(),
                    w.reset_at,
                    w.weekly,
                )
            })
            .collect();
        let family = |name: &str| Some(name.to_owned());
        let weekly = clock::parse("2027-01-02T22:36:00Z");
        let short = clock::parse("2026-12-31T21:57:00Z");
        assert!(weekly.is_some() && short.is_some());
        let expected = [
            ("gemini Weekly Limit", family("gemini"), 20.0, weekly, true),
            (
                "gemini Five Hour Limit",
                family("gemini"),
                100.0,
                short,
                false,
            ),
            ("claude Weekly Limit", family("claude"), 0.0, None, true),
            ("gpt Weekly Limit", family("gpt"), 0.0, None, true),
            ("all Weekly Limit", None, 50.0, None, true),
        ];
        let expected = expected.map(|(name, f, u, r, w)| (name.to_owned(), f, u, r, w));
        assert_eq!(found, expected);
        assert!(read("Quota is not available").is_empty());
    }

    #[test]
    fn a_model_belongs_to_the_group_that_names_it() {
        assert_eq!(family("gemini-4-neon").as_deref(), Some("gemini"));
        assert_eq!(family("claude-opus-5-5").as_deref(), Some("claude"));
        assert_eq!(family("other"), None);
    }
}
