// SPDX-License-Identifier: AGPL-3.0-only
//! What a run is doing now: one calm phrase for it and one row for each worker.
use crate::{
    editor::printable,
    style::{Ink, Line},
};
use psys::protocol::Outcome;
use std::time::Duration;

/// A phrase stays this long after its tool returned, so quick tools do not flicker.
const LINGER: Duration = Duration::from_secs(2);
/// Half a pulse of the dot.
pub const BEAT: Duration = Duration::from_millis(500);

pub struct Work {
    since: Duration,
    /// Tools that are running.
    tools: Vec<Use>,
    /// What one of them shows for the moment, by call.
    shown: Option<(String, Shown)>,
    /// The tool that returned last, and when.
    last: Option<(Use, Duration)>,
    /// The last thing that was done, in the past tense.
    milestone: Option<String>,
    /// The open item of the model's own list, such as `2/4 Check the page`.
    plan: Option<String>,
    /// Tool calls so far.
    steps: usize,
    writing: bool,
}

struct Shown {
    line: Option<String>,
    /// Since when it has been silent, once that is worth telling.
    silent: Option<Duration>,
}

/// One use of a tool.
struct Use {
    call: String,
    tool: String,
    /// Its file, command or task, if core named it.
    about: Option<String>,
}

pub struct Worker {
    call: String,
    pub name: String,
    pub task: String,
    /// Set if it is not the main agent's.
    pub model: Option<String>,
    /// The end of its session's name, enough to tell two workers apart.
    pub id: Option<String>,
    /// It belongs to work that is over.
    pub earlier: bool,
    tool: Option<String>,
    since: Duration,
    ended: Option<(Outcome, Duration)>,
}

/// What a person would call the use of this tool.
fn phrase(tool: &str, about: Option<&str>) -> String {
    let known = match (tool, about) {
        ("read", Some(it)) => format!("Reading {it}"),
        ("ls", Some(it)) => format!("Listing {it}"),
        ("find" | "grep", Some(it)) => format!("Searching for {it}"),
        ("write", Some(it)) => format!("Writing {it}"),
        ("edit", Some(it)) => format!("Editing {it}"),
        ("shell", Some(it)) => format!("Running: {it}"),
        ("web_search", Some(it)) => format!("Searching the web for {it}"),
        ("web_fetch", Some(it)) => format!("Opening {it}"),
        ("read" | "ls" | "find" | "grep", None) => "Inspecting files".into(),
        ("write" | "edit", None) => "Editing files".into(),
        ("shell", None) => "Running command".into(),
        ("web_search" | "web_fetch", None) => "Searching the web".into(),
        ("delegate", _) => "Starting an agent".into(),
        ("engine_status", _) => "Checking the engines".into(),
        ("tool_help", _) => "Reading about a tool".into(),
        ("product_guide", _) => "Reading the manual".into(),
        ("work_list", _) => "Tracking the work".into(),
        ("task_output", _) => "Checking background work".into(),
        ("task_stop", _) => "Stopping background work".into(),
        ("find_tools", _) => "Looking for a tool".into(),
        ("call_tool", _) => "Using a connected tool".into(),
        ("look_back", _) => "Looking back".into(),
        ("originals", _) => "Looking at messages and screens".into(),
        ("browser", _) => "Using the browser".into(),
        ("forge", _) => "Working with the Git server".into(),
        ("provider_auth", _) => "Looking after sign-ins".into(),
        _ => format!("Using {tool}"),
    };
    printable(&known).replace('\n', " ")
}

/// What a finished use of a tool did. A failed one changed nothing, except that
/// a command did run.
fn milestone(tool: &str, about: &str, outcome: Outcome) -> Option<String> {
    let did = match (tool, outcome) {
        ("shell", Outcome::Done | Outcome::Failed) => "ran",
        (_, Outcome::Done) => match tool {
            "read" => "read",
            "ls" => "listed",
            "find" | "grep" => "searched for",
            "write" => "wrote",
            "edit" => "edited",
            "web_search" => "searched the web for",
            "web_fetch" => "opened",
            _ => return None,
        },
        _ => return None,
    };
    Some(printable(&format!("{did} {about}")).replace('\n', " "))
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
            milestone: None,
            plan: None,
            steps: 0,
            writing: false,
        }
    }

    pub fn started(&mut self, call: &str, tool: &str, about: Option<String>) {
        self.writing = false;
        self.steps += 1;
        self.tools.push(Use {
            call: call.into(),
            tool: tool.into(),
            about,
        });
    }

    /// `quiet` counts whole seconds without output.
    pub fn printed(&mut self, call: &str, lines: Vec<String>, quiet: Option<u64>, now: Duration) {
        if self.tools.iter().any(|used| used.call == call) {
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

    pub fn ended(&mut self, call: &str, outcome: Outcome, now: Duration) {
        self.shown.take_if(|(own, _)| own == call);
        let Some(at) = self.tools.iter().position(|u| u.call == call) else {
            return;
        };
        let used = self.tools.remove(at);
        if used.tool == "work_list" {
            // Core keeps the earlier list if it refuses this one.
            if outcome == Outcome::Done {
                self.plan.clone_from(&used.about);
            }
        } else if let Some(about) = &used.about {
            self.milestone = milestone(&used.tool, about, outcome).or(self.milestone.take());
        }
        self.last = Some((used, now));
    }

    pub fn wrote(&mut self) {
        self.writing = true;
    }

    /// What the model wrote was a note beside its next tools.
    pub fn noted(&mut self) {
        self.writing = false;
    }

    /// The model reads something new and thinks again. What it did or planned
    /// before may no longer be what the person wants.
    pub fn redirected(&mut self) {
        self.writing = false;
        self.last = None;
        self.milestone = None;
        self.plan = None;
    }

    /// A message was withdrawn. A label can quote it, so only the names of the
    /// tools and the count stay.
    pub fn forgot(&mut self) {
        self.shown = None;
        self.milestone = None;
        self.plan = None;
        let last = self.last.iter_mut().map(|(used, _)| used);
        for used in self.tools.iter_mut().chain(last) {
            used.about = None;
        }
    }

    pub fn elapsed(&self, now: Duration) -> String {
        elapsed(now.saturating_sub(self.since))
    }

    /// The main agent's own work, without the workers it waits for.
    pub fn phrase(&self, now: Duration) -> String {
        let show = |used: &Use| phrase(&used.tool, used.about.as_deref());
        if let Some(used) = self.tools.iter().rev().find(|u| u.tool != "delegate") {
            return show(used);
        }
        if self.writing {
            return "Writing".into();
        }
        match &self.last {
            Some((used, at)) if used.tool != "delegate" && now.saturating_sub(*at) < LINGER => {
                show(used)
            }
            _ if !self.tools.is_empty() => "Waiting for agents".into(),
            _ => self.thinking(),
        }
    }

    /// Between tools the last known place stays, so a long thought still says
    /// how far the work has come.
    fn thinking(&self) -> String {
        let mut text = String::from("Thinking");
        if let Some(plan) = &self.plan {
            text += &format!(" \u{b7} {}", printable(plan).replace('\n', " "));
        } else if self.steps > 0 {
            text += &format!(" \u{b7} step {}", self.steps);
            if let Some(done) = &self.milestone {
                text += &format!(" \u{b7} last: {done}");
            }
        }
        text
    }
}

impl Worker {
    pub fn new(call: String, name: String, task: String, now: Duration) -> Self {
        Self {
            call,
            name,
            task,
            model: None,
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
                let doing = self.tool.as_deref().map(|tool| phrase(tool, None));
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
        work.started("1", "read", None);
        work.started("2", "shell", None);
        assert_eq!(work.phrase(at(1100)), "Running command");
        work.ended("2", Outcome::Done, at(1200));
        assert_eq!(work.phrase(at(1200)), "Inspecting files");
        work.ended("1", Outcome::Done, at(1300));
        assert_eq!(work.phrase(at(3200)), "Inspecting files");
        assert_eq!(work.phrase(at(3300)), "Thinking \u{b7} step 2");
        work.started("3", "delegate", None);
        assert_eq!(work.phrase(at(3300)), "Waiting for agents");
        work.wrote();
        assert_eq!(work.phrase(at(3300)), "Writing");
        work.started("4", "send_mail", None);
        assert_eq!(work.phrase(at(3300)), "Using send_mail");
        assert_eq!(work.elapsed(at(66_000)), "1m 05s");
    }

    #[test]
    fn a_running_command_shows_its_last_line_or_its_silence() {
        let mut work = Work::new(at(0));
        let lines = || vec!["one".into(), "two".into()];
        work.printed("1", lines(), None, at(0));
        assert_eq!(work.detail(at(0)), None);
        work.started("1", "shell", None);
        work.printed("1", lines(), None, at(500));
        assert_eq!(work.detail(at(500)), Some((Ink::Muted, "two".into())));
        work.printed("1", lines(), Some(30), at(31_000));
        let silent = work.detail(at(41_000));
        assert_eq!(silent, Some((Ink::Waiting, "no output for 40s".into())));
        work.ended("1", Outcome::Done, at(42_000));
        assert_eq!(work.detail(at(42_000)), None);
    }

    #[test]
    fn a_long_thought_keeps_the_last_milestone_and_the_open_item() {
        let mut work = Work::new(at(0));
        let mut step = 0;
        let mut run = |work: &mut Work, tool: &str, about: &str, outcome| {
            step += 1;
            let call = step.to_string();
            work.started(&call, tool, Some(about.into()));
            let doing = work.phrase(at(0));
            work.ended(&call, outcome, at(0));
            doing
        };
        let later = at(270_000);
        assert_eq!(
            run(&mut work, "edit", "renderer.js", Outcome::Done),
            "Editing renderer.js"
        );
        assert_eq!(
            work.phrase(later),
            "Thinking \u{b7} step 1 \u{b7} last: edited renderer.js"
        );
        // A refused edit did not happen, but a failing test did run.
        run(&mut work, "edit", "other.js", Outcome::Failed);
        assert!(
            work.phrase(later)
                .ends_with("step 2 \u{b7} last: edited renderer.js")
        );
        assert_eq!(
            run(&mut work, "shell", "node --test", Outcome::Failed),
            "Running: node --test"
        );
        assert!(
            work.phrase(later)
                .ends_with("step 3 \u{b7} last: ran node --test")
        );

        let list = "2/4 Verifying in browser";
        assert_eq!(
            run(&mut work, "work_list", list, Outcome::Done),
            "Tracking the work"
        );
        assert_eq!(work.phrase(later), format!("Thinking \u{b7} {list}"));
        run(&mut work, "work_list", "1/1 Refused", Outcome::Failed);
        run(&mut work, "read", "a\nb\u{1b}", Outcome::Done);
        assert_eq!(work.phrase(later), format!("Thinking \u{b7} {list}"));
        // A finished list names no item, so the last milestone returns.
        work.started("end", "work_list", None);
        work.ended("end", Outcome::Done, at(0));
        let shown = work.phrase(later);
        assert!(
            shown.contains("last: read a b") && !shown.contains('\u{1b}'),
            "{shown}"
        );
        // New words make the earlier place stale.
        work.redirected();
        assert_eq!(work.phrase(later), "Thinking \u{b7} step 7");
    }

    #[test]
    fn a_withdrawal_takes_every_label_and_keeps_the_count() {
        let mut work = Work::new(at(0));
        for (call, tool) in [("1", "work_list"), ("2", "read"), ("3", "edit")] {
            work.started(call, tool, Some("alice.txt".into()));
            if call != "3" {
                work.ended(call, Outcome::Done, at(0));
            }
        }
        work.forgot();
        assert_eq!(work.phrase(at(0)), "Editing files");
        // The tool that was running does not bring its label back.
        work.ended("3", Outcome::Done, at(0));
        assert_eq!(work.phrase(at(0)), "Editing files");
        assert_eq!(work.phrase(at(9000)), "Thinking \u{b7} step 3");
        work.started("4", "read", Some("b.txt".into()));
        assert_eq!(work.phrase(at(9000)), "Reading b.txt");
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
