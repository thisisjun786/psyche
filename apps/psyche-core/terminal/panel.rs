// SPDX-License-Identifier: AGPL-3.0-only
//! The board beside the conversation, and its short form for a narrow window.
use crate::{
    activity::{Worker, pulse},
    files::Files,
    session::{Engines, Session},
    style::{Ink, Line},
};
use psys::protocol::{
    ClothoView, ContactPreference, EngineCall, EngineState, MoiraiView, PieriaView, Tally,
};
use std::{path::Path, time::Duration};

/// The most rows of a title.
const TITLE: usize = 2;
/// Cells for the name of a value.
const NAME: usize = 9;

/// A count of tokens in at most five cells.
pub fn tokens(n: u64) -> String {
    match n {
        0..1000 => n.to_string(),
        1000..100_000 => format!("{}.{}k", n / 1000, n % 1000 / 100),
        100_000..1_000_000 => format!("{}k", n / 1000),
        _ => format!("{}.{}M", n / 1_000_000, n % 1_000_000 / 100_000),
    }
}

fn percent(part: u64, whole: u64) -> Option<u64> {
    (whole > 0).then(|| (part as f64 * 100.0 / whole as f64).round() as u64)
}

/// How full the model's context is, or its size where the limit is unknown.
pub fn context(tally: &Tally, window: Option<u64>) -> Option<String> {
    let used = Some(tally.context).filter(|n| *n > 0)?;
    Some(match window.and_then(|window| percent(used, window)) {
        Some(share) => format!("ctx {share}%"),
        None => format!("ctx {}", tokens(used)),
    })
}

/// The share of the input that came from the provider's cache.
pub fn cache(tally: &Tally) -> Option<String> {
    let input = [tally.read, tally.plain, tally.written].iter().sum();
    let share = percent(tally.read, input)?;
    Some(format!("cache {share}%"))
}

/// Everything that went in, cached or not, and what came out.
pub fn spent(tally: &Tally) -> Option<String> {
    let input = [tally.read, tally.plain, tally.written].iter().sum();
    (input > 0 || tally.output > 0)
        .then(|| format!("in {} / out {}", tokens(input), tokens(tally.output)))
}

/// What that cost. A list price stands behind `~`, and a `+` says that a call of a
/// model without a known price is missing.
pub fn cost(tally: &Tally) -> Option<String> {
    let cost = tally.cost.as_ref().filter(|cost| cost.nanos > 0)?;
    let about = if cost.estimated { "~" } else { "" };
    let more = if cost.partial { "+" } else { "" };
    let dollars = cost.nanos as f64 / 1e9;
    Some(if dollars < 0.01 {
        format!("{about}<$0.01{more}")
    } else {
        format!("{about}${dollars:.2}{more}")
    })
}

fn title(text: &str) -> Line {
    Line::new(Ink::Mark, text)
}

fn pair(name: &str, value: &Line, cols: usize) -> Line {
    let mut line = Line::new(Ink::Muted, format!("{name:<NAME$}"));
    line.append(value);
    line.shorten(cols)
}

/// `left` with `right` at the end of the row. The end keeps its place.
pub(crate) fn ends(left: &Line, right: &Line, cols: usize) -> Line {
    let mut line = left.shorten(cols.saturating_sub(right.width() + 1));
    let gap = cols.saturating_sub(line.width() + right.width());
    line.push(Ink::Text, &" ".repeat(gap));
    line.append(right);
    line.clip(cols)
}

fn about(s: &Session, folder: &str, files: &Files, cols: usize) -> Vec<Line> {
    let text = |value: &str| Line::new(Ink::Text, value);
    let muted = |value: &str| Line::new(Ink::Muted, value);
    let mut rows = vec![title("Session")];
    if let Some(name) = &s.title {
        // A long title goes on below itself. What is left after that is cut.
        let room = cols.saturating_sub(NAME).max(1);
        let lines = text(name).wrap_words(room);
        let cut = lines.len() > TITLE;
        for (n, line) in lines.iter().take(TITLE).enumerate() {
            let mut line = line.clone();
            if cut && n + 1 == TITLE {
                line.push(Ink::Text, &" ".repeat(room));
            }
            rows.push(pair(if n == 0 { "Title" } else { "" }, &line, cols));
        }
    }
    rows.push(pair("Folder", &text(folder), cols));
    if let Some(branch) = files.branch() {
        rows.push(pair("Branch", &text(branch), cols));
    }
    let model = s.model.as_deref().unwrap_or("pending");
    rows.push(pair("Model", &text(model), cols));
    let effort = s.effort.as_deref().unwrap_or("default");
    rows.push(pair("Effort", &text(effort), cols));
    if let Some(provider) = &s.provider {
        let name = text(psys::protocol::provider_title(provider));
        rows.push(pair("Provider", &name, cols));
    }
    let mode = if s.planning {
        Line::new(Ink::Mark, "PLAN").with(Ink::Muted, "  reads and lookups only")
    } else {
        text("default")
    };
    rows.push(pair("Mode", &mode, cols));
    rows.push(pair("ID", &muted(&s.name), cols));
    rows
}

/// The row of one worker, and whether its model found room there. A long name
/// gives way to its state, and the model to both.
fn named(worker: &Worker, mark: Line, state: &Line, end: &Line, cols: usize) -> (Line, bool) {
    let room = cols.saturating_sub(mark.width() + state.width() + end.width() + 1);
    let name = Line::new(Ink::Text, &worker.name);
    let model = worker.model.as_ref().map(|model| {
        let model = format!(" \u{b7} {model}");
        name.clone().with(Ink::Muted, model)
    });
    let full = model.filter(|line| line.width() <= room);
    let fits = full.is_some();
    let mut line = mark;
    line.append(&full.unwrap_or_else(|| name.shorten(room)));
    line.append(state);
    (ends(&line, end, cols), fits)
}

fn agents(s: &Session, cols: usize) -> Vec<Line> {
    let mut rows = vec![title("Agents")];
    let muted = |text: String| Line::new(Ink::Muted, text);
    rows.push(match &s.work {
        Some(work) => {
            let mut line = pulse(s.now);
            line.push(Ink::Text, "Main  ");
            line.push(Ink::Accent, &work.phrase(s.now));
            ends(&line, &muted(work.elapsed(s.now)), cols)
        }
        None => muted("\u{25cb} Main  idle".into()),
    });
    for worker in s.workers.iter().filter(|worker| worker.running()) {
        let (mark, ink, state) = worker.state(s.now);
        let state = Line::new(ink, format!("  {state}"));
        let (row, fits) = named(worker, mark, &state, &muted(worker.elapsed(s.now)), cols);
        rows.push(row);
        let below = match &worker.model {
            Some(model) if !fits => format!("  {model} \u{b7} {}", worker.task),
            _ => format!("  {}", worker.task),
        };
        rows.push(muted(below).shorten(cols));
    }
    // The last to end comes first.
    for worker in s.workers.iter().rev().filter(|worker| !worker.running()) {
        let (mark, ink, state) = worker.state(s.now);
        let id = worker.id.as_ref().map(|id| format!("{id} "));
        let end = muted(id.unwrap_or_default() + &worker.elapsed(s.now));
        let state = Line::new(Ink::Muted, " \u{b7} ").with(ink, state);
        rows.push(named(worker, mark, &state, &end, cols).0);
    }
    rows
}

/// The state, its color and why the engine waits.
fn state(state: EngineState, reason: Option<&str>, now: Duration) -> Line {
    match state {
        EngineState::Running => {
            let mut line = pulse(now);
            line.push(Ink::Accent, "running");
            line
        }
        EngineState::Idle => Line::new(Ink::Muted, "idle"),
        EngineState::Waiting => Line::new(
            Ink::Waiting,
            format!("waiting, {}", reason.unwrap_or("will retry")),
        ),
        EngineState::Stopped => Line::new(Ink::Failed, "stopped"),
    }
}

/// The step of a call and what it spent, if the provider said so.
fn call(call: &EngineCall) -> Line {
    let spent = match (call.input, call.output) {
        (Some(input), Some(output)) => {
            format!(", {} in, {} out", tokens(input), tokens(output))
        }
        _ => String::new(),
    };
    Line::new(Ink::Muted, format!("{}{spent}", call.step))
}

fn off() -> Vec<Line> {
    vec![Line::new(Ink::Muted, "off")]
}

fn moirai(view: Option<&MoiraiView>, now: Duration) -> Vec<Line> {
    let Some(view) = view else {
        return off();
    };
    let counts = format!("{} done, {} pending", view.done, view.pending);
    let mut rows = vec![
        state(view.state, view.reason.as_deref(), now),
        Line::new(Ink::Muted, counts),
        Line::new(Ink::Text, &view.model),
    ];
    rows.extend(view.latest.as_ref().map(call));
    rows
}

/// Its base rules always apply. What can be switched off stands below them.
fn pieria(view: Option<&PieriaView>) -> Vec<Line> {
    let Some(view) = view else {
        return off();
    };
    let rules = match view.rules {
        None | Some(0) => " (base)".into(),
        Some(1) => " \u{b7} 1 rule".into(),
        Some(n) => format!(" \u{b7} {n} rules"),
    };
    let part = |name: &str| Line::new(Ink::Muted, format!("{name:<13}"));
    let corrections = match (view.rules, view.proposed) {
        (None, _) => part("corrections").with(Ink::Muted, "off"),
        (_, Some(n @ 1..)) => part("corrections").with(Ink::Waiting, format!("{n} to approve")),
        _ => part("corrections").with(Ink::Text, "on"),
    };
    let check_ins = match view.initiative {
        None => part("check-ins").with(Ink::Muted, "off"),
        Some(ContactPreference::Open) => part("check-ins").with(Ink::Text, "open"),
        Some(ContactPreference::NotificationsOff) => part("check-ins").with(Ink::Muted, "silent"),
        Some(ContactPreference::Quiet) => part("check-ins").with(Ink::Muted, "quiet"),
        Some(ContactPreference::Stopped) => part("check-ins").with(Ink::Muted, "stopped"),
    };
    let mut rows = match view.failures {
        // The rules it has go on. What it should learn and decide does not.
        Some(times) => {
            let why = view.reason.as_deref().unwrap_or("will retry");
            vec![
                Line::new(Ink::Failed, "failing").with(Ink::Text, rules),
                Line::new(
                    Ink::Waiting,
                    format!("failed {times} times in a row, {why}"),
                ),
            ]
        }
        None => vec![Line::new(Ink::Accent, "active").with(Ink::Text, rules)],
    };
    rows.extend([corrections, check_ins]);
    rows.extend(
        view.correction
            .as_ref()
            .map(|text| Line::new(Ink::Muted, "last  ").with(Ink::Text, text)),
    );
    let model = view.model.as_ref();
    rows.extend(model.map(|model| Line::new(Ink::Text, model)));
    rows.extend(view.latest.as_ref().map(call));
    rows
}

fn clotho(view: Option<&ClothoView>, now: Duration) -> Vec<Line> {
    let Some(view) = view else {
        return off();
    };
    let mut rows = vec![state(view.state, view.reason.as_deref(), now)];
    if let Some(folder) = &view.folder {
        let name = Path::new(folder).file_name();
        let name = name.map_or(folder.as_str().into(), |name| name.to_string_lossy());
        rows.push(Line::new(Ink::Text, format!("follows {name}")));
    }
    if view.active > 0 {
        let noun = if view.active == 1 { "space" } else { "spaces" };
        rows.push(Line::new(
            Ink::Text,
            format!("{} active {noun}", view.active),
        ));
    }
    rows.push(match (&view.recent, &view.latest) {
        (Some(recent), _) => Line::new(Ink::Muted, recent),
        (None, Some(latest)) => Line::new(Ink::Text, &latest.step),
        (None, None) => Line::new(Ink::Muted, "nothing new"),
    });
    rows.push(Line::new(Ink::Text, &view.model));
    rows
}

/// All three engines, also those that are off.
fn engines(view: &Engines, now: Duration) -> Vec<(&'static str, Vec<Line>)> {
    vec![
        ("Atropos", moirai(view.moirai.as_deref(), now)),
        ("Lachesis", pieria(view.pieria.as_deref())),
        ("Clotho", clotho(view.cradle.as_deref(), now)),
    ]
}

/// Every section of the board, a blank row between them.
pub fn board(s: &Session, folder: &str, files: &Files, debug: bool, cols: usize) -> Vec<Line> {
    let mut sections = vec![about(s, folder, files, cols), agents(s, cols)];
    if debug {
        let mut rows = vec![title("Engines")];
        match &s.engines {
            None => rows.push(Line::new(Ink::Muted, "reading\u{2026}")),
            Some(view) => {
                for (name, details) in engines(view, s.now) {
                    let named = details.iter().enumerate();
                    rows.extend(
                        named.map(|(n, line)| pair(if n == 0 { name } else { "" }, line, cols)),
                    );
                }
                if let Some(text) = &view.advisory {
                    let line = Line::new(Ink::Waiting, text);
                    rows.extend(line.wrap_words(cols.max(1)));
                }
            }
        }
        sections.push(rows);
    }
    if files.available() {
        sections.push(files.section(cols));
    }
    sections.join(&Line::default())
}

/// Workers in one row, for a window without room for the board.
pub fn workers(s: &Session, cols: usize) -> Option<Line> {
    let mut line = Line::default();
    let current = |worker: &&Worker| s.work.is_some() && !worker.earlier;
    for worker in s.workers.iter().filter(current) {
        let (mark, ink, state) = worker.state(s.now);
        if !line.is_empty() {
            line.push(Ink::Muted, "   ");
        }
        line.append(&mark);
        line.push(Ink::Text, &worker.name);
        line.push(ink, &format!(" {}", state.to_lowercase()));
    }
    (!line.is_empty()).then(|| line.clip(cols))
}

/// One row per engine, for a window without room for the board.
pub fn brief(s: &Session, cols: usize) -> Vec<Line> {
    let Some(view) = &s.engines else {
        return vec![];
    };
    let rows = engines(view, s.now)
        .into_iter()
        .map(|(name, details)| pair(name, &Line::joined(&details, " \u{b7} "), cols));
    rows.collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_summary_beside_the_conversation_costs_tokens_and_leaves_its_size() {
        let mut tally = Tally::default();
        for (seq, request, read) in [(1, 1, 900), (2, 0, 700)] {
            let usage = serde_json::json!({
                "type": "usage", "seq": seq, "run": "r1", "request": request, "attempt": 1,
                "rejected": false, "model": "m", "used": null, "format": "openai-responses",
                "account": null, "sent_ms": 1, "first_ms": 2, "ended_ms": 3, "front_length": 1,
                "front": "a", "reset": null, "plain": 10, "read": read, "written": 0,
                "output": 5, "miss": null,
            });
            tally.add(&serde_json::from_value(usage).unwrap());
        }
        assert_eq!((tally.context, tally.read, tally.output), (915, 1600, 10));
    }

    #[test]
    fn a_quiet_folder_shows_what_is_followed_and_how_much_goes_on() {
        let text = |view: &ClothoView| {
            let rows = clotho(Some(view), Duration::ZERO);
            let rows: Vec<_> = rows.iter().map(Line::text).collect();
            rows.join("\n")
        };
        let view = serde_json::json!({"state":"idle","model":"m","done":0,
            "folder":"/work/quay","active":2,"recent":"The ferry timetable changed."});
        let mut view: ClothoView = serde_json::from_value(view).unwrap();
        let shown = text(&view);
        assert!(!shown.contains("steps"), "{shown}");
        for part in [
            "follows quay",
            "2 active spaces",
            "The ferry timetable changed.",
        ] {
            assert!(shown.contains(part), "{shown}");
        }
        (view.active, view.recent) = (1, None);
        let shown = text(&view);
        assert!(shown.contains("1 active space\nnothing new"), "{shown}");
    }

    #[test]
    fn behavior_whose_judge_keeps_failing_is_not_shown_as_active() {
        let text = |view: &PieriaView| {
            let rows = pieria(Some(view));
            let rows: Vec<_> = rows.iter().map(Line::text).collect();
            rows.join("\n")
        };
        let mut view = PieriaView {
            rules: Some(2),
            ..PieriaView::default()
        };
        assert!(text(&view).starts_with("active \u{b7} 2 rules\ncorrections"));
        (view.failures, view.reason) = (Some(5), Some("the model is unavailable".into()));
        let shown = text(&view);
        let top = "failing \u{b7} 2 rules\nfailed 5 times in a row, the model is unavailable\n";
        assert!(shown.starts_with(top), "{shown}");
        assert!(!shown.contains("active"));
    }

    #[test]
    fn every_engine_shows_its_model_in_the_same_ink() {
        let view = serde_json::json!({"state":"idle","model":"m","done":1});
        let clotho = clotho(
            Some(&serde_json::from_value(view).unwrap()),
            Duration::default(),
        );
        let view = serde_json::json!({"state":"idle","model":"m","done":1,"pending":0});
        let atropos = moirai(
            Some(&serde_json::from_value(view).unwrap()),
            Duration::default(),
        );
        let lachesis = pieria(Some(&PieriaView {
            model: Some("m".into()),
            ..PieriaView::default()
        }));
        for rows in [clotho, atropos, lachesis] {
            assert!(rows.contains(&Line::new(Ink::Text, "m")), "{rows:?}");
        }
    }

    #[test]
    fn a_price_says_what_it_rests_on() {
        let usage = |seq: u64, model: &str, cost: Option<&str>| {
            let mut usage = serde_json::json!({
                "type": "usage", "seq": seq, "run": "r1", "request": 1, "attempt": 1,
                "rejected": false, "model": model, "used": null, "format": "openai-responses",
                "account": null, "sent_ms": 1, "first_ms": 2, "ended_ms": 3, "front_length": 1,
                "front": "a", "reset": null, "plain": 10_000, "read": 100_000, "written": 0,
                "output": 2000, "miss": null,
            });
            if let Some(cost) = cost {
                usage["cost_usd"] = cost.into();
            }
            serde_json::from_value(usage).unwrap()
        };
        let mut tally = Tally::default();
        assert_eq!((spent(&tally), cost(&tally)), (None, None));
        // What the provider charged stands as it is.
        tally.add(&usage(1, "claude-opus-5-6", Some("0.05")));
        assert_eq!(cost(&tally).unwrap(), "$0.05");
        // 0.04 + 0.02 + 0.04 dollars at the list price.
        tally.add(&usage(2, "claude-opus-5-6", None));
        assert_eq!(cost(&tally).unwrap(), "~$0.15");
        assert_eq!(spent(&tally).unwrap(), "in 220k / out 4.0k");
        tally.add(&usage(3, "nobody-knows", None));
        assert_eq!(cost(&tally).unwrap(), "~$0.15+");
        // The model that answered counts, not the one that was asked for.
        let mut other = usage(1, "claude-opus-5-6", None);
        if let psys::protocol::Event::Usage { used, .. } = &mut other {
            *used = Some("nobody-knows".into());
        }
        let mut tally = Tally::default();
        tally.add(&other);
        assert_eq!(cost(&tally), None);
        // Without any price there is none to show, and neither is a free call.
        let mut tally = Tally::default();
        tally.add(&usage(1, "nobody-knows", None));
        assert_eq!(cost(&tally), None);
        let mut tally = Tally::default();
        tally.add(&usage(1, "nobody-knows", Some("0")));
        assert_eq!(cost(&tally), None);
    }

    #[test]
    fn shares_and_counts_stay_short_and_say_nothing_before_the_first_call() {
        let mut tally = Tally::default();
        assert_eq!(context(&tally, Some(1000)), None);
        assert_eq!(cache(&tally), None);
        tally.context = 16_000;
        (tally.read, tally.plain) = (860, 140);
        assert_eq!(context(&tally, Some(200_000)).unwrap(), "ctx 8%");
        assert_eq!(context(&tally, None).unwrap(), "ctx 16.0k");
        assert_eq!(cache(&tally).unwrap(), "cache 86%");
        tally.written = 720;
        assert_eq!(cache(&tally).unwrap(), "cache 50%");
        for (count, text) in [
            (999, "999"),
            (12_345, "12.3k"),
            (999_999, "999k"),
            (1_250_000, "1.2M"),
        ] {
            assert_eq!(tokens(count), text);
        }
    }
}
