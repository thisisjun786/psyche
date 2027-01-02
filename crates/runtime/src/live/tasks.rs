// SPDX-License-Identifier: AGPL-3.0-only
//! Work that goes on beside the conversation. A background command has passed
//! the same gate and has the same launch receipt as any other. Only its call
//! settles early, with a handle. Marks in the journal say which receipts are
//! still in use, so recovery never mistakes one for finished work.
use super::driver::Driver;
use super::outline::{condense, condensed};
use super::*;
use psys_loop::Mark;
use psys_session_journal::tools::{Launched, Output, Running};
use psys_types::{ActResult, Block, Call, Cancel, Entry, How as Outcome, Item, Seen, Stop, Tool};
use serde::Deserialize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// The read-only tool that shows background work.
pub const OUTPUT: &str = "task_output";
/// The tool that ends it.
pub const STOP: &str = "task_stop";
// No plug can have this name, since a plug's name is lower case.
pub(super) const NOTE: &str = "Icarus-task";
/// The errors and the end of an output that a handle shows.
const SHOWN: usize = 8 * 1024;
/// The same that the journal keeps for a finished command.
const SAVED: usize = 16 * 1024;
const MAX_WAIT: u64 = 300;
/// Silence worth telling about a command that still runs.
const SILENT: Duration = Duration::from_secs(30);

/// Include these beside a tool that can run in the background, and beside
/// `delegate`. Both only read or end work that was already allowed.
pub fn task_tools() -> Vec<Tool> {
    let id = |about: &str| {
        serde_json::json!({
            "type":"string","minLength":1,"description":format!("A task id or a child's name.{about}")
        })
    };
    let tool = |name: &str, about: &str, required: &[&str], properties| {
        Tool {
        name: name.into(),
        about: about.into(),
        schema: Json(
            serde_json::json!({
                "type":"object","additionalProperties":false,"required":required,"properties":properties
            })
            .to_string(),
        ),
    }
    };
    vec![
        tool(
            OUTPUT,
            "Show how work in the background is going and the end of its output. Without wait it returns at once. Go on with other work instead of asking again and again.",
            &[],
            serde_json::json!({
                "id": id(" Omit to list everything."),
                "wait": {"type":"integer","minimum":1,"maximum":MAX_WAIT,
                    "description":"Wait up to this many seconds for it to end."}
            }),
        ),
        tool(
            STOP,
            "End a background command with everything it started, or a child.",
            &["id"],
            serde_json::json!({"id": id("")}),
        ),
    ]
}

pub(super) fn serves(tool: &str) -> bool {
    matches!(tool, OUTPUT | STOP)
}

pub(super) const STRANDED: &str =
    "Not started. This session cannot follow background work. Run the command without background.";

/// Whether this command asks to go on after its call was answered.
pub(super) fn detaches(call: &Call) -> bool {
    call.tool == "shell" && detached(&call.args)
}

/// Whether a `shell` call with these arguments only starts its command. An
/// answer that says it worked then proves the start alone.
pub fn detached(args: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(args).is_ok_and(|args| args["background"] == true)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Ask {
    id: Option<String>,
    wait: Option<u64>,
}

#[derive(Clone, Debug)]
struct End {
    how: Outcome,
    /// The model ended it itself, so starting it again is no blind repeat.
    asked: bool,
    text: String,
    after: Option<Duration>,
}

/// What the driver and a call that waits for the task both look at.
#[derive(Clone)]
struct Task {
    /// The journal line of its launch receipt.
    index: usize,
    receipt: Launched,
    call: Option<Call>,
    output: Output,
    started: Instant,
    stop: Cancel,
    /// The model used the tool that ends it.
    asked: Arc<AtomicBool>,
    end: watch::Sender<Option<End>>,
    /// Its worker has reported, even if the journal could not take it.
    collected: bool,
    /// The model knows how it ended.
    told: Arc<AtomicBool>,
}

pub(super) struct Tasks {
    list: Vec<Task>,
    /// Launches whose end nobody could confirm when they were stopped.
    unproven: Vec<Launched>,
    /// Whether `list` also holds what the journal says about earlier ones.
    loaded: bool,
    sender: mpsc::UnboundedSender<(usize, ActResult)>,
    ended: mpsc::UnboundedReceiver<(usize, ActResult)>,
}

impl Default for Tasks {
    fn default() -> Self {
        let (sender, ended) = mpsc::unbounded_channel();
        Self {
            list: vec![],
            unproven: vec![],
            loaded: false,
            sender,
            ended,
        }
    }
}

impl Drop for Tasks {
    fn drop(&mut self) {
        // Each worker's own task still owns the handle and finishes the stop.
        self.signal();
    }
}

fn outcome(result: ActResult) -> (Outcome, String) {
    match result {
        // Only a tool that looks back quotes and only one that reads returns
        // files, and none of those runs here.
        ActResult::Completed(text)
        | ActResult::Quoted { text, .. }
        | ActResult::Attached { text, .. } => (Outcome::Done, text),
        ActResult::Failed(text) => (Outcome::Failed, text),
        ActResult::Stopped { gone: true, text } => (Outcome::Cut, text),
        ActResult::Stopped { gone: false, text } => (Outcome::Unknown, text),
        ActResult::Interrupted => (Outcome::Cut, String::new()),
        ActResult::Unknown => (Outcome::Unknown, String::new()),
        ActResult::Blocked => (Outcome::Blocked, String::new()),
    }
}

const OUTCOMES: [(Outcome, &str); 5] = [
    (Outcome::Done, "done"),
    (Outcome::Failed, "failed"),
    (Outcome::Cut, "stopped"),
    (Outcome::Blocked, "blocked"),
    (Outcome::Unknown, "unknown"),
];

fn name(how: Outcome) -> &'static str {
    let known = OUTCOMES.iter().find(|(other, _)| *other == how);
    known.expect("every outcome has a name").1
}

/// What a report says about a command that has ended.
const ENDS: [(Outcome, &str); 5] = [
    (Outcome::Done, "finished"),
    (Outcome::Failed, "failed"),
    (Outcome::Cut, "was stopped, so its effects may be partial"),
    (Outcome::Blocked, "was blocked"),
    (
        Outcome::Unknown,
        "was interrupted and its outcome is unknown",
    ),
];
/// How a report names a command whose call is gone.
const EARLIER: &str = "an earlier call";

/// What the journal calls a command that a time limit, the person or the host
/// ended.
const CUT: &str = "cut";

/// The command that this answer to its call or this report names.
pub(super) fn named(text: &str) -> Option<&str> {
    let title = text.lines().next()?;
    let title = title.strip_prefix("Started ").unwrap_or(title);
    let id = title.split(' ').next()?;
    id.starts_with("task-").then_some(id)
}

/// Whether this report says that its command ended well.
pub(super) fn finished(report: &str) -> bool {
    let title = report.lines().next().unwrap_or_default();
    title.contains("` finished after ")
}

/// The id of the background command that this `shell` call started, by its
/// answer. Nobody knows yet how that command ends.
pub fn task_started<'a>(args: &str, answer: &'a str) -> Option<&'a str> {
    named(answer).filter(|_| detached(args) && answer.starts_with("Started "))
}

/// Follows what a journal tells about the end of its background commands. Pass
/// every item in order. What a command printed never counts.
#[derive(Default)]
pub struct TaskEnds<'a> {
    /// How many lines of the answer to an open call are about a command.
    looks: std::collections::BTreeMap<&'a str, usize>,
}

impl<'a> TaskEnds<'a> {
    /// The background commands that this item says have ended, and how.
    pub fn read(&mut self, item: &'a Item) -> Vec<(&'a str, Outcome)> {
        match &item.event {
            Entry::Answer { answer, .. } => {
                for block in &answer.blocks {
                    let Block::Call { id, tool, args, .. } = block else {
                        continue;
                    };
                    // A provider may use the ID of an earlier call again.
                    self.looks.remove(id.as_str());
                    if serves(tool) {
                        // About one command only the first line is no output of it.
                        let args = serde_json::from_str::<serde_json::Value>(&args.0);
                        let one = args.is_ok_and(|args| args["id"].is_string());
                        self.looks.insert(id, if one { 1 } else { usize::MAX });
                    }
                }
                vec![]
            }
            Entry::ToolResult { id, text, .. } | Entry::LateTool { id, text, .. } => {
                let lines = self.looks.remove(id.as_str()).unwrap_or_default();
                text.lines().take(lines).filter_map(task_end).collect()
            }
            Entry::Note(name, note) => task_noted(name, &note.text).into_iter().collect(),
            _ => vec![],
        }
    }
}

/// The background command that this line of an answer of [`OUTPUT`] or [`STOP`]
/// says has ended, and how. Without an `id` each line of such an answer is about
/// one command. With one only the first is, and the rest is what it printed.
fn task_end(line: &str) -> Option<(&str, Outcome)> {
    let id = named(line)?;
    let rest = line.strip_prefix(id)?.strip_prefix(' ')?;
    // The command itself can hold any text, so only what follows it counts.
    let state = match rest.rfind("` ") {
        Some(at) => &rest[at + 2..],
        None => rest.strip_prefix(EARLIER)?.trim_start(),
    };
    ended(state).map(|how| (id, how))
}

/// The same for a note that the runtime left in the conversation.
fn task_noted<'a>(name: &str, note: &'a str) -> Option<(&'a str, Outcome)> {
    let note = note.strip_prefix("Background ").filter(|_| name == NOTE)?;
    let id = named(note)?;
    ended(note.strip_prefix(id)?.trim_start()).map(|how| (id, how))
}

fn ended(state: &str) -> Option<Outcome> {
    let mut ends = ENDS.iter();
    ends.find(|(_, words)| state.starts_with(words))
        .map(|(how, _)| *how)
}

/// The journal's own line for the end of a background command.
pub(super) fn end_mark(index: usize, how: Outcome, asked: bool, text: &str) -> String {
    let how = if how == Outcome::Cut && !asked {
        CUT
    } else {
        name(how)
    };
    format!("background-end {index} {how} {text}")
}

impl Task {
    fn id(&self) -> String {
        format!("task-{}", self.index + 1)
    }

    fn running(&self) -> bool {
        self.end.borrow().is_none()
    }

    /// The command itself, on one line.
    fn title(&self) -> String {
        let Some(call) = &self.call else {
            return EARLIER.into();
        };
        let args = serde_json::from_str::<serde_json::Value>(&call.args).unwrap_or_default();
        let what = args["command"].as_str().unwrap_or(&call.args);
        let line = what.split_whitespace().collect::<Vec<_>>().join(" ");
        format!("{} `{}`", call.tool, crate::compact::clip(&line, 80))
    }

    fn state(&self) -> String {
        if let Some(end) = &*self.end.borrow() {
            let how = ENDS.iter().find(|(how, _)| *how == end.how);
            let how = how.expect("every outcome has words").1;
            return match end.after {
                Some(after) => format!("{how} after {} s", after.as_secs()),
                None => how.into(),
            };
        }
        let mut state = format!("is running for {} s", self.started.elapsed().as_secs());
        let quiet = self.output.quiet();
        if quiet >= SILENT {
            state.push_str(&format!(", without output for {} s", quiet.as_secs()));
        }
        state
    }

    fn report(&self, outline: Option<&dyn Outline>) -> String {
        let end = self.end.borrow().clone();
        let text = match &end {
            Some(end) => condense(&end.text, SHOWN, outline),
            None => condense(&self.output.text(usize::MAX), SHOWN, outline),
        };
        if end.is_some() {
            self.told.store(true, Ordering::Release);
        }
        let whole = end.map_or(0, |end| end.text.len() as u64);
        let earlier = if self.output.total().max(whole) > text.len() as u64 {
            if condensed(&text) {
                " Only errors and the end of the output are shown."
            } else {
                " Only the end of the output is shown."
            }
        } else {
            ""
        };
        let text = if text.trim().is_empty() {
            "(no output)"
        } else {
            &text
        };
        format!(
            "{} {} {}.{earlier}\n{text}",
            self.id(),
            self.title(),
            self.state()
        )
    }

    async fn ended(&self) {
        // This task holds the sender, so waiting cannot fail.
        let _ = self.end.subscribe().wait_for(Option::is_some).await;
    }
}

impl Tasks {
    pub(super) fn signal(&self) {
        for task in &self.list {
            task.stop.cancel();
        }
    }

    pub(super) fn any_running(&self) -> bool {
        self.list.iter().any(|task| !task.collected)
    }

    /// Whether this same command last went on in the background and was
    /// interrupted there, so that nobody knows how far it came.
    pub(super) fn lost(&self, call: &Call) -> bool {
        let same = self.list.iter().filter(|task| {
            let old = task.call.as_ref();
            old.is_some_and(|old| risk::again(old, call))
        });
        same.max_by_key(|task| task.index).is_some_and(|task| {
            task.end.borrow().as_ref().is_some_and(|end| match end.how {
                Outcome::Unknown => true,
                Outcome::Cut => !end.asked,
                _ => false,
            })
        })
    }

    /// Read again how each command ended, after the journal was rewritten.
    pub(super) fn reload(&mut self) {
        self.list.retain(|task| !task.collected);
        self.loaded = false;
    }

    /// Cancelling this loses nothing.
    pub(super) async fn next(&mut self) -> (usize, ActResult) {
        let (index, result) = self.ended.recv().await.expect("this holds a sender");
        for task in self.list.iter_mut().filter(|task| task.index == index) {
            task.collected = true;
        }
        (index, result)
    }

    /// Wait for every worker without touching the journal, after it failed.
    pub(super) async fn abandon(&mut self) {
        self.signal();
        while self.any_running() {
            let (index, _) = self.next().await;
            for task in self.list.iter().filter(|task| task.index == index) {
                task.end.send_replace(Some(End {
                    how: Outcome::Unknown,
                    asked: false,
                    text: String::new(),
                    after: None,
                }));
            }
        }
    }
}

/// The call that an act of any run stands for.
fn proposed(items: &[Item], run: RunId, act: u64) -> Option<(&str, &str)> {
    let blocks = items
        .iter()
        .filter(|item| item.run == run)
        .filter_map(|item| match &item.event {
            Entry::Answer { answer, .. } if answer.end == Some(Stop::Calls) => Some(&answer.blocks),
            _ => None,
        });
    blocks
        .flatten()
        .filter_map(|block| match block {
            Block::Call { tool, args, .. } => Some((tool.as_str(), args.0.as_str())),
            _ => None,
        })
        .nth(usize::try_from(act).ok()?)
}

impl Driver {
    /// Commands that ended before this opening, as the journal has them.
    pub(super) fn load_tasks(&mut self) -> Result<(), Error> {
        if std::mem::replace(&mut self.tasks.loaded, true) {
            return Ok(());
        }
        let items = self.session.items()?;
        let lines = self.session.read();
        // Either a note or an answer of the tools below has said it. Only the
        // first line of an answer about one command is not its output.
        let mut looks = std::collections::HashMap::new();
        for item in items {
            if let Entry::Answer { answer, .. } = &item.event {
                for block in &answer.blocks {
                    if let Block::Call { id, tool, args, .. } = block
                        && serves(tool)
                    {
                        let all =
                            serde_json::from_str::<Ask>(&args.0).is_ok_and(|ask| ask.id.is_none());
                        looks.insert((item.run, id), if all { usize::MAX } else { 1 });
                    }
                }
            }
        }
        let told = |id: &str| {
            let (note, line) = (format!("Background {id} "), format!("{id} "));
            items.iter().any(|item| match &item.event {
                Entry::Note(name, text) => name == NOTE && text.text.starts_with(&note),
                Entry::ToolResult { id, text, .. } | Entry::LateTool { id, text, .. } => {
                    let titles = looks.get(&(item.run, id)).copied().unwrap_or_default();
                    text.lines()
                        .take(titles)
                        .any(|text| text.starts_with(&line) && !text.contains("` is running for "))
                }
                _ => false,
            })
        };
        let mut list = Vec::new();
        for line in lines.iter().filter(|l| l.0.contains("background-end ")) {
            let Ok(raw) = serde_json::from_str::<serde_json::Value>(&line.0) else {
                continue;
            };
            let Some((index, how, asked, text)) = raw["note"].as_str().and_then(|note| {
                let mut parts = note.strip_prefix("background-end ")?.splitn(3, ' ');
                let index: usize = parts.next()?.parse().ok()?;
                let how = parts.next()?;
                let known = OUTCOMES.iter().find(|(_, name)| *name == how);
                let (how, asked) = match known {
                    None if how == CUT => (Outcome::Cut, false),
                    None => (Outcome::Unknown, false),
                    Some((how, _)) => (*how, *how == Outcome::Cut),
                };
                Some((
                    index,
                    how,
                    asked,
                    parts.next().unwrap_or_default().to_owned(),
                ))
            }) else {
                continue;
            };
            let receipt = lines
                .get(index)
                .and_then(|line| serde_json::from_str::<serde_json::Value>(&line.0).ok())
                .and_then(|mut raw| serde_json::from_value::<Launched>(raw["launched"].take()).ok())
                .ok_or(Error::Invalid("missing launch of a background command"))?;
            let call = proposed(items, receipt.run, receipt.act).map(|(tool, args)| Call {
                act: Act {
                    id: receipt.act,
                    rev: receipt.revision,
                    kind: Kind::Outward,
                },
                tool: tool.into(),
                args: args.into(),
            });
            let task = Task {
                index,
                receipt,
                call,
                output: Output::default(),
                started: Instant::now(),
                stop: Cancel::default(),
                asked: Arc::default(),
                end: watch::channel(Some(End {
                    how,
                    asked,
                    text,
                    after: None,
                }))
                .0,
                collected: true,
                told: Arc::default(),
            };
            task.told.store(told(&task.id()), Ordering::Release);
            list.push(task);
        }
        list.append(&mut self.tasks.list);
        self.tasks.list = list;
        Ok(())
    }

    /// Its launch receipt is the journal's last line. Answer the call with a
    /// handle and let the command go on.
    pub(super) async fn start_task(
        &mut self,
        act: Act,
        receipt: Launched,
        mut worker: Box<dyn Running>,
    ) -> Result<(), Error> {
        let index = self.session.read().len() - 1;
        let (_, call) = self.call(act)?;
        let task = Task {
            index,
            receipt,
            call: Some(call),
            output: worker.output().unwrap_or_default(),
            started: Instant::now(),
            stop: Cancel::default(),
            asked: Arc::default(),
            end: watch::channel(None).0,
            collected: false,
            told: Arc::default(),
        };
        let (own, all) = (task.stop.clone(), self.stop.token.clone());
        let sender = self.tasks.sender.clone();
        let work = tokio::spawn(async move {
            tokio::select! {
                biased;
                () = own.cancelled() => worker.stop().await.into_result(),
                () = all.cancelled() => worker.stop().await.into_result(),
                result = worker.finish() => result,
            }
        });
        tokio::spawn(async move {
            let result = work.await.unwrap_or(ActResult::Unknown);
            let _ = sender.send((index, result));
        });
        let id = task.id();
        self.tasks.list.push(task);
        // Until this mark is durable the receipt belongs to an open call, and
        // recovery treats the command like any other that was interrupted.
        self.session.note(&format!("background {index}")).await?;
        self.feed.transient(
            self.session.run(),
            EventKind::TaskStarted { id: id.clone() },
        );
        self.reply(
            act,
            ActResult::Completed(format!(
                "Started {id} in the background. Your next request after it ends tells you. If your answer depends on it, wait with {OUTPUT} before you answer. {STOP} ends it."
            )),
        )
    }

    fn reply(&mut self, act: Act, result: ActResult) -> Result<(), Error> {
        self.workers
            .as_mut()
            .ok_or(Error::Invalid("tools unavailable"))?
            .enqueue(act, async move { result });
        Ok(())
    }

    pub(super) async fn task_ended(
        &mut self,
        index: usize,
        result: ActResult,
    ) -> Result<bool, Error> {
        let Some(task) = self
            .tasks
            .list
            .iter()
            .find(|task| task.index == index && task.running())
            .cloned()
        else {
            return Ok(true);
        };
        let mut gone = true;
        let (how, text) = outcome(result);
        if how == Outcome::Unknown
            && let Some(workers) = &mut self.workers
        {
            // Nothing may act beside a command that might still run.
            gone = workers
                .account(&mut self.session, index, &task.receipt)
                .await?;
            if !gone {
                self.tasks.unproven.push(task.receipt.clone());
            }
        }
        let text = condense(&text, SAVED, self.app.parts.outline.as_deref());
        let asked = task.asked.load(Ordering::Acquire);
        let mark = end_mark(index, how, asked, &text);
        self.session.note(&mark).await?;
        task.end.send_replace(Some(End {
            how,
            asked,
            text,
            after: Some(task.started.elapsed()),
        }));
        let id = task.id();
        self.feed
            .transient(task.receipt.run, EventKind::TaskEnded { id, how });
        Ok(gone)
    }

    /// End all of it and wait until the journal knows. Returns whether every
    /// process is known to be gone.
    pub(super) async fn stop_tasks(&mut self) -> Result<bool, Error> {
        self.tasks.signal();
        let mut gone = true;
        while self.tasks.any_running() {
            let (index, result) = self.tasks.next().await;
            gone &= self.task_ended(index, result).await?;
        }
        Ok(gone)
    }

    /// Whether a stop that failed earlier has succeeded by now.
    pub(super) async fn tasks_gone(&self) -> bool {
        let Some(workers) = &self.workers else {
            return true;
        };
        for receipt in &self.tasks.unproven {
            if !workers.gone(&receipt.identity).await {
                return false;
            }
        }
        true
    }

    /// The host's rules can change between runs, for example to plan mode.
    pub(super) fn recheck_tasks(&self) {
        for task in self.tasks.list.iter().filter(|task| task.running()) {
            if let Some(call) = &task.call
                && matches!(
                    self.app.parts.gate.decide(
                        self.session.key(),
                        self.session.run(),
                        call.clone(),
                        None
                    ),
                    psys_permission::Decision::Denied
                )
            {
                task.stop.cancel();
            }
        }
    }

    /// One line for each command that ended since the last request. The output
    /// stays out: the model can ask for it, and a withdrawal still reaches it.
    pub(super) fn task_notes(&mut self) -> Result<Vec<Entry>, Error> {
        self.load_tasks()?;
        let news = self
            .tasks
            .list
            .iter()
            .filter(|task| !task.running() && !task.told.swap(true, Ordering::AcqRel));
        Ok(news
            .map(|task| {
                Entry::Note(
                    NOTE.into(),
                    Note {
                        text: format!(
                            "Background {} {}. Use {OUTPUT} to read its output.",
                            task.id(),
                            task.state()
                        ),
                        from: vec![],
                        seen: Seen::ModelOnly,
                    },
                )
            })
            .collect())
    }

    /// Children that still work, with their call.
    fn working(&self) -> Result<Vec<(Act, String, Option<String>)>, Error> {
        let mut children = Vec::new();
        for &(act, mark) in &self.run.acts {
            if mark == Mark::Handed {
                let (call_id, call) = self.call(act)?;
                if let Some(spec) = crate::children::WorkerSpec::parse(&call.args) {
                    let session =
                        self.session
                            .items()?
                            .iter()
                            .rev()
                            .find_map(|item| match &item.event {
                                Entry::ChildStarted(start) if start.call_id == call_id => {
                                    Some(start.child.name.clone())
                                }
                                _ => None,
                            });
                    children.push((act, spec.name, session));
                }
            }
        }
        Ok(children)
    }

    /// Serve one of the two tools above. The gate has already allowed it.
    pub(super) fn serve_task(&mut self, act: Act, call: &Call) -> Result<(), Error> {
        self.load_tasks()?;
        let ask =
            serde_json::from_str::<Ask>(&call.args)
                .ok()
                .filter(|ask| match call.tool.as_str() {
                    STOP => ask.id.is_some() && ask.wait.is_none(),
                    _ => ask
                        .wait
                        .is_none_or(|n| ask.id.is_some() && (1..=MAX_WAIT).contains(&n)),
                });
        let Some(ask) = ask else {
            return self.reply(
                act,
                ActResult::Failed("Tool refused: invalid arguments".into()),
            );
        };
        let children = self.working()?;
        let Some(id) = ask.id else {
            let mut lines: Vec<_> = children
                .iter()
                .map(|(_, name, session)| {
                    let session = session.as_deref().unwrap_or("starting");
                    format!("child {name:?} ({session}) is working")
                })
                .collect();
            lines.extend(self.tasks.list.iter().map(|task| {
                if !task.running() {
                    task.told.store(true, Ordering::Release);
                }
                format!("{} {} {}", task.id(), task.title(), task.state())
            }));
            if lines.is_empty() {
                lines.push("Nothing runs in the background.".into());
            }
            return self.reply(act, ActResult::Completed(lines.join("\n")));
        };
        let stop = call.tool == STOP;
        let named = |(_, name, session): &&(Act, String, Option<String>)| {
            *name == id || session.as_ref() == Some(&id)
        };
        // A child can have any name, also that of a command.
        let tasks = self.tasks.list.iter().filter(|task| task.id() == id);
        if tasks.count() + children.iter().filter(named).count() > 1 {
            return self.reply(
                act,
                ActResult::Failed(format!(
                    "More than one is called {id:?}. Use {OUTPUT} without an id and take the session of the child."
                )),
            );
        }
        let wait = Duration::from_secs(ask.wait.unwrap_or_default());
        if let Some(task) = self.tasks.list.iter().find(|task| task.id() == id).cloned() {
            if stop {
                // Whatever has already ended it was not the model.
                if !task.stop.is_cancelled() {
                    task.asked.store(true, Ordering::Release);
                }
                task.stop.cancel();
            }
            let outline = self.app.parts.outline.clone();
            let workers = self
                .workers
                .as_mut()
                .ok_or(Error::Invalid("tools unavailable"))?;
            workers.enqueue(act, async move {
                if stop {
                    task.ended().await;
                } else if !wait.is_zero() {
                    let _ = tokio::time::timeout(wait, task.ended()).await;
                }
                ActResult::Completed(task.report(outline.as_deref()))
            });
            return Ok(());
        }
        if let Some((child, name, _)) = children.iter().find(named) {
            let done = self.children.done(*child);
            if stop && let Some((_, _, Some(session))) = children.iter().find(named) {
                self.children.stop_one(session);
            }
            let name = name.clone();
            let workers = self
                .workers
                .as_mut()
                .ok_or(Error::Invalid("tools unavailable"))?;
            workers.enqueue(act, async move {
                let ended = match done {
                    Some(done) if stop => {
                        done.cancelled().await;
                        true
                    }
                    Some(done) if !wait.is_zero() => {
                        tokio::time::timeout(wait, done.cancelled()).await.is_ok()
                    }
                    Some(done) => done.is_cancelled(),
                    None => false,
                };
                ActResult::Completed(if ended {
                    format!("Child {name:?} has ended. Its result follows as a message.")
                } else {
                    format!(
                        "Child {name:?} is still working. Its result arrives as a message. If nothing else is left to do, end your turn to wait for it."
                    )
                })
            });
            return Ok(());
        }
        let known = crate::children::receipt::find(self.session.items()?, &id)
            .last()
            .is_some_and(|served| served.how.is_some());
        self.reply(
            act,
            if known {
                ActResult::Completed(format!(
                    "Child {id:?} has ended. Its result is already in this conversation."
                ))
            } else {
                ActResult::Failed(format!(
                    "Nothing in the background is called {id:?}. Use {OUTPUT} without an id to list it."
                ))
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_runtimes_own_words_tell_how_a_background_command_ended() {
        const ARGS: &str = r#"{"command":"cargo test","background":true}"#;
        let started = "Started task-3 in the background. Your next request tells you.";
        assert_eq!(task_started(ARGS, started), Some("task-3"));
        assert_eq!(task_started(r#"{"command":"cargo test"}"#, started), None);
        assert_eq!(task_started(ARGS, STRANDED), None);
        for (line, end) in [
            (
                "task-3 shell `make` finished after 9 s.",
                Some(Outcome::Done),
            ),
            // A reopened session no longer knows how long it took.
            ("task-3 shell `make` finished.", Some(Outcome::Done)),
            (
                "task-3 shell `make` failed after 9 s.",
                Some(Outcome::Failed),
            ),
            ("task-3 an earlier call failed.", Some(Outcome::Failed)),
            ("task-3 shell `make` is running for 9 s.", None),
            // The command is free text, so its words say nothing.
            (
                "task-3 shell `echo '` finished after 1 s'` is running for 9 s.",
                None,
            ),
            ("finished", None),
        ] {
            assert_eq!(task_end(line), end.map(|how| ("task-3", how)), "{line}");
        }
        let note = "Background task-3 finished after 9 s. Use task_output to read its output.";
        assert_eq!(task_noted(NOTE, note), Some(("task-3", Outcome::Done)));
        assert_eq!(task_noted("other", note), None);
        for (how, words) in ENDS {
            assert_eq!(ended(words), Some(how));
        }
    }
}
