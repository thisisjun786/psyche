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
    Outcome, Plan, Proof, Reports, Route, State, Step, Verdict, Why,
};
use psys_outlets::commit::{Claimed, Commit, Committed, Proposal, Step as Seat, StepKey};
use psys_types::{At, Block, Door, Entry, How, Item, Json, Owner};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

/// The name under which the core itself keeps what it accepted.
pub(crate) const ENGINE: &str = "goal";
pub(crate) const ACCEPTED: &str = "goal-accepted";
/// The journal's name for the state of a goal.
pub(crate) const NOTE: &str = "goal";

const HELP: &str = "Start one with /goal open NAME CARD... for cards of the design map.";

type Read = dyn Fn() -> Result<Vec<Item>, String> + Send + Sync;
type Methods = dyn Fn(&str) -> Result<Vec<Step>, String> + Send + Sync;

/// Where the goals of one project are kept and what they are checked against.
pub(crate) struct Desk {
    pub seat: Arc<dyn Commit>,
    pub owner: Owner,
    pub folder: PathBuf,
    /// The steps that a method of the person's own library brings.
    pub methods: Box<Methods>,
    /// This conversation's journal, for the runs that prove something.
    pub journal: Box<Read>,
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
pub(crate) fn news(items: &[Item], text: &str) -> bool {
    let last = items.iter().rev().find_map(|item| match &item.event {
        Entry::Note(name, note) if name == NOTE => Some(note.text.as_str()),
        _ => None,
    });
    // A command told the same state under other words.
    let boards = text.split_once("\n\n").map_or(text, |(_, boards)| boards);
    !last.is_some_and(|last| last.contains(boards.trim_end()))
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

    /// The step with this name that runs now, for the child that works on it.
    pub fn step(&self, name: &str) -> Option<(Ledger, Assignment)> {
        let open = self.cached();
        open.values()
            .find_map(|ledger| Some((ledger.clone(), ledger.assignment(name)?)))
    }

    /// Read the open goals of this project. The text is for a model that has
    /// not seen them, and none without an open goal.
    pub async fn load(&self) -> Result<Option<String>, String> {
        let Some(desk) = &self.desk else {
            return Ok(None);
        };
        let (open, _) = self.read(desk).await?;
        Ok((!open.is_empty()).then(|| {
            let map = desk.map().ok().flatten();
            let boards = open.iter();
            let boards = boards.map(|(name, book)| board(name, book.ledger(), map.as_ref()));
            format!(
                "Goals of several steps are open in this project. Only the person starts a step, \
                 records its evidence or accepts a goal, with `/goal`.\n\n{}",
                boards.collect::<Vec<_>>().join("\n")
            )
        }))
    }

    async fn read(&self, desk: &Desk) -> Result<(BTreeMap<String, Book>, Vec<String>), String> {
        let prefix = desk.work("");
        let accepted = desk.accepted().await?;
        let works = Book::works(desk.seat.as_ref(), &desk.owner).await;
        let (mut open, mut done) = (BTreeMap::new(), Vec::new());
        for work in works.map_err(told)? {
            let Some(name) = work.strip_prefix(&prefix) else {
                continue;
            };
            if accepted.contains(&work) {
                done.push(name.to_owned());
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
        let (name, said) = match action {
            GoalAction::Status => return Ok((self.status(desk).await?, None)),
            GoalAction::Open(plan) => {
                let name = plan.name.clone();
                desk.open(plan).await?;
                (name, "opened this goal".to_owned())
            }
            GoalAction::Begin { goal, step } => {
                let text = desk.begin(&goal, &step).await?;
                (goal, format!("started the step {step}:\n\n{text}"))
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
                self.read(desk).await?;
                let text = format!("Goal {goal} is accepted and closed.");
                let note = format!("The person accepted the goal {goal}. It is closed.");
                return Ok((text, Some(note)));
            }
        };
        let (open, _) = self.read(desk).await?;
        let ledger = open.get(&name).ok_or("The goal is no longer open.")?;
        let text = board(&name, ledger.ledger(), desk.map()?.as_ref());
        let note = format!(
            "The person {said}\n\n{text}\nOnly the person starts a step, records its evidence or \
             accepts the goal, with `/goal`. To prove a line, run its command yourself with \
             `shell`, then tell them that exact command or the file. A child you delegate to \
             under the name of a running step gets that step alone."
        );
        Ok((text, Some(note)))
    }

    async fn status(&self, desk: &Desk) -> Result<String, String> {
        let (open, done) = self.read(desk).await?;
        let map = desk.map()?;
        let mut text = match open.is_empty() {
            true => format!("No goal is open in this project. {HELP}\n"),
            false => (open.iter())
                .map(|(name, book)| board(name, book.ledger(), map.as_ref()))
                .collect::<Vec<_>>()
                .join("\n"),
        };
        if !done.is_empty() {
            let _ = writeln!(text, "\nAccepted: {}", done.join(", "));
        }
        Ok(text)
    }
}

impl Desk {
    /// Every worktree of a repository shares its goals.
    fn work(&self, name: &str) -> String {
        let project = psys_kit::project::id(&self.folder.to_string_lossy());
        format!("{project}:{name}")
    }

    fn map(&self) -> Result<Option<DesignMap>, String> {
        if !crate::map::present(&self.folder) {
            return Ok(None);
        }
        let map = DesignMap::load(&Files(&self.folder));
        map.map(Some)
            .map_err(|e| format!("The design map does not pass its checks: {e}"))
    }

    async fn book(&self, name: &str) -> Result<Book, String> {
        let work = self.work(name);
        Book::open(self.seat.clone(), self.owner.clone(), &work)
            .await
            .map_err(told)
    }

    /// The same for a goal that is still open.
    async fn live(&self, name: &str) -> Result<Book, String> {
        if self.accepted().await?.contains(&self.work(name)) {
            return Err(format!("Goal {name} was accepted and is closed."));
        }
        self.book(name).await
    }

    async fn accepted(&self) -> Result<BTreeSet<String>, String> {
        let unsure = |e: psys_types::Unsure| e.0;
        self.seat.start(ENGINE).await.map_err(unsure)?;
        let mut found = BTreeSet::new();
        let mut after = 0;
        loop {
            let page = self.seat.read(ENGINE, &self.owner, after, 256).await;
            let page = page.map_err(unsure)?;
            let Some(last) = page.last() else {
                return Ok(found);
            };
            after = last.seq;
            let accepted = page.iter().filter(|r| r.proposal.kind == ACCEPTED);
            found.extend(accepted.map(|record| record.key.0.clone()));
        }
    }

    async fn open(&self, plan: GoalPlan) -> Result<(), String> {
        let work = self.work(&plan.name);
        if self.accepted().await?.contains(&work) {
            let name = plan.name;
            return Err(format!(
                "Goal {name} was accepted and is closed. Choose another name."
            ));
        }
        let plan = self.plan(plan)?;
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
            .map(|name| (self.methods)(name))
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

    async fn begin(&self, name: &str, step: &str) -> Result<String, String> {
        let mut book = self.live(name).await?;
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
        let slice = ledger.slice(&assignment, ask).map_err(|e| e.to_string())?;
        Ok(slice.text())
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
            .map(|command| self.looked_up(command, since))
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
        let named: BTreeMap<_, _> = named.collect();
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
                    "--run COMMAND, after the command ran here",
                ),
                Proof::Check => (
                    run.map(|(passed, run)| line.found(verdict(*passed), run)),
                    "--run COMMAND, after the command ran here",
                ),
                Proof::File => {
                    let bytes = plain.next().map(|path| self.file(path)).transpose()?;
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

    /// The newest finished run of exactly this command since the step started.
    fn looked_up(&self, command: &str, since: At) -> Result<(bool, String), String> {
        let items = (self.journal)()?;
        let mut calls = BTreeSet::new();
        let mut found = None;
        for item in items.iter().filter(|item| item.at >= since) {
            match &item.event {
                Entry::Answer { answer, .. } => {
                    calls.extend(answer.blocks.iter().filter_map(|block| match block {
                        Block::Call { id, tool, args, .. } if tool == "shell" => {
                            let args: serde_json::Value = serde_json::from_str(&args.0).ok()?;
                            let ran = args["command"].as_str()?.trim() == command.trim();
                            ran.then(|| id.clone())
                        }
                        _ => None,
                    }));
                }
                Entry::ToolResult { id, how, .. } if calls.contains(id) => match how {
                    How::Done => found = Some((true, id.clone())),
                    How::Failed => found = Some((false, id.clone())),
                    How::Blocked | How::Cut | How::Unknown => {}
                },
                _ => {}
            }
        }
        let (passed, id) = found.ok_or_else(|| {
            format!(
                "No run of `{}` finished in this conversation since the step started. Nothing was \
                 recorded. Ask the agent to run it, then repeat the command.",
                command.trim()
            )
        })?;
        Ok((passed, format!("{} ({id})", command.trim())))
    }

    fn file(&self, path: &str) -> Result<Vec<u8>, String> {
        let files = Files(&self.folder);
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
        self.record(name).await
    }

    /// The core's own record. The ledger does not know of it.
    async fn record(&self, name: &str) -> Result<(), String> {
        let unsure =
            |e: psys_types::Unsure| format!("It is not known whether this was saved: {}", e.0);
        let now = (self.now)();
        let step = Seat {
            engine: ENGINE.into(),
            owner: self.owner.clone(),
            key: StepKey(self.work(name)),
            basis: Vec::new(),
            seen: None,
        };
        let accepted = Proposal {
            kind: ACCEPTED.into(),
            at: now,
            body: Json(serde_json::json!({"goal": name}).to_string()),
            made_from: Vec::new(),
        };
        let claim = match self
            .seat
            .claim(step, now, 30_000, u8::MAX)
            .await
            .map_err(unsure)?
        {
            Claimed::Yours(claim) | Claimed::GiveUp(claim) => claim,
            Claimed::Already => return Ok(()),
            Claimed::Held(_) => return Err("Another conversation accepts it right now.".into()),
            Claimed::No(_) => return Err("The core does not let this be recorded.".into()),
        };
        let written = claim
            .commit_with(self.seat.as_ref(), |seat, claim| {
                seat.commit(claim, vec![accepted])
            })
            .await;
        match written.map_err(unsure)? {
            Committed::Written(_) | Committed::Already(_) => Ok(()),
            Committed::Refused(_) => Err("The core does not let this be recorded.".into()),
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

/// The state of a goal. What state a card is in comes from the map alone.
fn board(name: &str, ledger: &Ledger, map: Option<&DesignMap>) -> String {
    let mut text = format!("Goal {name}: {}\n", ledger.plan().envelope.goal);
    let state = |id: &str| -> Option<Status> { Some(map?.item(id).ok()?.status) };
    for (at, (card, state)) in ledger.board(state).iter().enumerate() {
        if at == 0 {
            text.push_str("Cards:\n");
        }
        let proved = card.lines.iter().filter(|(_, proved)| *proved).count();
        let state = state.map_or("not on the map now", Status::word);
        let state = state.replace('_', " ");
        let _ = writeln!(
            text,
            "- {}: {state} on the map, {proved} of {} lines proved",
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
