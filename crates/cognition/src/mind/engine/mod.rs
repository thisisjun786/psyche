// SPDX-License-Identifier: AGPL-3.0-only
//! Host-driven memory. Only the seat owns progress. Pending requests retain
//! the exact evidence needed by the synchronous `Worker::read` callback.
mod corrected;
#[cfg(test)]
mod crash;
mod extract;
mod follow;
mod ledger;
pub(super) mod link;
mod material;
mod notes;
mod order;
mod pages;
pub mod peer;
mod reflect;
mod think;
pub mod usage;

pub use super::form::ExtractSourceFilter;
pub use follow::Followed;
pub use notes::{PathCounts, Personal, Recurring};

use super::{
    authority::Role,
    claim::{Moment, Ref},
    hypothesis::{self, Suggestion},
    ports::{Embed, Judge, View},
    thought::Thought,
    workspace::{Scoped, Withdrawn, WorkspaceScope},
};
use psys_outlets::{
    At, BoxFuture, Cancel, Owner,
    commit::{Proposal, RecordReader, Step, StepKey, WriteAuthority},
    outlets::{Heard, Outlet, SourceRef},
    past::Past,
    run::{Asked, CallKind, CallProfile, Private, Runs, Todo, Worker, WorkerError},
};
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex, PoisonError},
};

pub const NAME: &str = "moirai";
pub mod kind {
    pub const CLAIM: &str = "mind_claim";
    pub const DEDUCTION: &str = "mind_deduction";
    pub const PEER: &str = "mind_peer";
    pub const METHOD: &str = "mind_method";
    pub const DOUBT: &str = "mind_doubt";
    pub const LEFT_OUT: &str = "mind_left_out";
    pub const VERDICT: &str = "mind_verdict";
    /// Word-free routing after withdrawal. Verdicts without a link keep
    /// their original behaviour: no forced comparison on redraw.
    pub const LINK: &str = "mind_link";
    pub const TURN_INPUT: &str = "mind_turn_input";
}
const VERSION: &str = "1";

/// The settings of each kind of request this engine makes.
#[derive(Clone)]
struct Profiles {
    extract: CallProfile,
    organize: CallProfile,
    dreamer: CallProfile,
}

impl Profiles {
    fn new(model: &str) -> Self {
        Self {
            extract: CallProfile::new(model, "none"),
            organize: CallProfile::new(model, "low"),
            dreamer: CallProfile::new(model, "high"),
        }
    }
}

pub(super) fn record(seq: u64) -> SourceRef {
    SourceRef {
        id: format!("record:{seq}"),
        revision: 1,
    }
}

fn moment(at: At) -> Moment {
    Moment(i64::try_from(at.0).unwrap_or(i64::MAX))
}

fn error(message: &str) -> WorkerError {
    WorkerError(message.into())
}

type Decoder = dyn Fn(&[Asked<'_>]) -> Result<Vec<Proposal>, WorkerError> + Send + Sync;

struct Pending {
    step: Step,
    runs: Runs,
    decode: Box<Decoder>,
    turn_input: Option<Proposal>,
    draw: Option<Arc<extract::Coverage>>,
}

enum Work {
    Ask(Pending),
    Ready(Step, Vec<Proposal>),
}

#[derive(Default)]
struct Requests {
    withdrawal: u64,
    retired: Arc<HashSet<SourceRef>>,
    asks: HashMap<(StepKey, Option<u64>), Arc<Pending>>,
}

impl Work {
    fn ask(step: Step, run: Private, decode: Box<Decoder>) -> Self {
        Self::Ask(Pending {
            step,
            runs: Runs::one(run),
            decode,
            turn_input: None,
            draw: None,
        })
    }
}

/// Tells whether a conversation of this owner is open in some process.
type Open = dyn Fn(&Owner, &str) -> bool + Send + Sync;

#[derive(Clone)]
struct Pause {
    ms: u64,
    open: Arc<Open>,
}

/// Ended runs that one look left for later.
#[derive(Clone, Copy)]
pub struct Waiting {
    pub runs: usize,
    /// When the first of them are read.
    pub due: At,
    /// When the look began. Runs that ended since then are not counted.
    pub seen: At,
}

/// One look for work. Without a time nothing waits.
#[derive(Default)]
struct Look {
    now: Option<At>,
    waiting: Option<Waiting>,
}

type LiveJudge = dyn Fn(
        &psys_outlets::outlets::HeardIn,
        &psys_outlets::outlets::Cx,
        super::ports::Mark,
        super::ports::Scope,
    ) -> Option<super::recall::TypedJudge>
    + Send
    + Sync;

#[derive(Clone)]
pub struct Engine {
    live_judge: Option<Arc<LiveJudge>>,
    seat: Arc<dyn RecordReader>,
    past: Arc<dyn Past>,
    past_epoch: Moment,
    view: Arc<dyn View>,
    embed: Option<Arc<dyn Embed>>,
    shadow: Option<Arc<dyn Embed>>,
    judge: Option<Arc<dyn Judge>>,
    sync: Arc<follow::SyncState>,
    sessions: Arc<notes::Sessions>,
    short_facts: Option<crate::moirai::Recall>,
    workspace: Option<WorkspaceScope>,
    recall_chars: usize,
    heard_chars: usize,
    recall_limits: super::recall::Limits,
    usage: Option<Arc<dyn super::recall::UsageLedger>>,
    dreamer: Option<Arc<peer::Dreamer>>,
    thoughts: Vec<Arc<dyn Thought>>,
    profiles: Profiles,
    sources: ExtractSourceFilter,
    /// How long the last runs of an open conversation wait for more.
    pause: Option<Pause>,
    /// What the last look left for later, by owner.
    waiting: Arc<Mutex<HashMap<Owner, Waiting>>>,
    /// Tells which messages hold a rule that the person withdrew.
    withdrawn: Option<Arc<Withdrawn>>,
    person_label: Option<(Owner, String)>,
    pending: Arc<Mutex<HashMap<Owner, Requests>>>,
    ledgers: Arc<Mutex<HashMap<Owner, ledger::Ledger>>>,
    /// At most one pair per owner, from the latest recall that met one. It is
    /// only a hint. A restart loses it and the next such recall finds it again.
    contested: Arc<Mutex<HashMap<Owner, (u64, u64)>>>,
}

impl Engine {
    pub fn new(
        seat: Arc<dyn RecordReader>,
        past: Arc<dyn Past>,
        view: Arc<dyn View>,
        model: String,
    ) -> Self {
        Self {
            seat,
            past,
            past_epoch: Moment(0),
            view,
            profiles: Profiles::new(&model),
            sources: ExtractSourceFilter::default(),
            pause: None,
            waiting: Arc::default(),
            withdrawn: None,
            person_label: None,
            embed: None,
            shadow: None,
            judge: None,
            live_judge: None,
            sync: Arc::default(),
            sessions: Arc::default(),
            short_facts: None,
            workspace: None,
            recall_chars: Heard::MAX_CHARS,
            heard_chars: Self::HEARD_CHARS,
            recall_limits: super::recall::Limits::default(),
            usage: None,
            dreamer: None,
            thoughts: vec![],
            pending: Arc::default(),
            ledgers: Arc::default(),
            contested: Arc::default(),
        }
    }

    /// Replace the settings of one kind of request. Kinds this engine never
    /// asks for change nothing.
    pub fn with_profile(mut self, call: CallKind, profile: CallProfile) -> Self {
        let slot = match call {
            CallKind::Extract => &mut self.profiles.extract,
            CallKind::Organize => &mut self.profiles.organize,
            CallKind::Dreamer => &mut self.profiles.dreamer,
            CallKind::Chat
            | CallKind::Summary
            | CallKind::World
            | CallKind::WorldMeeting
            | CallKind::Reaction => return self,
        };
        *slot = profile;
        self
    }

    /// Choose which original lines background extraction reads. Indexing,
    /// recall, `Remember`, corrections and withdrawal are the same for every
    /// choice. A line already settled is not read again after a change.
    pub fn with_extract_sources(mut self, filter: ExtractSourceFilter) -> Self {
        self.sources = filter;
        self
    }

    /// Read several short runs of a conversation in one extraction. While it is
    /// `open`, [`Worker::next`] leaves its last runs for later, until it has
    /// been quiet for `ms`, they fill a request or a summary replaces them. Until
    /// then recall finds their words as they were said. [`Engine::ready`] never
    /// waits. Without this setting each run is read on its own.
    pub fn with_pause(
        mut self,
        ms: u64,
        open: impl Fn(&Owner, &str) -> bool + Send + Sync + 'static,
    ) -> Self {
        let open: Arc<Open> = Arc::new(open);
        self.pause = Some(Pause { ms, open });
        self
    }

    /// The ended runs that the last [`Worker::next`] left for later.
    pub fn waiting(&self, owner: &Owner) -> Option<Waiting> {
        let waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
        waiting.get(owner).copied()
    }

    /// Never volunteer a rule that the person withdrew. `withdrew` tells
    /// whether a message holds one. Its words, every statement that cites it
    /// and everything made from those stay out of openings, the note after a
    /// cut, live recall, [`Engine::personal`] and [`Engine::recurring_tastes`].
    ///
    /// The originals stay in the journal, and a search through
    /// [`Engine::recall_view`] still finds them. `withdrew` is asked anew for
    /// each note, so it must answer from memory.
    pub fn with_withdrawn(
        mut self,
        withdrew: impl Fn(&SourceRef) -> bool + Send + Sync + 'static,
    ) -> Self {
        let withdrew: Arc<Withdrawn> = Arc::new(withdrew);
        self.short_facts = self
            .short_facts
            .map(|facts| facts.leaving_out(withdrew.clone()));
        self.withdrawn = Some(withdrew);
        self
    }

    /// Set the origin of the unsigned timestamps supplied by `Past` for
    /// imported conversations. Live clocks and deadlines still use Unix time.
    pub fn with_past_epoch(mut self, epoch: Moment) -> Self {
        self.past_epoch = epoch;
        self
    }

    /// Display a host's speaker label for this owner's confirmed `By::Person`
    /// lines. It never determines attribution or changes the storage key.
    pub fn with_person_label(mut self, owner: Owner, label: String) -> Self {
        self.person_label = Some((owner, label));
        self
    }

    /// The confirmed display label for this owner's person lines, falling back
    /// to the permanent identity. It never changes attribution or storage keys.
    fn person_label<'a>(&'a self, owner: &'a Owner) -> &'a str {
        self.person_label
            .as_ref()
            .filter(|(key, _)| key == owner)
            .map_or(owner.person(), |(_, label)| label.as_str())
    }

    /// Statements written before the host knew a label hold the permanent
    /// identity. Read them under the label, so that they compare with new ones.
    fn relabel(&self, owner: &Owner, claim: &mut super::claim::Claim) {
        if claim.holder == owner.person() && !claim.other {
            claim.holder = self.person_label(owner).to_owned();
        }
    }

    /// Keep the editable locations used by hosts with remember and correct tools.
    pub fn with_short_facts(mut self) -> Self {
        let mut facts = crate::moirai::Recall::new(self.seat.clone()).with_past(self.past.clone());
        if let Some(scope) = &self.workspace {
            facts = facts.with_workspace(scope.clone());
        }
        if let Some(withdrew) = &self.withdrawn {
            facts = facts.leaving_out(withdrew.clone());
        }
        self.short_facts = Some(facts);
        self
    }

    /// Recall what was said in this workspace and what the person told about
    /// themselves anywhere. New extractions are asked to tell the two apart.
    /// Without it one owner has one memory, and no request changes.
    pub fn with_workspace(mut self, scope: WorkspaceScope) -> Self {
        self.short_facts = self
            .short_facts
            .map(|facts| facts.with_workspace(scope.clone()));
        self.workspace = Some(scope);
        self
    }

    /// What a note may draw on: the workspace that asks and the personal
    /// layer, without the rules that the person withdrew.
    fn offered(&self, view: Arc<dyn View>) -> Arc<dyn View> {
        if self.workspace.is_none() && self.withdrawn.is_none() {
            return view;
        }
        Scoped::new(view, self.workspace.clone(), self.withdrawn.clone())
    }

    /// Whether any of these is a message with a withdrawn rule.
    fn withdrew<'a>(&self, sources: impl IntoIterator<Item = &'a SourceRef>) -> bool {
        let rule = self.withdrawn.as_ref();
        rule.is_some_and(|rule| sources.into_iter().any(|source| rule(source)))
    }

    pub fn with_embed(mut self, embed: Arc<dyn Embed>) -> Self {
        self.embed = Some(embed);
        self
    }

    /// Keep a second vector of everything, of a model that runs on this
    /// computer. It answers a question by meaning only while the model of
    /// [`Engine::with_embed`] gives no answer, or if there is none. The two
    /// are never ranked together, because a weaker model only adds noise.
    pub fn with_shadow(mut self, shadow: Arc<dyn Embed>) -> Self {
        self.shadow = Some(shadow);
        self
    }

    /// Bind each live question after following the journal, using that
    /// attempt's exact reference time, visibility, deadline and view mark.
    pub fn with_live_judge(
        mut self,
        bind: impl Fn(
            &psys_outlets::outlets::HeardIn,
            &psys_outlets::outlets::Cx,
            super::ports::Mark,
            super::ports::Scope,
        ) -> Option<super::recall::TypedJudge>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        self.live_judge = Some(Arc::new(bind));
        self
    }

    pub fn with_judge(mut self, judge: Arc<dyn Judge>) -> Self {
        self.judge = Some(judge);
        self
    }

    /// Let confirmed use order memories that are equally relevant, and stop
    /// volunteering archived impressions. Without it, neither happens.
    pub fn with_usage(mut self, ledger: Arc<dyn super::recall::UsageLedger>) -> Self {
        self.usage = Some(ledger);
        self
    }

    pub fn with_thought(mut self, thought: Arc<dyn Thought>) -> Self {
        self.thoughts.retain(|old| old.name() != thought.name());
        self.thoughts.push(thought);
        // Settle how statements relate before anything is built on them.
        self.thoughts.sort_by_key(|t| match t.name() {
            "period" => 0,
            "duplicate" => 1,
            _ => 2,
        });
        self
    }

    // Never hold a process lock across seat calls. A cancelled reader can
    // reconstruct the cache from the same receipt stream.
    async fn ledger(&self, owner: &Owner) -> Result<ledger::Ledger, WorkerError> {
        let retired = self.retired(owner)?;
        let mut ledger = self
            .ledgers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(owner)
            .filter(|ledger| Arc::ptr_eq(&ledger.retired, &retired))
            .unwrap_or_default();
        ledger.retired = retired;
        ledger.refresh(self.seat.as_ref(), owner).await?;
        Ok(ledger)
    }

    fn remember(&self, owner: &Owner, ledger: ledger::Ledger) {
        self.ledgers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(owner.clone(), ledger);
    }

    /// Read advice separately from recall. A changed or disputed source
    /// suspends its dependent methods until they are reconsidered.
    pub async fn suggestions(
        &self,
        owner: &Owner,
        now: At,
    ) -> Result<Vec<Suggestion>, WorkerError> {
        let ledger = self.ledger(owner).await?;
        let mut suggestions = hypothesis::active(&ledger.rows, now);
        let ids = hypothesis::evidence(&ledger.rows, &suggestions);
        let through = ledger.through();
        self.remember(owner, ledger);
        self.follow(owner, &Cancel::default()).await?;
        let view = self.recall_view(owner).await?;
        let claims = view
            .recallable_at(owner, &ids, None)
            .await
            .map_err(|e| error(&e.0))?;
        hypothesis::supported(&mut suggestions, &ids, claims, owner.agent());
        let refs: Vec<_> = suggestions.iter().map(|s| record(s.seq)).collect();
        // A second follower can retire the evidence without a new receipt.
        // Methods live outside the projection, so check their claim sources.
        let evidence: Vec<_> = suggestions
            .iter()
            .flat_map(|s| &s.sources)
            .map(|&id| Ref::from(&record(id)))
            .collect();
        if !self
            .seat
            .fallen(&refs)
            .await
            .map_err(|e| error(&e.0))?
            .is_empty()
            || !self
                .seat
                .done(NAME, owner, through, 1)
                .await
                .map_err(|e| error(&e.0))?
                .is_empty()
            || (!evidence.is_empty()
                && self
                    .view
                    .has_retired(owner, &evidence)
                    .await
                    .map_err(|e| error(&e.0))?)
        {
            return Err(error("advice changed during selection"));
        }
        Ok(suggestions)
    }

    /// Select up to `width` independent steps. The host must claim each one
    /// and recheck its basis before sending. Uncommitted steps remain selectable.
    pub async fn ready(&self, owner: &Owner, width: usize) -> Result<Vec<Todo>, WorkerError> {
        Ok(self.ready_with_follow(owner, width).await?.0)
    }

    /// Return the projection result from this selection without an extra follow.
    pub async fn ready_with_follow(
        &self,
        owner: &Owner,
        width: usize,
    ) -> Result<(Vec<Todo>, Followed), WorkerError> {
        self.ready_excluding(owner, width, &HashSet::new()).await
    }

    /// A host may defer a failed comparison for the rest of this run.
    /// Other comparisons and extractions remain runnable without treating
    /// either disputed endpoint as a settled fact.
    pub async fn ready_excluding(
        &self,
        owner: &Owner,
        width: usize,
        blocked: &HashSet<StepKey>,
    ) -> Result<(Vec<Todo>, Followed), WorkerError> {
        self.ready_at(owner, width, blocked, &mut Look::default())
            .await
    }

    async fn ready_at(
        &self,
        owner: &Owner,
        width: usize,
        blocked: &HashSet<StepKey>,
        look: &mut Look,
    ) -> Result<(Vec<Todo>, Followed), WorkerError> {
        if width == 0 {
            return Ok((Vec::new(), Followed::default()));
        }
        // Fence the snapshot before following the projection. A correction
        // between the two reads must not authorize an out-of-date decision.
        let (mut ledger, ended, followed) = loop {
            let ledger = self.ledger(owner).await?;
            let (followed, ended) = self
                .follow_ended(owner, &Cancel::default(), None)
                .await?
                .unwrap_or_default();
            // Editing a journal can retire records without advancing the seat.
            // Rebuild only when this follow discovered a different revision.
            if Arc::ptr_eq(&ledger.retired, &self.retired(owner)?) {
                break (ledger, ended, followed);
            }
        };
        let mut pairs = link::Pairs::find(&ledger)?;
        let mut deferred = HashSet::new();
        pairs.0.retain(|&(a, b)| {
            if ledger.finished("compare", &format!("{a}/{b}"))
                || blocked.contains(&StepKey(format!("compare/1/{a}/{b}")))
            {
                deferred.extend([a, b]);
                return false;
            }
            true
        });
        let mut work = if !pairs.0.is_empty() {
            self.think(owner, &mut ledger, 1, &pairs, &deferred).await?
        } else {
            vec![]
        };
        work.retain(|item| !matches!(item, Work::Ask(p) if blocked.contains(&p.step.key)));
        if work.is_empty() {
            // Comparisons can share endpoints. Settle one before selecting
            // another comparison or an unrelated extraction.
            work = self.recompare(owner, &ledger, 1, &pairs)?;
        }
        if pairs.0.is_empty() && work.len() < width {
            work.extend(
                self.form(owner, &mut ledger, ended, width - work.len(), look)
                    .await?,
            );
        }
        if work.is_empty() && pairs.0.is_empty() {
            work = self
                .think(owner, &mut ledger, width, &pairs, &deferred)
                .await?;
        }
        if work.is_empty() && pairs.0.is_empty() {
            work = self.contested_work(owner, &ledger, blocked)?;
        }
        if work.is_empty()
            && pairs.0.is_empty()
            && let Some(policy) = self.dreamer.as_deref().filter(|p| p.owner == *owner)
            && let Some(item) = self.dream(policy, &ledger).await?
        {
            work.push(item);
        }
        Ok((self.select(owner, ledger, work).await?, followed))
    }

    /// Remember a pair that one recall showed together and that might be two
    /// states of the same thing. `ready` offers its comparison when no other
    /// work is left, so recall itself neither asks a model nor writes.
    pub fn notice(&self, owner: &Owner, pair: (u64, u64)) {
        self.contested
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(owner.clone(), pair);
    }

    /// Only the comparison for the pair last noticed, for a host that can wait
    /// for it before it answers. `None` if the pair is settled or has gone.
    /// The caller sets the time limit, and commits the verdict like any step.
    pub async fn adjudicate(&self, owner: &Owner) -> Result<Option<Todo>, WorkerError> {
        self.follow(owner, &Cancel::default()).await?;
        let ledger = self.ledger(owner).await?;
        let work = self.contested_work(owner, &ledger, &HashSet::new())?;
        Ok(self.select(owner, ledger, work).await?.pop())
    }

    /// Check each step's sources once more and keep its request for `read`.
    async fn select(
        &self,
        owner: &Owner,
        ledger: ledger::Ledger,
        work: Vec<Work>,
    ) -> Result<Vec<Todo>, WorkerError> {
        let selected = !work.is_empty();
        let mut available = Vec::new();
        for item in work {
            let step = match &item {
                Work::Ask(p) => &p.step,
                Work::Ready(step, _) => step,
            };
            if self
                .seat
                .fallen(&step.basis)
                .await
                .map_err(|_| error("cannot confirm sources"))?
                .is_empty()
            {
                available.push(item);
            }
        }
        if selected && available.is_empty() {
            return Err(error("source withdrawn during selection"));
        }
        let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        let cache = pending.entry(owner.clone()).or_default();
        // A concurrent follow can invalidate the snapshot during selection.
        if !Arc::ptr_eq(&ledger.retired, &cache.retired) {
            return Err(error("journal revision during selection"));
        }
        if cache.withdrawal > ledger.withdrawal {
            return Err(error("withdrawal during selection"));
        }
        let requests = &mut cache.asks;
        requests.retain(|(key, _), _| !ledger.done.contains(key));
        self.remember(owner, ledger);
        let mut todos = Vec::new();
        for item in available {
            todos.push(match item {
                Work::Ready(step, proposals) => {
                    check_past(&step, &proposals)?;
                    Todo::Ready(step, proposals)
                }
                Work::Ask(p) => {
                    let todo = Todo::Ask(p.step.clone(), p.runs.clone());
                    requests.insert((p.step.key.clone(), p.step.seen), Arc::new(p));
                    todo
                }
            });
        }
        Ok(todos)
    }

    fn request(&self, step: &Step) -> Option<Arc<Pending>> {
        self.pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&step.owner)?
            .asks
            .get(&(step.key.clone(), step.seen))
            .filter(|p| p.step == *step)
            .cloned()
    }
}

impl Worker for Engine {
    fn name(&self) -> &str {
        NAME
    }

    fn next<'a>(
        &'a self,
        owner: &'a Owner,
        now: At,
    ) -> BoxFuture<'a, Result<Option<Todo>, WorkerError>> {
        Box::pin(async move {
            let mut look = Look {
                now: Some(now),
                waiting: None,
            };
            let none = HashSet::new();
            let (mut ready, _) = self.ready_at(owner, 1, &none, &mut look).await?;
            let mut waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
            match look.waiting {
                Some(left) => waiting.insert(owner.clone(), left),
                None => waiting.remove(owner),
            };
            Ok(ready.pop())
        })
    }

    fn wake_at<'a>(
        &'a self,
        owner: &'a Owner,
        _: At,
    ) -> BoxFuture<'a, Result<Option<At>, WorkerError>> {
        Box::pin(async move { Ok(self.waiting(owner).map(|left| left.due)) })
    }

    fn read(&self, step: &Step, asked: &[Asked<'_>]) -> Result<Vec<Proposal>, WorkerError> {
        let pending = self.request(step).ok_or_else(|| error("request expired"))?;
        if asked.len() != 1 + pending.runs.others.len() {
            return Err(error("unexpected request"));
        }
        let original = pending
            .runs
            .iter()
            .zip(asked)
            .map(|(run, reply)| {
                let mut sent = reply.run.clone();
                sent.limits.ms = run.limits.ms;
                if sent != *run || reply.run.limits.ms > run.limits.ms {
                    return Err(error("request changed"));
                }
                Ok(Asked {
                    run,
                    answer: reply.answer,
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        let mut records = (pending.decode)(&original)?;
        records.extend(pending.turn_input.clone());
        check_past(step, &records)?;
        Ok(records)
    }

    fn shorter(&self, _: &Step, _: &Private) -> Option<Private> {
        None
    }

    fn give_up(&self, step: &Step) -> Vec<Proposal> {
        let pending = self.request(step);
        if let Some(draw) = pending.as_ref().and_then(|p| p.draw.as_ref()) {
            return vec![draw.left_out(&step.basis, "gave_up")];
        }
        let mut records = vec![ledger::omitted(&step.basis, "gave_up")];
        records.extend(pending.and_then(|p| p.turn_input.clone()));
        records
    }
}

pub(super) fn valid_metadata(step: &Step, p: &Proposal) -> bool {
    let body = &p.body.0;
    match p.kind.as_str() {
        kind::DOUBT => serde_json::from_str::<extract::Doubt>(body).is_ok(),
        kind::LEFT_OUT if step.key.0.starts_with("form/") => {
            serde_json::from_str::<extract::Coverage>(body).is_ok()
        }
        kind::LEFT_OUT => {
            serde_json::from_str::<serde_json::Value>(body).is_ok_and(|v| v.is_object())
        }
        kind::LINK => serde_json::from_str::<link::Link>(body).is_ok(),
        kind::TURN_INPUT => serde_json::from_str::<think::Frozen>(body).is_ok(),
        _ => false,
    }
}

fn check_past(step: &Step, rows: &[Proposal]) -> Result<(), WorkerError> {
    if !Role::Past.permits_step(step) || !Role::Past.permits_batch(step, rows) {
        return Err(error("unauthorized background proposal"));
    }
    Ok(())
}
