// SPDX-License-Identifier: AGPL-3.0-only
//! One run of a scenario. Themis pins its version and says what was agreed, Daedalus keeps the
//! order and the evidence of the steps, and this acts and writes each move down first.
use super::{
    MAIL, SHOWN, Scenarios, failed,
    step::{Ask, Ended},
};
use crate::{live::Wall, pieria::reports::Mail};
use psys_backend::{
    channel::{Channels, Outbound, Place},
    delivery::{Deliveries, State as Sent},
};
use psys_harness::{
    Criterion, Ending, Envelope, Event, Ledger, Method, Outcome, Plan, Reports, Route, Slot, State,
    Step as Owed, digest,
};
use psys_method::studio::{
    Act, Available, Check, Clearance, Content, Definition, Effect, Limits, Run, Step, Studio, Why,
};
use psys_model::Clock as _;
use psys_outlets::rows::sha256;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

/// What an act outside has to leave.
const RECEIPT: &str = "it went out (receipt)";
/// A run without a limit ends after this many rounds in a row that missed the same.
const IN_VAIN: u32 = 3;
const LIMIT: &str = "it came to the limit that the scenario sets";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Standing {
    Running,
    /// Only the person or the agent can say how it goes on.
    Waiting {
        step: String,
        why: String,
    },
    Finished,
    Ended {
        why: String,
    },
}

/// Everything about one run, as it is saved.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Progress {
    pub id: String,
    pub run: Run,
    pub folder: PathBuf,
    pub started_ms: u64,
    pub standing: Standing,
    /// The ledger of Daedalus.
    events: Vec<Event>,
    pub results: BTreeMap<String, String>,
    /// Steps that the person let go ahead in this run.
    pub approved: BTreeSet<String>,
    /// Seals of the acts that they saw then.
    #[serde(default)]
    seen: BTreeMap<String, String>,
    /// A step that was cut off and may have changed something.
    pub cut: Option<String>,
    rounds: u32,
    worked_ms: u64,
    tokens: u64,
    /// What the last rounds missed, and how often in a row.
    missed: (String, u32),
}

fn plan(definition: &Definition, available: &Available) -> Plan {
    let steps = definition.steps.iter().map(|step| {
        let needs: Vec<_> = step.needs.iter().map(String::as_str).collect();
        let mut owed = Owed::new(&step.id, &step.task).needs(&needs);
        for name in &step.gives {
            owed = owed.gives(Slot::file(name));
        }
        if step.gives.is_empty() {
            owed = owed.gives(Slot::file("result"));
        }
        if outward(step, available) {
            owed = owed.outward().done_when(RECEIPT);
        }
        owed
    });
    Plan {
        envelope: Envelope::new(Route::method(Method::Write, None), &definition.name),
        cards: vec![],
        steps: steps.collect(),
    }
}

fn effect(step: &Step, available: &Available) -> Effect {
    let tool = step
        .uses
        .as_ref()
        .and_then(|name| available.tools.get(name));
    tool.map_or(Effect::Reads, |tool| tool.effect)
}

/// An act that is never repeated by itself.
fn outward(step: &Step, available: &Available) -> bool {
    matches!(effect(step, available), Effect::Sends | Effect::Acts)
}

/// How one pass through the steps goes on.
enum Next {
    Again,
    Over(Standing),
}

impl Progress {
    pub fn new(
        id: String,
        run: Run,
        folder: PathBuf,
        available: &Available,
    ) -> Result<Self, String> {
        let ledger = Ledger::new(plan(&run.version().definition, available)).map_err(failed)?;
        Ok(Self {
            id,
            run,
            folder,
            started_ms: Wall.now().0,
            standing: Standing::Running,
            events: ledger.events().to_vec(),
            results: BTreeMap::new(),
            approved: BTreeSet::new(),
            seen: BTreeMap::new(),
            cut: None,
            rounds: 0,
            worked_ms: 0,
            tokens: 0,
            missed: (String::new(), 0),
        })
    }

    pub fn definition(&self) -> &Definition {
        &self.run.version().definition
    }

    fn ledger(&self) -> Result<Ledger, String> {
        Ledger::replay(self.events.clone()).map_err(failed)
    }

    fn keep(&mut self, ledger: &Ledger) {
        self.events = ledger.events().to_vec();
    }

    /// Steps that are done, for whoever looks at the run.
    pub fn done(&self) -> Vec<String> {
        let states = self.ledger().map(|ledger| {
            let done = ledger.states().into_iter();
            let done = done.filter(|(_, state)| *state == State::Done);
            done.map(|(step, _)| step.to_owned()).collect()
        });
        states.unwrap_or_default()
    }

    /// Someone asked for it to go on. What failed runs again, and so does what was cut off while
    /// it worked on this computer. An act outside with an unknown end stays as it is.
    pub fn go_on(&mut self) -> Result<(), String> {
        let mut ledger = self.ledger()?;
        let ended: Vec<String> = ledger
            .states()
            .into_iter()
            .filter(|(_, state)| {
                matches!(state, State::Failed(_) | State::Skipped(_) | State::Stopped)
            })
            .map(|(step, _)| step.to_owned())
            .collect();
        for step in ended {
            ledger.again(&step).map_err(failed)?;
        }
        self.keep(&ledger);
        self.cut = None;
        self.missed = (String::new(), 0);
        self.standing = Standing::Running;
        Ok(())
    }

    fn unknown(&self, step: &str) -> bool {
        let ledger = self.ledger();
        ledger.is_ok_and(|ledger| ledger.state(step) == Some(State::OutcomeUnknown))
    }

    fn approve(&mut self, step: &str) -> Result<(), String> {
        let mut ledger = self.ledger()?;
        if ledger.state(step) == Some(State::OutcomeUnknown) {
            ledger.settle(step, None).map_err(failed)?;
            self.keep(&ledger);
        }
        self.approved.insert(step.into());
        if let Some(act) = self.act(step) {
            self.seen.insert(step.into(), sealed(&act));
        }
        Ok(())
    }

    fn limit(&self) -> Option<Standing> {
        let limits = &self.definition().limits;
        let used = Limits {
            // Rounds end by themselves.
            rounds: 0,
            minutes: u32::try_from(self.worked_ms / 60_000).unwrap_or(u32::MAX),
            tokens: self.tokens,
        };
        let why = LIMIT.into();
        limits.reached(&used).then_some(Standing::Ended { why })
    }

    fn letter(&self, step: &Step) -> String {
        match step.delivery.as_ref().map(|delivery| &delivery.content) {
            Some(Content::Exactly(text)) => text.clone(),
            Some(Content::From(steps)) => {
                let texts = steps.iter().filter_map(|id| self.results.get(id));
                texts
                    .map(|text| text.trim())
                    .collect::<Vec<_>>()
                    .join("\n\n")
            }
            None => String::new(),
        }
    }

    /// The act of a step as the person sees it before they let it go ahead once.
    pub fn act(&self, id: &str) -> Option<Value> {
        let step = self.definition().step(id)?;
        let tool = step.uses.as_ref()?;
        Some(match &step.delivery {
            Some(delivery) => json!({"to":delivery.to,"subject":self.definition().name,
                "text":excerpt(&self.letter(step))}),
            None => {
                let given = self.inputs(step).into_iter();
                let given: BTreeMap<_, _> = given.map(|(id, text)| (id, excerpt(text))).collect();
                json!({"tool":tool,"task":step.task,"with":given})
            }
        })
    }

    /// The person let exactly this act go ahead.
    fn allowed(&self, id: &str) -> bool {
        let same = |seen: &String| self.act(id).is_some_and(|act| *seen == sealed(&act));
        self.approved.contains(id) && self.seen.get(id).is_none_or(same)
    }

    fn inputs<'a>(&'a self, step: &'a Step) -> BTreeMap<&'a str, &'a str> {
        let content = match step.delivery.as_ref().map(|delivery| &delivery.content) {
            Some(Content::From(steps)) => Some(steps),
            _ => None,
        };
        let names = step.needs.iter().chain(content.into_iter().flatten());
        names
            .filter_map(|id| Some((id.as_str(), self.results.get(id)?.as_str())))
            .collect()
    }
}

impl Scenarios {
    fn effect(&self, progress: &Progress, step: &Step) -> Effect {
        effect(step, &self.usable(progress.definition()))
    }

    fn outward(&self, progress: &Progress, step: &Step) -> bool {
        outward(step, &self.usable(progress.definition()))
    }

    /// Go on with a run until it is over or waits for someone. It is saved before each step and
    /// after it, so a cut leaves no act in doubt without a word.
    pub(super) async fn walk(&self, progress: &mut Progress) -> Result<(), String> {
        let mut ledger = progress.ledger()?;
        // The lock of the run says that no earlier driver is alive.
        for step in ledger.recover().map_err(failed)? {
            let found = progress.definition().step(&step);
            if found.is_some_and(|step| self.effect(progress, step) == Effect::Writes) {
                progress.cut = Some(step);
            }
        }
        progress.keep(&ledger);
        if let Some(step) = progress.cut.clone() {
            progress.standing = Standing::Waiting {
                step,
                why: "it was cut off and may have changed something. Look, then start the run \
                      again to repeat the step"
                    .into(),
            };
        }
        while progress.standing == Standing::Running {
            self.save_run(progress).await?;
            match self.advance(progress).await {
                Ok(Next::Again) => {}
                Ok(Next::Over(standing)) => progress.standing = standing,
                // Going on by itself could fail like this for ever.
                Err(why) => progress.standing = Standing::Ended { why },
            }
        }
        self.save_run(progress).await
    }

    /// The next step, or what follows the last one.
    async fn advance(&self, progress: &mut Progress) -> Result<Next, String> {
        if let Some(over) = progress.limit() {
            return Ok(Next::Over(over));
        }
        let mut ledger = progress.ledger()?;
        let unknown = ledger.states().into_iter();
        let unknown = unknown.filter(|(_, state)| *state == State::OutcomeUnknown);
        let unknown: Vec<String> = unknown.map(|(step, _)| step.to_owned()).collect();
        for id in unknown {
            let step = progress.definition().step(&id).cloned();
            let step = step.ok_or("the run does not fit its scenario")?;
            // The mail account can look whether it went out.
            if self.effect(progress, &step) != Effect::Sends {
                let why = "nobody knows whether it happened. Look, then ask the person whether \
                           to repeat it";
                return Ok(waits(&id, why));
            }
            let (ended, took) = self.within(progress, self.send(progress, &step)).await;
            progress.worked_ms += took;
            let Some(ended) = ended else {
                let why = LIMIT.into();
                return Ok(Next::Over(Standing::Ended { why }));
            };
            match ended {
                Ended::Done { text, receipt } => {
                    let reports = reports(&step, &text, receipt.as_ref());
                    ledger.settle(&id, Some(reports)).map_err(failed)?;
                    // A yes covers one act.
                    progress.approved.remove(&id);
                    progress.results.insert(id, text);
                }
                Ended::Failed(_) => {
                    ledger.settle(&id, None).map_err(failed)?;
                }
                Ended::Unknown(why) => return Ok(waits(&id, &why)),
            }
            progress.keep(&ledger);
        }
        if let Some((step, why)) = ledger.states().into_iter().find_map(|(step, state)| {
            let why = match state {
                State::Failed(faults) => faults.iter().map(ToString::to_string).collect(),
                State::Skipped(_) => vec!["it gave no result".to_owned()],
                _ => return None,
            };
            Some((step.to_owned(), why.join("; ")))
        }) {
            let said = ledger
                .reports(&step)
                .and_then(|reports| reports.said.clone());
            let why = format!("the step {step} failed: {}", said.unwrap_or(why));
            return Ok(Next::Over(Standing::Ended { why }));
        }
        let Some(id) = ledger.ready().first().map(|id| (*id).to_owned()) else {
            return self.finish(progress, ledger).await;
        };
        let step = progress.definition().step(&id).cloned();
        let step = step.ok_or("the run does not fit its scenario")?;
        if let Some(why) = self.holds(progress, &step).await? {
            return Ok(waits(&id, why));
        }
        let results = &progress.results;
        let started = ledger.start(&id, |input| {
            results.get(&input.step).map(|text| digest(text.as_bytes()))
        });
        let attempt = started.map_err(failed)?.attempt;
        progress.keep(&ledger);
        self.save_run(progress).await?;
        let Some(ended) = self.act(progress, &step, attempt).await else {
            // The limit stopped it. What it changed stays unknown.
            progress.keep(&ledger);
            let why = LIMIT.into();
            return Ok(Next::Over(Standing::Ended { why }));
        };
        let (ending, reports) = match ended {
            Ended::Done { text, receipt } => {
                let receipt = receipt.filter(|_| self.outward(progress, &step));
                let reports = reports(&step, &text, receipt.as_ref());
                progress.results.insert(id.clone(), text);
                (Ending::Done, reports)
            }
            Ended::Failed(why) => (Ending::Failed, said(why)),
            Ended::Unknown(why) if self.effect(progress, &step) == Effect::Writes => {
                progress.cut = Some(id.clone());
                ledger
                    .end(&id, attempt, Ending::Failed, said(why.clone()))
                    .map_err(failed)?;
                progress.keep(&ledger);
                return Ok(waits(&id, &format!("nobody knows how it ended. {why}")));
            }
            Ended::Unknown(why) => (Ending::Unknown, said(why)),
        };
        let outcome = ledger.end(&id, attempt, ending, reports).map_err(failed)?;
        if outcome == Outcome::Done {
            // A yes covers one act.
            progress.approved.remove(&id);
        }
        progress.keep(&ledger);
        Ok(Next::Again)
    }

    /// Why this act has to wait for the person. The latest word about the scenario counts.
    async fn holds(
        &self,
        progress: &Progress,
        step: &Step,
    ) -> Result<Option<&'static str>, String> {
        let Some(tool) = step.uses.as_deref() else {
            return Ok(None);
        };
        if self.effect(progress, step) == Effect::Reads || progress.allowed(&step.id) {
            return Ok(None);
        }
        let to: Vec<_> = step
            .delivery
            .iter()
            .flat_map(|d| &d.to)
            .map(String::as_str)
            .collect();
        let text = progress.letter(step);
        let from: Vec<_> = match step.delivery.as_ref().map(|delivery| &delivery.content) {
            Some(Content::From(steps)) => steps.iter().map(String::as_str).collect(),
            _ => vec![],
        };
        let saved = self.saved(&progress.definition().id).await?.1;
        let studio = Studio::from_iter([saved.kept]);
        let act = Act {
            step: &step.id,
            tool,
            to: &to,
            text: &text,
            from: &from,
        };
        let clearance = studio.clear(&progress.run, act, &self.usable(progress.definition()));
        Ok(match clearance.map_err(failed)? {
            Clearance::Open | Clearance::Agreed => None,
            Clearance::NeedsApproval(Why::NotAgreed) => Some("the person has not agreed to it"),
            Clearance::NeedsApproval(Why::Recipient) => {
                Some("it goes to someone the person did not agree to")
            }
            Clearance::NeedsApproval(Why::Content) => {
                Some("it holds something the person did not agree to")
            }
        })
    }

    /// What `doing` gives, or `None` if the time of the scenario ran out, and the milliseconds
    /// it took.
    async fn within<T>(
        &self,
        progress: &Progress,
        doing: impl Future<Output = T>,
    ) -> (Option<T>, u64) {
        let start = Instant::now();
        let ended = match u64::from(progress.definition().limits.minutes) * 60_000 {
            0 => Some(doing.await),
            most => {
                let left = Duration::from_millis(most.saturating_sub(progress.worked_ms));
                tokio::time::timeout(left, doing).await.ok()
            }
        };
        if ended.is_none() {
            self.steps.ending.over().await;
        }
        let took = u64::try_from(start.elapsed().as_millis());
        (ended, took.unwrap_or(u64::MAX))
    }

    /// `None` if the time of the scenario ran out.
    async fn act(&self, progress: &mut Progress, step: &Step, attempt: u32) -> Option<Ended> {
        let tokens = AtomicU64::new(0);
        let (ended, took) = {
            let doing = async {
                if self.effect(progress, step) == Effect::Sends {
                    return self.send(progress, step).await;
                }
                let acts = self.effect(progress, step) != Effect::Reads;
                let ask = Ask {
                    task: &step.task,
                    tool: step.uses.as_deref(),
                    acts,
                    outward: self.outward(progress, step),
                    allowed: acts && progress.allowed(&step.id),
                    inputs: progress.inputs(step),
                    withheld: &[],
                };
                let session = super::session(&progress.id, &step.id, attempt);
                self.steps
                    .run(&progress.folder, &session, &ask, &tokens)
                    .await
            };
            self.within(progress, doing).await
        };
        progress.worked_ms += took;
        progress.tokens += tokens.load(Ordering::Relaxed);
        ended
    }

    /// The person lets this step go ahead once, also if nobody knows whether it did before. Each
    /// letter with an unknown end may then arrive twice, and one that arrived stays as it is.
    pub(super) async fn approve(&self, progress: &mut Progress, step: &str) -> Result<(), String> {
        let found = progress.definition().step(step);
        let to = found.and_then(|step| Some((step, step.delivery.as_ref()?)));
        if let Some((step, delivery)) = to.filter(|(step, _)| progress.unknown(&step.id)) {
            let store = Mail::at(&self.sessions, &self.owner).store;
            let ledger = Deliveries::new(&store);
            for to in &delivery.to {
                let (id, now) = (letter_id(progress, step, to), Wall.now());
                if ledger.get(&id).await.map_err(failed)?.is_none() {
                    continue;
                }
                let letter = ledger.caught_up(&id, now).await.map_err(failed)?;
                if matches!(letter.state, Sent::Uncertain { .. }) {
                    ledger.accept_duplicate(&id, now).await.map_err(failed)?;
                }
            }
        }
        progress.approve(step)
    }

    /// Put one letter for each recipient through the delivery ledger. The run, the step and the
    /// recipient name it, so going through this again sends nothing twice.
    async fn send(&self, progress: &Progress, step: &Step) -> Ended {
        let (Some(settings), Some(delivery)) = (&self.mail, &step.delivery) else {
            return Ended::Failed("it has nobody to send to".into());
        };
        let mail = match settings.open(MAIL) {
            Ok(mail) => mail,
            Err(crate::program::Failure(_, cause)) => return Ended::Failed(cause),
        };
        let mut channels = Channels::default();
        if let Err(error) = channels.add_sender(Arc::new(mail)) {
            return Ended::Failed(error.to_string());
        }
        // The same ledger as for every other letter of this person.
        let store = Mail::at(&self.sessions, &self.owner).store;
        let ledger = Deliveries::new(&store);
        let text = progress.letter(step);
        let mut receipts = Vec::new();
        for to in &delivery.to {
            let now = Wall.now();
            let id = letter_id(progress, step, to);
            let place = Place {
                channel: MAIL.into(),
                room: to.clone(),
                topic: None,
            };
            let subject = progress.definition().name.clone();
            let letter = Outbound::text(place, text.clone()).with_subject(subject);
            // What is known about a letter that may be out already. This sends nothing.
            let known = async {
                if ledger.get(&id).await?.is_none() {
                    return Ok(None);
                }
                // Whoever drove this run before has ended, and nobody else sends it.
                ledger.cut_off(&id, now).await?;
                channels.look(&store, &id, now).await.map(Some)
            };
            let known = match known.await {
                Ok(known) => known.map(|letter| letter.state),
                Err(error) => return Ended::Unknown(format!("{to}: {error}")),
            };
            let goes = match &known {
                None | Some(Sent::Planned) => true,
                Some(Sent::Failed { retry_ms, .. }) => retry_ms.is_some(),
                Some(_) => false,
            };
            if goes {
                // The person can take the agreement back between two letters.
                match self.holds(progress, step).await {
                    Ok(None) => {}
                    Ok(Some(why)) => return Ended::Unknown(format!("{to}: {why}")),
                    Err(why) => return Ended::Unknown(format!("{to}: {why}")),
                }
            }
            let sent = async {
                match known {
                    Some(state) if !goes => return Ok(state),
                    None => {
                        ledger.enqueue(&id, &letter, now).await?;
                    }
                    Some(_) => {}
                }
                let sent = channels.deliver(&store, &id, &|| Wall.now()).await;
                sent.map(|delivery| delivery.state)
            };
            match sent.await {
                Ok(Sent::Delivered(receipt)) => {
                    let named = Some(receipt.message).filter(|name| !name.is_empty());
                    receipts.push(named.unwrap_or(id));
                }
                Ok(Sent::Failed { reason, .. } | Sent::Altered { reason }) => {
                    return Ended::Failed(format!("{to}: {reason}"));
                }
                Ok(Sent::Cancelled) => return Ended::Failed(format!("{to}: it was withdrawn")),
                Ok(Sent::Uncertain { reason }) => return Ended::Unknown(format!("{to}: {reason}")),
                Ok(Sent::Planned | Sent::Dispatching) => {
                    return Ended::Unknown(format!("{to}: it is still on its way"));
                }
                Err(error) => return Ended::Unknown(format!("{to}: {error}")),
            }
        }
        let to: Vec<_> = delivery.to.iter().map(String::as_str).collect();
        Ended::Done {
            text: format!("Sent to {}.", to.join(", ")),
            receipt: Some(receipts.join(", ")),
        }
    }

    /// Every step is done. Look for the proof that the scenario asks for, or go round again.
    async fn finish(&self, progress: &mut Progress, mut ledger: Ledger) -> Result<Next, String> {
        progress.rounds += 1;
        let definition = progress.definition().clone();
        let mut missing = Vec::new();
        for check in &definition.until {
            match check {
                Check::Artifact(name) => {
                    let gives = definition
                        .steps
                        .iter()
                        .filter(|step| step.gives.contains(name));
                    let there = gives.filter_map(|step| progress.results.get(&step.id));
                    if !there.into_iter().any(|text| !text.trim().is_empty()) {
                        missing.push(name.clone());
                    }
                }
                Check::Judgment(statement) => {
                    if !self.judged(progress, statement).await? {
                        missing.push(statement.clone());
                    }
                }
            }
        }
        if missing.is_empty() {
            return Ok(Next::Over(Standing::Finished));
        }
        let missing = missing.join("; ");
        let again = progress.missed.0 == missing;
        progress.missed = (
            missing.clone(),
            if again { progress.missed.1 + 1 } else { 1 },
        );
        let most = definition.limits.rounds;
        let first = definition.steps.iter().filter(|step| step.needs.is_empty());
        let first: Vec<_> = first.filter(|step| !self.outward(progress, step)).collect();
        if (most > 0 && progress.rounds >= most) || progress.missed.1 >= IN_VAIN || first.is_empty()
        {
            let why = format!("every step ran, and this does not hold: {missing}");
            return Ok(Next::Over(Standing::Ended { why }));
        }
        for step in first {
            ledger.again(&step.id).map_err(failed)?;
        }
        progress.keep(&ledger);
        Ok(Next::Again)
    }

    async fn judged(&self, progress: &mut Progress, statement: &str) -> Result<bool, String> {
        let task = format!(
            "Judge whether this is true of the results below: {statement}\nBegin with YES or NO, \
             then say why in one sentence."
        );
        let results = progress.results.iter();
        let ask = Ask {
            task: &task,
            tool: None,
            acts: false,
            outward: false,
            allowed: false,
            inputs: results
                .map(|(id, text)| (id.as_str(), text.as_str()))
                .collect(),
            withheld: &[],
        };
        let tokens = AtomicU64::new(0);
        let name = digest(statement.as_bytes());
        let session = super::session(&progress.id, &name, progress.rounds);
        let judging = self.steps.run(&progress.folder, &session, &ask, &tokens);
        let (ended, took) = self.within(progress, judging).await;
        progress.worked_ms += took;
        progress.tokens += tokens.load(Ordering::Relaxed);
        match ended.ok_or(LIMIT)? {
            Ended::Done { text, .. } => {
                let first = text.trim_start_matches(|c: char| !c.is_alphabetic());
                Ok(first
                    .get(..3)
                    .is_some_and(|word| word.eq_ignore_ascii_case("yes")))
            }
            Ended::Failed(why) | Ended::Unknown(why) => {
                Err(format!("nothing could judge the result: {why}"))
            }
        }
    }
}

/// Enough of a text to judge it by. A longer one is named by its length and its digest, so the
/// person agrees to this text and no other.
fn excerpt(text: &str) -> String {
    match text.char_indices().nth(SHOWN) {
        Some((end, _)) => format!(
            "{} [cut: {} characters in all, sha256 {}]",
            &text[..end],
            text.chars().count(),
            sha256(text.as_bytes())
        ),
        None => text.into(),
    }
}

/// The same for the same act, however a model spaced the words that it repeated.
pub(super) fn sealed(act: &Value) -> String {
    fn plain(value: &Value) -> Value {
        match value {
            Value::String(text) => text.split_whitespace().collect::<Vec<_>>().join(" ").into(),
            Value::Array(all) => all.iter().map(plain).collect(),
            Value::Object(all) => {
                let sorted: BTreeMap<_, _> = all.iter().collect();
                sorted
                    .into_iter()
                    .map(|(name, value)| (name.clone(), plain(value)))
                    .collect()
            }
            other => other.clone(),
        }
    }
    sha256(plain(act).to_string().as_bytes())
}

/// The name of a letter in the delivery ledger.
fn letter_id(progress: &Progress, step: &Step, to: &str) -> String {
    let parts = format!("{}\0{}\0{to}", progress.id, step.id);
    format!("scenario-{}", digest(parts.as_bytes()))
}

fn waits(step: &str, why: &str) -> Next {
    Next::Over(Standing::Waiting {
        step: step.into(),
        why: why.into(),
    })
}

fn said(why: String) -> Reports {
    Reports {
        said: Some(why),
        ..Reports::default()
    }
}

/// What a step hands on. `receipt` names what shows that an act outside happened.
fn reports(step: &Step, text: &str, receipt: Option<&String>) -> Reports {
    let result = ["result".to_owned()];
    let names: Vec<_> = if step.gives.is_empty() {
        result.iter().collect()
    } else {
        step.gives.iter().collect()
    };
    let trimmed = if text.trim().is_empty() { "" } else { text };
    Reports {
        handed: names
            .iter()
            .map(|name| Slot::file(name).inspect(trimmed.as_bytes()))
            .collect(),
        findings: receipt
            .map(|source| Criterion::read(RECEIPT).met(source))
            .into_iter()
            .collect(),
        said: None,
    }
}
