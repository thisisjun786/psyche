// SPDX-License-Identifier: AGPL-3.0-only
//! What a run is doing now: one calm phrase for it and one row for each worker.
use crate::style::{Ink, Line};
use psys::protocol::Outcome;
use std::time::Duration;

/// A phrase stays this long after its tool returned, so quick tools do not flicker.
const LINGER: Duration = Duration::from_secs(2);
/// Half a pulse of the dot.
pub const BEAT: Duration = Duration::from_millis(500);

pub struct Work {
    since: Duration,
    /// Tools that are running, by call.
    tools: Vec<(String, String)>,
    /// What one of them shows for the moment, by call.
    shown: Option<(String, Shown)>,
    /// The tool that returned last, and when.
    last: Option<(String, Duration)>,
    writing: bool,
}

struct Shown {
    line: Option<String>,
    /// Since when it has been silent, once that is worth telling.
    silent: Option<Duration>,
}

pub struct Worker {
    call: String,
    pub name: String,
    pub task: String,
    /// The end of its session's name, enough to tell two workers apart.
    pub id: Option<String>,
    /// It belongs to work that is over.
    pub earlier: bool,
    tool: Option<String>,
    since: Duration,
    ended: Option<(Outcome, Duration)>,
}

/// What a person would call the use of this tool.
fn phrase(tool: &str) -> String {
    match tool {
        "read" | "ls" | "find" | "grep" => "Inspecting files",
        "write" | "edit" => "Editing files",
        "shell" => "Running command",
        "web_search" | "web_fetch" => "Searching the web",
        "delegate" => "Starting an agent",
        "engine_status" => "Checking the engines",
        "work_list" => "Tracking the work",
        "task_output" => "Checking background work",
        "task_stop" => "Stopping background work",
        _ => return format!("Using {tool}"),
    }
    .into()
}

pub fn elapsed(time: Duration) -> String {
    match time.as_secs() {
        s @ 0..60 => format!("{s}s"),
        s @ 60..3600 => format!("{}m {:02}s", s / 60, s % 60),
        s => format!("{}h {:02}m", s / 3600, s % 3600 / 60),
    }
}

/// The dot of something alive. Without color it still changes its shape.
pub fn pulse(now: Duration) -> Line {
    if (now.as_millis() / BEAT.as_millis()).is_multiple_of(2) {
        Line::new(Ink::Accent, "\u{25cf} ")
    } else {
        Line::new(Ink::Muted, "\u{25cb} ")
    }
}

impl Work {
    pub fn new(now: Duration) -> Self {
        Self {
            since: now,
            tools: Vec::new(),
            shown: None,
            last: None,
            writing: false,
        }
    }

    pub fn started(&mut self, call: &str, tool: &str) {
        self.writing = false;
        self.tools.push((call.into(), tool.into()));
    }

    /// `quiet` counts whole seconds without output.
    pub fn printed(&mut self, call: &str, lines: Vec<String>, quiet: Option<u64>, now: Duration) {
        if self.tools.iter().any(|(own, _)| own == call) {
            let silent = quiet.map(|s| now.saturating_sub(Duration::from_secs(s)));
            let line = lines.into_iter().next_back();
            self.shown = Some((call.into(), Shown { line, silent }));
        }
    }

    /// The last line of a running command, or how long it has been silent.
    pub fn detail(&self, now: Duration) -> Option<(Ink, String)> {
        let (_, shown) = self.shown.as_ref()?;
        match shown.silent {
            Some(since) => Some((
                Ink::Waiting,
                format!("no output for {}", elapsed(now.saturating_sub(since))),
            )),
            None => Some((Ink::Muted, shown.line.clone()?)),
        }
    }

    pub fn ended(&mut self, call: &str, now: Duration) {
        self.shown.take_if(|(own, _)| own == call);
        if let Some(at) = self.tools.iter().position(|(c, _)| c == call) {
            self.last = Some((self.tools.remove(at).1, now));
        }
    }

    pub fn wrote(&mut self) {
        self.writing = true;
    }

    /// The model reads something new and thinks again.
    pub fn redirected(&mut self) {
        self.writing = false;
        self.last = None;
    }

    pub fn elapsed(&self, now: Duration) -> String {
        elapsed(now.saturating_sub(self.since))
    }

    /// The main agent's own work, without the workers it waits for.
    pub fn phrase(&self, now: Duration) -> String {
        let own = |(_, tool): &&(String, String)| tool != "delegate";
        if let Some((_, tool)) = self.tools.iter().rev().find(own) {
            return phrase(tool);
        }
        if self.writing {
            return "Writing".into();
        }
        match &self.last {
            Some((tool, at)) if tool != "delegate" && now.saturating_sub(*at) < LINGER => {
                phrase(tool)
            }
            _ if !self.tools.is_empty() => "Waiting for agents".into(),
            _ => "Thinking".into(),
        }
    }
}

impl Worker {
    pub fn new(call: String, name: String, task: String, now: Duration) -> Self {
        Self {
            call,
            name,
            task,
            id: None,
            earlier: false,
            tool: None,
            since: now,
            ended: None,
        }
    }

    /// Whether it serves this call. A later run can use the same name again.
    pub fn serves(&self, call: &str) -> bool {
        self.running() && self.call == call
    }

    /// Its session ends in 32 digits. The first six are enough here.
    pub fn known_as(&mut self, session: &str) {
        let end = session.rsplit('-').next().unwrap_or(session);
        self.id = Some(end.chars().take(6).collect());
    }

    pub fn running(&self) -> bool {
        self.ended.is_none()
    }

    pub fn uses(&mut self, tool: Option<String>) {
        self.tool = tool;
    }

    pub fn end(&mut self, outcome: Outcome, now: Duration) {
        self.ended.get_or_insert((outcome, now));
    }

    pub fn elapsed(&self, now: Duration) -> String {
        let end = self.ended.map_or(now, |(_, at)| at);
        elapsed(end.saturating_sub(self.since))
    }

    /// Its mark, and its state in one or two words.
    pub fn state(&self, now: Duration) -> (Line, Ink, String) {
        let mark = |ink, mark: &str| Line::new(ink, format!("{mark} "));
        match self.ended {
            None => {
                let doing = self.tool.as_deref().map(phrase);
                let doing = doing.unwrap_or_else(|| "Thinking".into());
                (pulse(now), Ink::Accent, doing)
            }
            Some((Outcome::Done, _)) => (mark(Ink::Added, "\u{2713}"), Ink::Muted, "done".into()),
            Some((Outcome::Cut, _)) => (mark(Ink::Muted, "-"), Ink::Muted, "stopped".into()),
            Some((Outcome::Unknown, _)) => {
                (mark(Ink::Waiting, "!"), Ink::Waiting, "unknown".into())
            }
            Some(_) => (mark(Ink::Failed, "\u{2715}"), Ink::Failed, "failed".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn at(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    #[test]
    fn the_phrase_follows_the_newest_tool_and_outlives_a_quick_one() {
        let mut work = Work::new(at(1000));
        assert_eq!(work.phrase(at(1000)), "Thinking");
        work.started("1", "read");
        work.started("2", "shell");
        assert_eq!(work.phrase(at(1100)), "Running command");
        work.ended("2", at(1200));
        assert_eq!(work.phrase(at(1200)), "Inspecting files");
        work.ended("1", at(1300));
        assert_eq!(work.phrase(at(3200)), "Inspecting files");
        assert_eq!(work.phrase(at(3300)), "Thinking");
        work.started("3", "delegate");
        assert_eq!(work.phrase(at(3300)), "Waiting for agents");
        work.wrote();
        assert_eq!(work.phrase(at(3300)), "Writing");
        work.started("4", "send_mail");
        assert_eq!(work.phrase(at(3300)), "Using send_mail");
        assert_eq!(work.elapsed(at(66_000)), "1m 05s");
    }

    #[test]
    fn a_running_command_shows_its_last_line_or_its_silence() {
        let mut work = Work::new(at(0));
        let lines = || vec!["one".into(), "two".into()];
        work.printed("1", lines(), None, at(0));
        assert_eq!(work.detail(at(0)), None);
        work.started("1", "shell");
        work.printed("1", lines(), None, at(500));
        assert_eq!(work.detail(at(500)), Some((Ink::Muted, "two".into())));
        work.printed("1", lines(), Some(30), at(31_000));
        let silent = work.detail(at(41_000));
        assert_eq!(silent, Some((Ink::Waiting, "no output for 40s".into())));
        work.ended("1", at(42_000));
        assert_eq!(work.detail(at(42_000)), None);
    }

    #[test]
    fn a_finished_worker_keeps_its_time() {
        let mut worker = Worker::new("c".into(), "mapper".into(), "Map it".into(), at(0));
        worker.uses(Some("grep".into()));
        assert_eq!(worker.state(at(0)).2, "Inspecting files");
        worker.uses(None);
        assert_eq!(worker.state(at(0)).2, "Thinking");
        assert_ne!(worker.state(at(0)).0, worker.state(at(500)).0);
        worker.end(Outcome::Failed, at(12_000));
        worker.end(Outcome::Done, at(13_000));
        assert_eq!(worker.state(at(0)).2, "failed");
        assert_eq!(worker.elapsed(at(90_000)), "12s");
        assert_eq!(elapsed(at(3_720_000)), "1h 02m");
    }
}
