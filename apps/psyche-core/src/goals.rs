// SPDX-License-Identifier: AGPL-3.0-only
//! Goals of several steps that any conversation about the same project goes on
//! with. Themis brings the steps of a method, Daedalus keeps the ledger, and this
//! joins them with the cards of the folder's design map. This module looks at the
//! evidence itself. Only the person accepts a goal, and that is a record of the
//! core, never of the ledger.
use crate::map::Files;
use crate::protocol::{GoalAction, GoalPlan};
use psys_harness::design_map::{DesignMap, Status};
use psys_harness::{
    Ask, Assignment, Blocker, Book, BookError, Card, Criterion, Ending, Envelope, Fault, Ledger,
    Outcome, Page, Plan, Proof, Reports, Route, State, Step, Verdict, Why,
};
use psys_outlets::commit::{Claimed, Commit, Committed, Proposal, Step as Seat, StepKey};
use psys_runtime::{
    MAX_CHILD_NAME, TASK_OUTPUT, TaskEnds, WorkerSpec, task_detached, task_started,
};
use psys_types::{At, Block, Door, Entry, How, Item, Json, Owner, SessionKey};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

/// The name under which the core itself keeps what it accepted.
pub(crate) const ENGINE: &str = "goal";
pub(crate) const ACCEPTED: &str = "goal-accepted";
/// The person gave it up, with what was never delivered.
pub(crate) const CLOSED: &str = "goal-closed";
/// The journal's name for the state of a goal.
pub(crate) const NOTE: &str = "goal";

/// Told to a model that still believes in an open goal.
const GONE: &str = "No goal is open in this project any more.";
const HELP: &str = "Start one with /goal open NAME CARD... for cards of the design map.";

type Read = dyn Fn() -> Result<Vec<Item>, String> + Send + Sync;
type Worker = dyn Fn(&SessionKey) -> Result<Option<Vec<Item>>, String> + Send + Sync;
type Methods = dyn Fn(&str) -> Result<Vec<Step>, String> + Send + Sync;
type Pages = dyn Fn(&str) -> Result<Page, String> + Send + Sync;

/// Where the goals of one project are kept and what they are checked against.
pub(crate) struct Desk {
    pub seat: Arc<dyn Commit>,
    pub owner: Owner,
    pub folder: PathBuf,
    /// The steps that a method of the person's own library brings.
    pub methods: Box<Methods>,
    /// The page of a skill from there.
    pub pages: Box<Pages>,
    /// This conversation's journal, for the runs that prove something.
    pub journal: Box<Read>,
    /// Suggests who could do a step, if a judge answers here.
    pub placer: Option<Arc<crate::live::placing::Placer>>,
    /// The journal of a child of this conversation. `None` for one that worked in
    /// a disposable copy, because what ran there shows nothing about the project.
    pub worker: Box<Worker>,
    pub now: fn() -> At,
}

/// The open goals as this conversation last saw them. Each command reads them
/// again, because another conversation can go on with the same goal.
#[derive(Default)]
pub(crate) struct Goals {
    desk: Option<Desk>,
    open: Mutex<BTreeMap<String, Ledger>>,
}

/// The outcome of a `/goal` command.
pub(crate) struct Reply {
    pub ok: bool,
    pub text: String,
    /// What the model needs to know.
    pub note: Option<String>,
}

/// What a person names to prove a step. The core looks it up itself.
struct Shown {
    run: Option<String>,
    files: Vec<String>,
    seen: bool,
    receipt: Option<String>,
}

fn told(error: BookError) -> String {
    match error {
        BookError::NotFound => format!("There is no such goal here. {HELP}"),
        BookError::OtherPlan => {
            "This goal is already open with other steps. Choose another name.".into()
        }
        BookError::Moved => {
            "Another conversation went on with this goal. Look at /goal again.".into()
        }
        error => format!("{error}."),
    }
}

/// Whether the conversation does not end on this state of the goals yet.
pub(crate) fn news(last: Option<&str>, text: &str) -> bool {
    if last.is_none() && text == GONE {
        return false;
    }
    // Every note ends with the state of all goals. A goal that is missing now is
    // news as well, so a part of the last note is not enough.
    !last.is_some_and(|last| last.trim_end().ends_with(text.trim_end()))
}

/// Whether the person did something here, unlike a note of the state alone.
pub(crate) fn acted(note: &str) -> bool {
    note.starts_with("The person ")
}

/// The step that the name of a child stands for, and its goal if the name has one.
fn meant(name: &str) -> (Option<&str>, &str) {
    match name.split_once(':') {
        Some((goal, step)) => (Some(goal), step),
        None => (None, name),
    }
}

/// How the newest run of a command ended, and when. A run that nobody saw end
/// shows nothing, and takes back what an earlier one showed.
struct Run {
    at: At,
    shown: Option<(bool, String)>,
    /// What the model calls it while it goes on in the background.
    task: Option<String>,
}

/// The newest run of exactly this command in the part of a journal from `since`
/// up to `until`.
fn newest(items: &[Item], command: &str, since: At, until: Option<At>) -> Option<Run> {
    let runs = |args: &str| {
        let args = serde_json::from_str::<serde_json::Value>(args).unwrap_or_default();
        args["command"].as_str().map(str::trim) == Some(command)
    };
    let (mut calls, mut ends) = (BTreeMap::new(), TaskEnds::default());
    let mut found: Option<Run> = None;
    let within = |item: &&Item| item.at >= since && until.is_none_or(|until| item.at < until);
    for item in items.iter().filter(within) {
        // The call of a command in the background only started it.
        for (id, how) in ends.read(item) {
            let Some(run) = (found.as_mut()).filter(|run| run.task.as_deref() == Some(id)) else {
                continue;
            };
            let passed = match how {
                How::Done => Some(true),
                How::Failed => Some(false),
                How::Cut | How::Unknown | How::Blocked => None,
            };
            *run = Run {
                // The journal can hear of an end long after it came. A success
                // is never newer than its start, so a later failure stands.
                at: if passed == Some(true) {
                    run.at
                } else {
                    item.at
                },
                shown: passed.map(|passed| (passed, id.to_owned())),
                task: None,
            };
        }
        match &item.event {
            Entry::Answer { answer, .. } => {
                for block in &answer.blocks {
                    let Block::Call { id, tool, args, .. } = block else {
                        continue;
                    };
                    // A provider may use the ID of an earlier call again.
                    calls.remove(id);
                    if tool == "shell" && runs(&args.0) {
                        calls.insert(id, &args.0);
                    }
                }
            }
            Entry::ToolResult { id, how, text, .. } | Entry::LateTool { id, how, text, .. } => {
                let Some(args) = calls.remove(id) else {
                    continue;
                };
                let (shown, task) = match how {
                    // Without a readable handle nothing can tell how it ended.
                    How::Done if task_detached(args) => {
                        (None, task_started(args, text).map(Into::into))
                    }
                    How::Done => (Some((true, id.clone())), None),
                    How::Failed => (Some((false, id.clone())), None),
                    // Nobody knows what the last run would have shown.
                    How::Cut | How::Unknown => (None, None),
                    How::Blocked => continue,
                };
                let at = item.at;
                found = Some(Run { at, shown, task });
            }
            _ => {}
        }
    }
    found
}

/// One stretch of work of a child, by the call that started or continued it.
struct Stretch<'a> {
    child: &'a SessionKey,
    spec: Option<WorkerSpec>,
    from: At,
    /// When the same child went on with something else.
    until: Option<At>,
}

/// Every stretch that the children of this conversation worked.
fn stretches(items: &[Item]) -> Vec<Stretch<'_>> {
    let mut calls = BTreeMap::new();
    let mut all: Vec<Stretch<'_>> = Vec::new();
    for item in items {
        match &item.event {
            Entry::Answer { answer, .. } => {
                calls.extend(answer.blocks.iter().filter_map(|block| match block {
                    Block::Call { id, tool, args, .. } => Some((id, (tool, args))),
                    _ => None,
                }));
            }
            Entry::ChildStarted(start) => {
                if let Some(last) = all.iter_mut().rfind(|one| *one.child == start.child) {
                    last.until = Some(item.at);
                }
                let call = calls.get(&start.call_id);
                let call = call.filter(|(tool, _)| *tool == "delegate");
                all.push(Stretch {
                    child: &start.child,
                    spec: call.and_then(|(_, args)| WorkerSpec::parse(&args.0)),
                    from: item.at,
                    until: None,
                });
            }
            _ => {}
        }
    }
    all
}

impl Goals {
    pub fn new(desk: Desk) -> Self {
        Self {
            desk: Some(desk),
            open: Mutex::default(),
        }
    }

    fn cached(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Ledger>> {
        self.open.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The step that `name` means and that runs now, for the child that works on
    /// it. `GOAL:STEP` tells two goals with the same step apart.
    ///
    /// # Errors
    /// The name fits more than one goal, or a page of the step cannot be read.
    pub async fn step(&self, name: &str) -> Result<Option<Running>, String> {
        let Some(desk) = &self.desk else {
            return Ok(None);
        };
        // Another conversation may have gone on since. Work that is no step of a
        // goal must not fail because the goals cannot be read.
        let (goal, step) = meant(name);
        let fits = |open: &BTreeMap<String, Ledger>| -> Vec<(String, Running)> {
            let open = open
                .iter()
                .filter(|(of, _)| goal.is_none_or(|goal| goal == *of));
            let running = open.filter_map(|(of, ledger)| {
                let assignment = ledger.assignment(step)?;
                let (ledger, skills) = (ledger.clone(), Vec::new());
                let running = Running {
                    ledger,
                    assignment,
                    skills,
                };
                Some((of.clone(), running))
            });
            running.collect()
        };
        if let Err(cause) = self.read(desk).await {
            return match fits(&self.cached()).is_empty() {
                true => Ok(None),
                false => Err(format!("The goal of {name} cannot be read now. {cause}")),
            };
        }
        let mut found = fits(&self.cached());
        if found.len() > 1 {
            let names: Vec<_> = found.iter().map(|(of, _)| format!("{of}:{step}")).collect();
            return Err(format!(
                "Several goals run a step {step}. Name the child {}.",
                names.join(" or ")
            ));
        }
        let Some((_, mut running)) = found.pop() else {
            return Ok(None);
        };
        running.skills = desk.skills(&running.ledger, step)?;
        Ok(Some(running))
    }

    /// Read the open goals of this project. The text is for a model that has
    /// not seen them.
    pub async fn load(&self) -> Result<Option<String>, String> {
        let Some(desk) = &self.desk else {
            return Ok(None);
        };
        self.read(desk).await?;
        Ok(Some(self.told(desk)))
    }

    /// Each open goal in one line with the step that it waits at, for a greeting.
    pub async fn unfinished(&self) -> Result<Vec<String>, String> {
        let Some(desk) = &self.desk else {
            return Ok(vec![]);
        };
        let (open, _) = self.read(desk).await?;
        let line = |(name, book): (&String, &Book)| waits(name, book.ledger());
        Ok(open.iter().map(line).collect())
    }

    /// The open goals as they were read last, in words for the model.
    fn told(&self, desk: &Desk) -> String {
        let open = self.cached();
        if open.is_empty() {
            return GONE.into();
        }
        let map = desk.map();
        let boards = open.iter();
        let boards = boards.map(|(name, ledger)| board(name, ledger, &map));
        format!(
            "Goals of several steps are open in this project. Only the person starts a step, \
             records its evidence or closes a goal, with `/goal`.\n\n{}",
            boards.collect::<Vec<_>>().join("\n")
        )
    }

    async fn read(&self, desk: &Desk) -> Result<(BTreeMap<String, Book>, Vec<String>), String> {
        let prefix = desk.work("");
        let closed = desk.closed().await?;
        let works = Book::works(desk.seat.as_ref(), &desk.owner).await;
        let (mut open, mut done) = (BTreeMap::new(), Vec::new());
        for work in works.map_err(told)? {
            let Some(name) = work.strip_prefix(&prefix) else {
                continue;
            };
            if let Some(how) = closed.get(&work) {
                done.push(format!("{name}: {how}"));
                continue;
            }
            open.insert(name.to_owned(), desk.book(name).await?);
        }
        let ledgers = open
            .iter()
            .map(|(n, book)| (n.clone(), book.ledger().clone()));
        *self.cached() = ledgers.collect();
        Ok((open, done))
    }

    pub async fn act(&self, action: GoalAction) -> Reply {
        let done = match &self.desk {
            Some(desk) => self.run(desk, action).await,
            None => Err("This conversation keeps no goals.".into()),
        };
        match done {
            Ok((text, note)) => Reply {
                ok: true,
                text,
                note,
            },
            Err(text) => Reply {
                ok: false,
                text,
                note: None,
            },
        }
    }

    async fn run(
        &self,
        desk: &Desk,
        action: GoalAction,
    ) -> Result<(String, Option<String>), String> {
        let mut suggestion = None;
        let (name, said) = match action {
            GoalAction::Status => return Ok((self.status(desk).await?, None)),
            GoalAction::Open(plan) => {
                let name = plan.name.clone();
                desk.open(plan).await?;
                (name, "opened this goal".to_owned())
            }
            GoalAction::Begin { goal, step } => {
                let text = desk.begin(&goal, &step).await?;
                let mut said = format!("started the step {step}:\n\n{text}");
                // The step runs by now. Advice cannot undo or change that.
                suggestion = desk.suggest(&goal, &step).await;
                if let Some(line) = &suggestion {
                    let _ = write!(said, "\n\n{line}");
                }
                (goal, said)
            }
            GoalAction::Done {
                goal,
                step,
                run,
                files,
                seen,
                receipt,
            } => {
                let shown = Shown {
                    run,
                    files,
                    seen,
                    receipt,
                };
                let outcome = desk.finish(&goal, &step, &shown).await?;
                (goal, format!("recorded evidence for {step}. {outcome}"))
            }
            GoalAction::Skip { goal, step, reason } => {
                let mut book = desk.live(&goal).await?;
                let skip = |ledger: &mut Ledger| ledger.skip(&step, &reason);
                book.change((desk.now)(), skip).await.map_err(told)?;
                (goal, format!("left out the step {step}: {reason}"))
            }
            GoalAction::Again { goal, step } => {
                let mut book = desk.live(&goal).await?;
                let again = |ledger: &mut Ledger| ledger.again(&step);
                book.change((desk.now)(), again).await.map_err(told)?;
                (goal, format!("lets the step {step} run again"))
            }
            GoalAction::Accept { goal } => {
                desk.accept(&goal).await?;
                self.over(desk, &goal).await;
                let text = format!("Goal {goal} is accepted and closed.");
                let rest = self.told(desk);
                let note = format!("The person accepted the goal {goal}. It is closed.\n\n{rest}");
                return Ok((text, Some(note)));
            }
            GoalAction::Close { goal, reason } => {
                let missing = desk.give_up(&goal, reason.as_deref()).await?;
                self.over(desk, &goal).await;
                let text = format!("Goal {goal} is closed. {missing}");
                let rest = self.told(desk);
                let note = format!(
                    "The person gave up the goal {goal}. Do not go on with it. {missing}\n\n{rest}"
                );
                return Ok((text, Some(note)));
            }
        };
        // The change is saved by now, so nothing below may answer that it failed.
        let mut text = match self.read(desk).await {
            Ok((open, _)) => match open.get(&name) {
                Some(book) => board(&name, book.ledger(), &desk.map()),
                None => format!("This was saved. Goal {name} is no longer open.\n"),
            },
            Err(cause) => {
                format!("This was saved, but the state of {name} cannot be shown now. {cause}\n")
            }
        };
        if let Some(line) = suggestion {
            let _ = writeln!(text, "{line}");
        }
        let note = format!(
            "The person {said}\n\nTo prove a line of {name}, run its command with `shell`, \
             then tell them that exact command or the file. A child you delegate to under the \
             name `{name}:STEP` of a running step gets that step alone, and a command that it \
             runs counts as well.\n\n{}",
            self.told(desk)
        );
        Ok((text, Some(note)))
    }

    /// The goal is closed for good, also if the others cannot be read now.
    async fn over(&self, desk: &Desk, name: &str) {
        if self.read(desk).await.is_err() {
            self.cached().remove(name);
        }
    }

    async fn status(&self, desk: &Desk) -> Result<String, String> {
        let (open, done) = self.read(desk).await?;
        let map = desk.map();
        let mut text = match open.is_empty() {
            true => format!("No goal is open in this project. {HELP}\n"),
            false => (open.iter())
                .map(|(name, book)| board(name, book.ledger(), &map))
                .collect::<Vec<_>>()
                .join("\n"),
        };
        if !done.is_empty() {
            let _ = writeln!(text, "\nClosed:\n- {}", done.join("\n- "));
        }
        Ok(text)
    }
}

/// A step that runs now, and the pages that go with it.
pub(crate) struct Running {
    pub ledger: Ledger,
    pub assignment: Assignment,
    pub skills: Vec<Page>,
}

/// How the person gave a goal up.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Closing {
    goal: String,
    reason: String,
    missing: Vec<String>,
}

impl Closing {
    fn words(&self) -> String {
        let mut text = "given up by the person".to_owned();
        if !self.reason.is_empty() {
            let _ = write!(text, " ({})", self.reason);
        }
        match self.missing.is_empty() {
            true => text.push_str(", with every step done"),
            false => {
                let _ = write!(text, ", never delivered: {}", self.missing.join(", "));
            }
        }
        text
    }
}

/// Why the end of a goal has no record.
enum Unsaved {
    No(String),
    Perhaps(String),
}

impl Desk {
    /// Every worktree of a repository shares its goals.
    fn work(&self, name: &str) -> String {
        let project = psys_kit::project::id(&self.folder.to_string_lossy());
        format!("{project}:{name}")
    }

    fn map(&self) -> Result<Option<DesignMap>, String> {
        // A conversation in a deeper folder goes on with the same cards.
        let top = self.top();
        let here = self.folder.canonicalize().unwrap_or(self.folder.clone());
        let up = here.ancestors().take_while(|dir| dir.starts_with(&top));
        let Some(folder) = up.into_iter().find(|dir| crate::map::present(dir)) else {
            return Ok(None);
        };
        let map = DesignMap::load(&Files(folder));
        map.map(Some)
            .map_err(|e| format!("The design map does not pass its checks: {e}"))
    }

    fn top(&self) -> PathBuf {
        psys_kit::project::top(&self.folder)
    }

    /// Where a file that the person named is, from the top of the checkout. Any
    /// conversation finds it there, whatever folder it runs in.
    fn place(&self, named: &str) -> String {
        let top = self.top();
        let here = self.folder.join(named).canonicalize();
        let place = here.ok().and_then(|path| {
            let place = path.strip_prefix(&top).ok()?;
            place.to_str().map(ToOwned::to_owned)
        });
        place.unwrap_or_else(|| named.into())
    }

    async fn book(&self, name: &str) -> Result<Book, String> {
        let work = self.work(name);
        Book::open(self.seat.clone(), self.owner.clone(), &work)
            .await
            .map_err(told)
    }

    /// The same for a goal that is still open.
    async fn live(&self, name: &str) -> Result<Book, String> {
        if let Some(how) = self.closed().await?.get(&self.work(name)) {
            return Err(format!("Goal {name} is closed: {how}."));
        }
        self.book(name).await
    }

    /// Every closed goal and how it ended.
    async fn closed(&self) -> Result<BTreeMap<String, String>, String> {
        let unsure = |e: psys_types::Unsure| e.0;
        let mut found = BTreeMap::new();
        let mut after = 0;
        loop {
            let page = self.seat.read(ENGINE, &self.owner, after, 256).await;
            let page = page.map_err(unsure)?;
            let Some(last) = page.last() else {
                return Ok(found);
            };
            after = last.seq;
            found.extend(page.iter().filter_map(|record| {
                let how = match record.proposal.kind.as_ref() {
                    ACCEPTED => "accepted".to_owned(),
                    CLOSED => {
                        let body: Closing =
                            serde_json::from_str(&record.proposal.body.0).unwrap_or_default();
                        body.words()
                    }
                    _ => return None,
                };
                Some((record.key.0.clone(), how))
            }));
        }
    }

    async fn open(&self, plan: GoalPlan) -> Result<(), String> {
        let work = self.work(&plan.name);
        if self.closed().await?.contains_key(&work) {
            let name = plan.name;
            return Err(format!("Goal {name} is closed. Choose another name."));
        }
        let name = plan.name.clone();
        let plan = self.plan(plan)?;
        for step in &plan.steps {
            // A child does the step under this name.
            if format!("{name}:{}", step.id).chars().count() > MAX_CHILD_NAME {
                return Err(format!(
                    "The goal did not start. {name}:{} is longer than {MAX_CHILD_NAME} characters.",
                    step.id
                ));
            }
        }
        let (seat, owner) = (self.seat.clone(), self.owner.clone());
        let book = Book::begin(seat, owner, &work, plan, (self.now)());
        book.await.map(drop).map_err(|error| {
            let error = told(error);
            format!("The goal did not start. {error}")
        })
    }

    fn plan(&self, of: GoalPlan) -> Result<Plan, String> {
        let ids: Vec<_> = of.cards.iter().map(String::as_str).collect();
        let (cards, titles) = if ids.is_empty() {
            (Vec::new(), Vec::new())
        } else {
            let none = "The goal did not start. This folder has no design map to take cards from.";
            let map = self.map()?.ok_or(none)?;
            let cards = map
                .cards(&ids)
                .map_err(|e| format!("The goal did not start. {e}"))?;
            let titles = cards.iter().filter_map(|card| map.item(&card.id).ok());
            let titles = titles.map(|item| item.title.clone()).collect();
            (cards, titles)
        };
        let goal = match (of.goal, titles.is_empty()) {
            (Some(goal), _) => goal,
            (None, false) => titles.join("; "),
            (None, true) => return Err("A goal without cards needs a text of its own.".into()),
        };
        let method = (of.method.as_deref())
            .map(|name| {
                let mut steps = (self.methods)(name)?;
                // Whoever does a step follows the method that asked for it.
                steps.iter_mut().for_each(|s| s.skills = vec![name.into()]);
                Ok::<_, String>(steps)
            })
            .transpose()?;
        let steps = match (method, of.steps.is_empty()) {
            (Some(_), false) => return Err("Give a method or steps, not both.".into()),
            (None, false) => of.steps.into_iter().map(Into::into).collect(),
            (Some(method), true) if cards.is_empty() => method,
            (Some(method), true) => (cards.iter())
                .flat_map(|card| for_card(&method, card))
                .collect(),
            (None, true) => cards.iter().map(one_step).collect(),
        };
        for step in &steps {
            // Every later command names the step as one word.
            if step.id.is_empty()
                || step
                    .id
                    .contains(|c: char| c.is_whitespace() || c.is_control())
            {
                return Err(format!(
                    "The goal did not start. The step id {:?} must be one word.",
                    step.id
                ));
            }
            self.pages(step)
                .map_err(|e| format!("The goal did not start. {}: {e}", step.id))?;
        }
        let mut envelope = Envelope::new(Route::door(Door::Dg, None), &goal);
        envelope.scope = of.scope;
        envelope.stop = of.stop;
        let (_, stops) = crate::door::terms(Door::Dg);
        envelope.stop.extend(stops.iter().map(ToString::to_string));
        Ok(Plan {
            envelope,
            cards,
            steps,
        })
    }

    fn pages(&self, step: &Step) -> Result<Vec<Page>, String> {
        step.skills.iter().map(|name| (self.pages)(name)).collect()
    }

    fn skills(&self, ledger: &Ledger, step: &str) -> Result<Vec<Page>, String> {
        let of = ledger.plan().steps.iter().find(|one| one.id == step);
        of.map_or(Ok(Vec::new()), |of| self.pages(of))
    }

    async fn begin(&self, name: &str, step: &str) -> Result<String, String> {
        let mut book = self.live(name).await?;
        let skills = self.skills(book.ledger(), step)?;
        let paths: BTreeMap<_, _> = (book.ledger().plan().steps.iter())
            .filter_map(|step| Some((step.id.clone(), paths(book.ledger().reports(&step.id)?))))
            .collect();
        let assignment = book
            .change((self.now)(), |ledger| {
                ledger.start(step, |input| {
                    let path = paths.get(&input.step)?.get(&input.name)?;
                    Some(psys_harness::digest(&self.file(path).ok()?))
                })
            })
            .await
            .map_err(told)?;
        let ledger = book.ledger();
        let ask = Ask {
            reach: Some(ledger.plan().envelope.reach),
            ..Ask::new(ledger.plan().envelope.route)
        };
        // A kit is not repeated here. This conversation opens its own.
        let slice = ledger.slice(&assignment, ask).map_err(|e| e.to_string())?;
        Ok(slice.with(None, skills).text())
    }

    async fn suggest(&self, name: &str, step: &str) -> Option<String> {
        let placer = self.placer.as_ref()?;
        let book = self.live(name).await.ok()?;
        let items = (self.journal)().ok()?;
        placer.suggest(name, book.ledger(), step, &items).await
    }

    /// Nothing is recorded while something is missing, so the step goes on.
    async fn finish(&self, name: &str, step: &str, shown: &Shown) -> Result<String, String> {
        let mut book = self.live(name).await?;
        let ledger = book.ledger();
        let running = ledger.assignment(step);
        let Some(attempt) = running.map(|assignment| assignment.attempt) else {
            return Err(format!(
                "{step} is not running. Start it with /goal begin {name} {step}."
            ));
        };
        let of = (ledger.plan().steps.iter())
            .find(|one| one.id == step)
            .ok_or("There is no such step.")?;
        let since = book.started(step).unwrap_or(At(0));
        let run = (shown.run.as_deref())
            .map(|command| self.looked_up(command, (name, step), since))
            .transpose()?;
        let (reports, missing) = self.reports(of, shown, run.as_ref())?;
        if !missing.is_empty() {
            return Err(format!(
                "{step} is not done yet. Nothing was recorded. Still without evidence:\n- {}",
                missing.join("\n- ")
            ));
        }
        let end = |ledger: &mut Ledger| ledger.end(step, attempt, Ending::Done, reports);
        let outcome = book.change((self.now)(), end).await.map_err(told)?;
        Ok(match outcome {
            Outcome::Done => "It is done.".into(),
            Outcome::Failed(faults) => format!(
                "It failed: {}. Fix it, then use /goal again {name} {step}.",
                listed(&faults)
            ),
            Outcome::Unknown => "Its outcome is unknown. Find the receipt first.".into(),
            Outcome::Skipped(_) | Outcome::Stopped => "It proved nothing.".into(),
        })
    }

    fn reports(
        &self,
        of: &Step,
        shown: &Shown,
        run: Option<&(bool, String)>,
    ) -> Result<(Reports, Vec<String>), String> {
        let (mut reports, mut missing) = (Reports::default(), Vec::new());
        let named = shown.files.iter().filter_map(|file| file.split_once('='));
        let named: BTreeMap<_, _> = named.map(|(n, path)| (n, self.place(path))).collect();
        let mut plain = shown.files.iter().filter(|file| !file.contains('='));
        for slot in &of.gives {
            match named.get(slot.name.as_str()) {
                Some(path) => reports.handed.push(slot.inspect(&self.file(path)?)),
                None => missing.push(format!("the output {0}: --file {0}=PATH", slot.name)),
            }
        }
        for line in &of.criteria {
            let (found, how) = match line.proof {
                Proof::Test => (
                    run.map(|(passed, run)| line.tested(*passed, run)),
                    "--run COMMAND, after it ran here or in a child of this step",
                ),
                Proof::Check => (
                    run.map(|(passed, run)| line.found(verdict(*passed), run)),
                    "--run COMMAND, after it ran here or in a child of this step",
                ),
                Proof::File => {
                    let bytes = plain.next().map(|path| self.file(&self.place(path)));
                    let bytes = bytes.transpose()?;
                    let found = bytes.map(|bytes| line.file(Some(&bytes)));
                    (found, "--file PATH")
                }
                Proof::Receipt => (
                    shown.receipt.as_ref().map(|receipt| line.met(receipt)),
                    "--receipt ID, as the receiver gave it",
                ),
                Proof::Judgment => (
                    shown.seen.then(|| line.met("the person looked")),
                    "--seen, once you looked at it yourself",
                ),
            };
            match found {
                Some(found) => reports.findings.push(found),
                None => missing.push(format!("{}: {how}", line.text)),
            }
        }
        // Where the outputs are, so that a later step can tell whether they changed.
        if !named.is_empty() {
            reports.said = serde_json::to_string(&named).ok();
        }
        Ok((reports, missing))
    }

    /// The newest finished run of exactly this command since the step started,
    /// by this conversation or by a child that it gave the step. Only what a
    /// journal recorded of the command counts, never what a child says about it.
    fn looked_up(
        &self,
        command: &str,
        (goal, step): (&str, &str),
        since: At,
    ) -> Result<(bool, String), String> {
        let command = command.trim();
        let items = (self.journal)()?;
        let mut last = newest(&items, command, since, None).map(|run| (run, String::new()));
        let mut copied = false;
        // A name that fits several running goals starts no child, so the step
        // alone is enough.
        let named = |spec: &WorkerSpec| {
            let (of, name) = meant(&spec.name);
            name == step && of.is_none_or(|of| of == goal)
        };
        for stretch in stretches(&items) {
            let Some(spec) = stretch.spec.filter(named).filter(|_| stretch.from >= since) else {
                continue;
            };
            let Some(own) = (self.worker)(stretch.child)? else {
                copied = true;
                continue;
            };
            let Some(run) = newest(&own, command, stretch.from, stretch.until) else {
                continue;
            };
            if last.as_ref().is_none_or(|(last, _)| last.at <= run.at) {
                let folder = spec.folder.filter(|folder| folder != ".");
                let folder = folder.map(|folder| format!(" in {folder}"));
                let by = format!(", by the child {}{}", spec.name, folder.unwrap_or_default());
                last = Some((run, by));
            }
        }
        if let Some((
            Run {
                task: Some(task), ..
            },
            by,
        )) = &last
        {
            return Err(format!(
                "`{command}` went on in the background as {task}{by}, and nothing recorded yet \
                 shows how it ended. Nothing was recorded. Once it has ended, ask the agent to \
                 look at it with `{TASK_OUTPUT}`, then repeat the command."
            ));
        }
        let shown = last.and_then(|(run, by)| run.shown.map(|(passed, id)| (passed, id, by)));
        let (passed, id, by) = shown.ok_or_else(|| {
            let copied = match copied {
                true => " A run in a disposable copy does not count.",
                false => "",
            };
            format!(
                "No run of `{command}` finished in this conversation or in a child of {step} since \
                 the step started.{copied} Nothing was recorded. Ask the agent to run it, then \
                 repeat the command."
            )
        })?;
        Ok((passed, format!("{command} ({id}{by})")))
    }

    fn file(&self, path: &str) -> Result<Vec<u8>, String> {
        let top = self.top();
        let files = Files(&top);
        files
            .bytes(path)
            .map_err(|e| format!("Cannot read {path}: {e}. Nothing was recorded."))?
            .ok_or_else(|| format!("There is no file {path} in this folder. Nothing was recorded."))
    }

    async fn accept(&self, name: &str) -> Result<(), String> {
        let book = self.live(name).await?;
        let standing = book.ledger().standing();
        if !standing.can_be_accepted() {
            let open = standing.blockers.iter().map(|blocker| match blocker {
                Blocker::Step { step, state } => format!("{step} ({})", words(state)),
                Blocker::Outdated { step } => {
                    format!("{step} (it went out with something that changed since)")
                }
            });
            let open: Vec<_> = open.collect();
            return Err(format!(
                "Goal {name} stays open. Not done: {}.",
                open.join(", ")
            ));
        }
        // The map may ask for more by now than what was proved.
        let cards = &book.ledger().plan().cards;
        if !cards.is_empty() {
            let map = self.map()?.ok_or("The design map of this goal is gone.")?;
            let ids: Vec<_> = cards.iter().map(|card| card.id.as_str()).collect();
            let now = map.cards(&ids).map_err(|e| e.to_string())?;
            let changed = now.iter().zip(cards).filter(|(now, then)| now != then);
            let changed: Vec<_> = changed.map(|(card, _)| card.id.as_str()).collect();
            if !changed.is_empty() {
                return Err(format!(
                    "Goal {name} stays open. The map now asks for something else on {}. Open a \
                     goal with the current cards.",
                    changed.join(", ")
                ));
            }
        }
        let body = serde_json::json!({"goal": name});
        self.end(&book, name, ACCEPTED, body).await
    }

    /// The person may end a goal at any time. What was never delivered is part
    /// of the record, so nobody takes it for done.
    async fn give_up(&self, name: &str, reason: Option<&str>) -> Result<String, String> {
        let book = self.live(name).await?;
        let states = book.ledger().states();
        let open = states.iter().filter(|(_, state)| {
            // Left out on purpose is no debt.
            !matches!(state, State::Done | State::Skipped(Why::Reason(_)))
        });
        let closing = Closing {
            goal: name.into(),
            reason: reason.map(str::trim).unwrap_or_default().into(),
            missing: open
                .map(|(step, state)| format!("{step} ({})", words(state)))
                .collect(),
        };
        let body = serde_json::to_value(&closing).map_err(|e| e.to_string())?;
        self.end(&book, name, CLOSED, body).await?;
        Ok(format!("It was {}.", closing.words()))
    }

    /// Close the goal in exactly the state that `book` shows. Nobody changes the
    /// ledger between that and the record.
    async fn end(
        &self,
        book: &Book,
        name: &str,
        kind: &'static str,
        body: serde_json::Value,
    ) -> Result<(), String> {
        let hold = book.hold((self.now)()).await.map_err(told)?;
        match self.record(name, kind, body).await {
            Ok(()) => {
                // The goal is closed by now, and every command looks there first.
                if let Err(cause) = hold.end().await {
                    eprintln!("psyche: The ledger of {name} was not ended. {cause}");
                }
                Ok(())
            }
            Err(Unsaved::No(cause)) => {
                let _ = hold.release().await;
                Err(cause)
            }
            // It may be closed, so the hold stays until it lapses.
            Err(Unsaved::Perhaps(cause)) => Err(cause),
        }
    }

    /// The core's own record. The ledger does not know of it.
    async fn record(
        &self,
        name: &str,
        kind: &'static str,
        body: serde_json::Value,
    ) -> Result<(), Unsaved> {
        let unsure = |e: psys_types::Unsure| {
            Unsaved::Perhaps(format!("It is not known whether this was saved: {}", e.0))
        };
        let refused = || Unsaved::No("The core does not let this be recorded.".into());
        let now = (self.now)();
        let step = Seat {
            engine: ENGINE.into(),
            owner: self.owner.clone(),
            key: StepKey(self.work(name)),
            basis: Vec::new(),
            seen: None,
        };
        let accepted = Proposal {
            kind: kind.into(),
            at: now,
            body: Json(body.to_string()),
            made_from: Vec::new(),
        };
        self.seat
            .start(ENGINE)
            .await
            .map_err(|e| Unsaved::No(format!("The goal could not be recorded: {}", e.0)))?;
        let claim = match self
            .seat
            .claim(step, now, 30_000, u8::MAX)
            .await
            .map_err(unsure)?
        {
            Claimed::Yours(claim) | Claimed::GiveUp(claim) => claim,
            Claimed::Already => return Ok(()),
            Claimed::Held(_) => {
                return Err(Unsaved::No(
                    "Another conversation closes it right now.".into(),
                ));
            }
            Claimed::No(_) => return Err(refused()),
        };
        let written = claim
            .commit_with(self.seat.as_ref(), |seat, claim| {
                seat.commit(claim, vec![accepted])
            })
            .await;
        match written.map_err(unsure)? {
            Committed::Written(_) | Committed::Already(_) => Ok(()),
            Committed::Refused(_) => Err(refused()),
        }
    }
}

const fn verdict(passed: bool) -> Verdict {
    if passed {
        Verdict::Met
    } else {
        Verdict::NotMet
    }
}

/// Where the outputs of a finished step are, as [`Desk::reports`] kept it.
fn paths(reports: &Reports) -> BTreeMap<String, String> {
    let said = reports.said.as_deref().unwrap_or("{}");
    serde_json::from_str(said).unwrap_or_default()
}

fn one_step(card: &Card) -> Step {
    let step =
        Step::new(&card.id, "Build what this card of the design map asks for").card(&card.id);
    (card.done_when.iter()).fold(step, |step, line| step.done_when(line))
}

/// The steps of a method for one card. The last one that has to run also owes the
/// lines of the card.
fn for_card(method: &[Step], card: &Card) -> Vec<Step> {
    let id = |step: &str| format!("{}/{step}", card.id);
    let last = method.iter().rposition(|step| !step.optional);
    let steps = method.iter().enumerate().map(|(at, step)| {
        let mut step = step.clone().card(&card.id);
        step.id = id(&step.id);
        step.needs.iter_mut().for_each(|needs| *needs = id(needs));
        if Some(at) == last {
            let lines = card.done_when.iter().map(|line| Criterion::read(line));
            step.criteria.extend(lines);
        }
        step
    });
    steps.collect()
}

fn words(state: &State) -> String {
    match state {
        State::Waiting => "waits for an earlier step".into(),
        State::Ready => "ready".into(),
        State::Running => "running".into(),
        State::Stopping => "stopping".into(),
        State::Done => "done".into(),
        State::Skipped(Why::Reason(reason)) => format!("left out: {reason}"),
        State::Skipped(Why::NoEvidence) => "left nothing behind".into(),
        State::Failed(faults) => format!("failed: {}", listed(faults)),
        State::Stopped => "stopped".into(),
        State::OutcomeUnknown => "outcome unknown".into(),
    }
}

fn listed(faults: &[Fault]) -> String {
    let faults: Vec<_> = faults.iter().map(ToString::to_string).collect();
    faults.join("; ")
}

/// What a goal is for and what keeps it open.
fn waits(name: &str, ledger: &Ledger) -> String {
    let states = ledger.states();
    let done = |state: &State| matches!(state, State::Done | State::Skipped(_));
    let closed = states.iter().filter(|(_, state)| done(state)).count();
    let waits = match ledger.standing().can_be_accepted() {
        true => "all evidence is there, and it waits for the person to accept it".into(),
        false => {
            let first = |wanted: State| states.iter().find(|(_, state)| *state == wanted);
            let next = first(State::Running).or_else(|| first(State::Ready));
            let next = next.or_else(|| states.iter().find(|(_, state)| !done(state)));
            next.map_or_else(
                || "no step is left".into(),
                |(step, state)| format!("step {step}: {}", words(state)),
            )
        }
    };
    let goal = &ledger.plan().envelope.goal;
    format!(
        "{name}: {goal} ({closed} of {} steps closed, {waits})",
        states.len()
    )
}

/// The state of a goal. What state a card is in comes from the map alone. A map
/// that cannot be read hides only that.
fn board(name: &str, ledger: &Ledger, map: &Result<Option<DesignMap>, String>) -> String {
    let mut text = format!("Goal {name}: {}\n", ledger.plan().envelope.goal);
    let found = map.as_ref().ok().and_then(Option::as_ref);
    let state = |id: &str| -> Option<Status> { Some(found?.item(id).ok()?.status) };
    let absent = match map {
        Ok(_) => "not on the map now",
        Err(_) => "of unknown state on the map",
    };
    for (at, (card, state)) in ledger.board(state).iter().enumerate() {
        if at == 0 {
            if let Err(cause) = map {
                let _ = writeln!(text, "{cause}");
            }
            text.push_str("Cards:\n");
        }
        let proved = card.lines.iter().filter(|(_, proved)| *proved).count();
        let state = state.map(|state| format!("{} on the map", state.word().replace('_', " ")));
        let state = state.as_deref().unwrap_or(absent);
        let _ = writeln!(
            text,
            "- {}: {state}, {proved} of {} lines proved",
            card.id,
            card.lines.len()
        );
    }
    text.push_str("Steps:\n");
    for (step, state) in ledger.states() {
        let _ = writeln!(text, "- {step}: {}", words(&state));
    }
    let states = ledger.states();
    let first = |wanted: State| states.iter().find(|(_, s)| *s == wanted).map(|(id, _)| *id);
    let next = if ledger.standing().can_be_accepted() {
        format!(
            "All evidence is there. The goal stays open until you accept it: /goal accept {name}"
        )
    } else if let Some(step) = first(State::Running) {
        format!("Next: /goal done {name} {step} with its evidence")
    } else if let Some(step) = first(State::Ready) {
        format!("Next: /goal begin {name} {step}")
    } else {
        format!("Next: /goal again {name} STEP for a step that failed")
    };
    let _ = writeln!(text, "{next}");
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use psys_types::{Answer, Note, RunId, Seen, Stop};

    const CHECK: &str = "cargo test";

    /// A journal whose items come one second apart.
    fn journal(events: Vec<Entry>) -> Vec<Item> {
        let item = |(at, event)| Item {
            seq: at,
            revision: 1,
            at: At(at),
            run: RunId(1),
            event,
        };
        (1..).zip(events).map(item).collect()
    }

    fn launched(answer: &str) -> [Entry; 2] {
        let args = serde_json::json!({"command":CHECK,"background":true});
        let call = Entry::Answer {
            request: 1,
            attempt: 1,
            answer: Answer {
                blocks: vec![Block::Call {
                    id: "run".into(),
                    item_id: None,
                    tool: "shell".into(),
                    args: Json(args.to_string()),
                }],
                end: Some(Stop::Calls),
                native_stop: None,
            },
        };
        let done = psys_types::ActResult::Completed(answer.into());
        [call, done.into_entry("run".into())]
    }

    fn told(text: &str) -> Entry {
        let note = Note {
            text: text.into(),
            from: vec![],
            seen: Seen::ModelOnly,
        };
        Entry::Note("Icarus-task".into(), note)
    }

    #[test]
    fn the_start_of_a_background_command_is_never_its_success() {
        // A rule of the owner or a withdrawal can take the handle away.
        for answer in ["Started task-3 in the background.", "[withdrawn]", ""] {
            let items = journal(launched(answer).into());
            let run = newest(&items, CHECK, At(0), None).unwrap();
            assert!(run.shown.is_none(), "{answer}");
        }
    }

    #[test]
    fn a_run_answered_late_counts_like_any_other() {
        let [call, answer] = launched("Started task-3 in the background.");
        let Entry::ToolResult {
            id,
            text,
            how,
            view,
            from,
            gaps,
            repeats,
            files,
        } = answer
        else {
            unreachable!()
        };
        let late = Entry::LateTool {
            id,
            text,
            how,
            view,
            from,
            gaps,
            repeats,
            files,
        };
        let items = journal(vec![call, late]);
        let run = newest(&items, CHECK, At(0), None).unwrap();
        assert_eq!(run.task.as_deref(), Some("task-3"));
    }

    #[test]
    fn a_success_heard_of_late_is_as_old_as_its_start() {
        for (words, passed, at) in [
            ("finished after 1 s", Some(true), 2),
            ("failed after 1 s", Some(false), 3),
            ("was stopped, so its effects may be partial", None, 3),
            ("was interrupted and its outcome is unknown", None, 3),
        ] {
            let mut events = Vec::from(launched("Started task-3 in the background."));
            events.push(told(&format!("Background task-3 {words}.")));
            let items = journal(events);
            let run = newest(&items, CHECK, At(0), None).unwrap();
            assert_eq!(run.shown.map(|(passed, _)| passed), passed, "{words}");
            assert!(run.task.is_none());
            assert_eq!(run.at, At(at), "{words}");
        }
    }
}
