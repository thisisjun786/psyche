// SPDX-License-Identifier: AGPL-3.0-only
//! The board beside the conversation, and its short form for a narrow window.
use crate::{
    activity::pulse,
    files::Files,
    session::{Engines, Session},
    style::{Ink, Line},
};
use psys::protocol::{
    ContactPreference, CradleView, EngineCall, EngineState, MoiraiView, PieriaView, Tally,
};
use std::time::Duration;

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

fn title(text: &str) -> Line {
    Line::new(Ink::Mark, text)
}

fn pair(name: &str, value: &Line, cols: usize) -> Line {
    let mut line = Line::new(Ink::Muted, format!("{name:<NAME$}"));
    line.append(value);
    line.shorten(cols)
}

/// `left` with `right` at the end of the row. The end keeps its place.
fn ends(left: &Line, right: &Line, cols: usize) -> Line {
    let mut line = left.shorten(cols.saturating_sub(right.width() + 1));
    let gap = cols.saturating_sub(line.width() + right.width());
    line.push(Ink::Text, &" ".repeat(gap));
    line.append(right);
    line.clip(cols)
}

fn about(s: &Session, folder: &str, files: &Files, cols: usize) -> Vec<Line> {
    let text = |value: &str| Line::new(Ink::Text, value);
    let muted = |value: &str| Line::new(Ink::Muted, value);
    let mut rows = vec![title("Session"), pair("Folder", &text(folder), cols)];
    if let Some(branch) = files.branch() {
        rows.push(pair("Branch", &text(branch), cols));
    }
    let model = s.model.as_deref().unwrap_or("pending");
    let effort = s.effort.as_deref().unwrap_or("default");
    let model = text(model).with(Ink::Muted, format!("  {effort} effort"));
    rows.push(pair("Model", &model, cols));
    if s.planning {
        let mode = Line::new(Ink::Mark, "PLAN").with(Ink::Muted, "  reads and lookups only");
        rows.push(pair("Mode", &mode, cols));
    }
    rows.push(pair("ID", &muted(&s.name), cols));
    let tally = &s.tally;
    let mut spent = vec![("read", tally.read), ("plain", tally.plain)];
    if tally.written > 0 {
        spent.push(("written", tally.written));
    }
    spent.push(("out", tally.output));
    let mut line = Line::default();
    for (name, count) in spent {
        if !line.is_empty() {
            line.push(Ink::Muted, "  ");
        }
        line.push(Ink::Muted, &format!("{name} "));
        line.push(Ink::Text, &tokens(count));
    }
    // A long breakdown continues under its own column.
    let room = cols.saturating_sub(NAME).max(1);
    for (n, part) in line.wrap_words(room).iter().enumerate() {
        rows.push(pair(if n == 0 { "Tokens" } else { "" }, part, cols));
    }
    rows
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
    for worker in &s.workers {
        let (mut line, ink, state) = worker.state(s.now);
        line.push(Ink::Text, &worker.name);
        line.push(ink, &format!("  {state}"));
        rows.push(ends(&line, &muted(worker.elapsed(s.now)), cols));
        rows.push(muted(format!("  {}", worker.task)).shorten(cols));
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
fn call(call: &EngineCall) -> String {
    match (call.input, call.output) {
        (Some(input), Some(output)) => {
            format!(
                "{}, {} in, {} out",
                call.step,
                tokens(input),
                tokens(output)
            )
        }
        _ => call.step.clone(),
    }
}

fn moirai(view: Option<&MoiraiView>, now: Duration) -> [Line; 3] {
    let Some(view) = view else {
        return [
            Line::new(Ink::Muted, "off"),
            Line::default(),
            Line::default(),
        ];
    };
    let spent = view
        .latest
        .as_ref()
        .map_or_else(String::new, |latest| format!("  {}", call(latest)));
    [
        state(view.state, view.reason.as_deref(), now),
        Line::new(
            Ink::Muted,
            format!("{} done, {} pending", view.done, view.pending),
        ),
        Line::new(Ink::Text, &view.model).with(Ink::Muted, spent),
    ]
}

fn pieria(view: Option<&PieriaView>) -> [Line; 3] {
    let Some(view) = view else {
        return [
            Line::new(Ink::Muted, "off"),
            Line::default(),
            Line::default(),
        ];
    };
    let rules = match view.rules {
        Some(1) => Line::new(Ink::Text, "1 rule applies"),
        Some(n) => Line::new(Ink::Text, format!("{n} rules apply")),
        None => Line::new(Ink::Muted, "corrections off"),
    };
    let rules = match view.proposed {
        Some(n @ 1..) => rules.with(Ink::Waiting, format!("  {n} to approve")),
        _ => rules,
    };
    let initiative = match view.initiative {
        None => "check-ins off",
        Some(ContactPreference::Open) => "check-ins open",
        Some(ContactPreference::NotificationsOff) => "notifications off",
        Some(ContactPreference::Quiet) => "quiet",
        Some(ContactPreference::Stopped) => "check-ins stopped",
    };
    let mut second = Line::new(Ink::Muted, initiative);
    if let Some(latest) = &view.latest {
        second.push(Ink::Muted, &format!("  {}, {}", latest.step, latest.model));
    }
    let last = view.correction.as_ref().map_or_else(Line::default, |text| {
        Line::new(Ink::Muted, "last  ").with(Ink::Text, text)
    });
    [rules, second, last]
}

fn cradle(view: Option<&CradleView>, now: Duration) -> [Line; 3] {
    let Some(view) = view else {
        return [
            Line::new(Ink::Muted, "off"),
            Line::default(),
            Line::default(),
        ];
    };
    let step = match &view.latest {
        Some(latest) => Line::new(Ink::Text, &latest.step),
        None => Line::new(Ink::Muted, format!("{} steps", view.done)),
    };
    [
        state(view.state, view.reason.as_deref(), now),
        step,
        Line::new(Ink::Muted, &view.model),
    ]
}

fn engines(view: &Engines, now: Duration) -> [(&'static str, [Line; 3]); 3] {
    [
        ("Moirai", moirai(view.moirai.as_deref(), now)),
        ("Pieria", pieria(view.pieria.as_deref())),
        ("Cradle", cradle(view.cradle.as_deref(), now)),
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
                    let details = details.iter().filter(|line| !line.is_empty());
                    let named = details.enumerate();
                    rows.extend(
                        named.map(|(n, line)| pair(if n == 0 { name } else { "" }, line, cols)),
                    );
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
    for worker in s.workers.iter().filter(|_| s.work.is_some()) {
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
        .map(|(name, details)| pair(name, &Line::joined(&details, " \u{b7} "), cols));
    rows.into()
}

#[cfg(test)]
mod tests {
    use super::*;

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
