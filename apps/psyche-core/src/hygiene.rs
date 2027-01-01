// SPDX-License-Identifier: AGPL-3.0-only
//! Keeps Moirai's durable memories in order beside a PostgreSQL seat: what was
//! really used, what leaves the working set, and when it is reflected on. The seat
//! stays the only source. Everything here can be derived from it again, except
//! the counts and the archive flag.
use crate::recall::MemoryStore;
use psys_cognition::mind::{
    claim::{Claim, Moment, Ref},
    engine::{self, Engine},
    external::{arrivals::Arrivals, documents::Documents},
    hygiene::{LastRank, Memory, Opening, Retention, Signal},
    ports::Item,
    recall::{Habits, RankAudit, UsageLedger, Withdrawals},
    thought::reflections,
};
use psys_kit::seat::CoreSeat;
use psys_outlets::{
    BoxFuture,
    commit::{Proposal, RecordReader, Step},
    outlets::How,
    past::{By, GroupedStretch, Line, Past, Stretch, What},
    run::{Asked, Private, Todo, Worker, WorkerError},
};
use psys_recall_pg::memory::{MemoryBook, Report, Settled};
use psys_types::{At, Owner, SourceRef, StepKey, Unsure};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

const DAY_MS: i64 = 24 * 60 * 60 * 1_000;
/// How long a memory stays in the working set after it was learned or used.
const WORKING_MS: i64 = 30 * DAY_MS;
/// Upkeep covers the owner's whole memory, so it shares one project here.
/// Recall separates the folders, see [`crate::memory::workspace`].
const PROJECT: &str = "conversation";
/// Runs reported at a time, and how far to look back for one that an earlier
/// process left half reported. Each memory remembers the last
/// [`psys_cognition::mind::hygiene::EVENTS_KEPT`] events of a kind. That is
/// twice as many, so a run seen twice counts once.
const RECENT_RUNS: usize = 32;
/// Every conversation has to rest this long before anything is built on it.
const REST_MS: u64 = 10 * 60 * 1_000;
/// How often each kind of reflection may ask a model before the next
/// conversation. The rest of a long backlog follows in later rests.
const ASKS_PER_REST: usize = 4;
/// An absence must not keep a conversation from opening for longer.
const OPEN_WITHIN: Duration = Duration::from_secs(30);
const ATTEMPTS: u32 = 3;

fn moment(at: At) -> Moment {
    Moment(i64::try_from(at.0).unwrap_or(i64::MAX))
}

/// Whether an earlier version stored this claim as a standing request, which
/// it promised to keep. New claims carry no such mark.
fn standing(claim: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(claim).is_ok_and(|claim| claim["always"] == true)
}

fn record(seq: u64) -> Ref {
    Ref {
        id: format!("record:{seq}"),
        revision: 1,
    }
}

fn sequence(source: &Ref) -> Option<u64> {
    source.id.strip_prefix("record:")?.parse().ok()
}

struct Authority<'a>(&'a dyn CoreSeat);

impl Withdrawals for Authority<'_> {
    fn fallen<'a>(
        &'a self,
        refs: &'a [SourceRef],
    ) -> BoxFuture<'a, Result<Vec<SourceRef>, Unsure>> {
        RecordReader::fallen(self.0, refs)
    }
}

#[derive(Default)]
struct State {
    habits: Arc<Habits>,
    /// The latest ranking of each memory, until it is stored with the memory.
    ranks: BTreeMap<u64, LastRank>,
    /// Ended runs whose use is stored. A late result raises the revision, and
    /// the run is read again.
    reported: HashSet<SourceRef>,
    /// When the last reported run ended. Unknown at first and after a failure,
    /// and then the store tells.
    until: Option<At>,
    /// When the next memory leaves the working set.
    due: Option<Moment>,
    tried: u64,
    /// Seat records looked at for new memories.
    through: Option<u64>,
}

pub(crate) struct Hygiene {
    store: MemoryStore,
    seat: Arc<dyn CoreSeat>,
    past: Arc<dyn Past>,
    owner: Owner,
    state: Mutex<State>,
}

impl Hygiene {
    pub fn new(
        store: MemoryStore,
        seat: Arc<dyn CoreSeat>,
        past: Arc<dyn Past>,
        owner: Owner,
    ) -> Self {
        Self {
            store,
            seat,
            past,
            owner,
            state: Mutex::default(),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn book<'a>(&'a self, live: &'a Authority<'a>) -> MemoryBook<'a> {
        MemoryBook::new(
            &self.store.pool,
            live,
            self.store.seat,
            &self.owner,
            PROJECT,
            true,
        )
    }

    /// Before a conversation goes on: store what it said last time and how it
    /// was used, and only then thin out the working set. The conversation must
    /// not go on after a failure. Nothing is lost by one, since the seat still
    /// holds the records and the next call continues where this one stopped.
    pub async fn open(&self, now: At) -> Result<Settled, Unsure> {
        let work = async {
            for _ in 1..ATTEMPTS {
                // Another session can hold the seat for a moment.
                if let Ok(settled) = self.tend(now).await {
                    return Ok(settled);
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            self.tend(now).await
        };
        tokio::time::timeout(OPEN_WITHIN, work)
            .await
            .unwrap_or_else(|_| Err(Unsure("memory storage timed out".into())))
    }

    /// Do the same after each exchange. Cheap when there is nothing new.
    pub async fn tend(&self, now: At) -> Result<Settled, Unsure> {
        let tried = now;
        let now = moment(now);
        let live = Authority(self.seat.as_ref());
        let book = self.book(&live);
        let (through, until, due) = {
            let mut state = self.state();
            state.tried = tried.0;
            // Taken, so that a failure below leaves it unknown.
            (state.through, state.until.take(), state.due)
        };
        let first = through.is_none();
        let quiet = due.is_none_or(|due| now < due);
        let after = match through {
            Some(seq) => seq,
            None => book.through().await?,
        };
        let (pending, last) = self.learned(after).await?;
        let (runs, until) = self.unreported(&book, until).await?;
        let ranks = self.state().ranks.clone();
        if !first && quiet && pending.is_empty() && runs.is_empty() && ranks.is_empty() {
            let mut state = self.state();
            state.through = Some(last);
            state.until = until;
            return Ok(Settled::default());
        }
        let mut texts = BTreeMap::new();
        if !runs.is_empty() {
            let given: BTreeSet<Ref> = runs.iter().flat_map(Ended::memories).collect();
            let given: Vec<Ref> = given.into_iter().collect();
            for row in book.find(now, &given).await? {
                let memory = row.stored.memory;
                texts.insert(memory.source, memory.text);
            }
            texts.extend(pending.iter().map(|m| (m.source.clone(), m.text.clone())));
        }
        let events = batches(runs.iter().map(|run| reports(run, &texts)));
        let stored: Vec<_> = ranks.iter().map(|(seq, r)| (record(*seq), *r)).collect();
        let settled = book.settle(now, &pending, &events, &stored).await?;
        let mut habits = Habits::default();
        for (source, working, usage) in book.habits().await? {
            let Some(seq) = sequence(&source) else {
                continue;
            };
            if usage.last_used_at.is_some() {
                habits.usage.insert(Item::Claim(seq), usage);
            }
            if !working {
                habits.archived.insert(seq);
            }
        }
        let mut state = self.state();
        state.habits = Arc::new(habits);
        state.through = Some(last);
        state.until = until.max(runs.last().map(|ended| ended.at));
        state.due = settled.next;
        state.ranks.retain(|seq, rank| ranks.get(seq) != Some(rank));
        state
            .reported
            .extend(runs.into_iter().map(|ended| ended.run.source));
        Ok(settled)
    }

    /// Memories that the seat holds and the store does not know yet.
    async fn learned(&self, mut after: u64) -> Result<(Vec<Memory>, u64), Unsure> {
        let mut found = Vec::new();
        loop {
            let page = self
                .seat
                .read(engine::NAME, &self.owner, after, 256)
                .await?;
            let Some(last) = page.last() else {
                return Ok((found, after));
            };
            after = last.seq;
            for row in page {
                if row.proposal.kind != engine::kind::CLAIM {
                    continue;
                }
                let claim: Claim = serde_json::from_str(&row.proposal.body.0)
                    .map_err(|_| Unsure("a memory record is damaged".into()))?;
                if claim.text.trim().is_empty() || claim.text.contains('\0') {
                    continue;
                }
                let (retention, prune_at) = if standing(&row.proposal.body.0) {
                    (Retention::Permanent, Moment(i64::MAX))
                } else {
                    let end = claim.learned_at.0.saturating_add(WORKING_MS);
                    (Retention::Standard, Moment(end))
                };
                found.push(Memory {
                    source: record(row.seq),
                    text: claim.text,
                    created_at: claim.learned_at,
                    prune_at,
                    private: true,
                    retention,
                    opening: Opening::None,
                });
            }
        }
    }

    /// Ended runs whose use is not stored yet, oldest first, and when the last
    /// stored one ended.
    async fn unreported(
        &self,
        book: &MemoryBook<'_>,
        until: Option<At>,
    ) -> Result<(Vec<Ended>, Option<At>), Unsure> {
        let mut ended = self.past.ended(&self.owner).await?;
        ended.sort_by_key(|(_, at)| *at);
        let until = match until {
            Some(at) => Some(at),
            None => {
                let events = book.events().await?;
                let run = |event| Some(str::rsplit_once(event, '#')?.0);
                let known: HashSet<_> = events.iter().filter_map(|e| run(e)).collect();
                let last = ended.iter().rfind(|(run, _)| known.contains(&*run.id));
                last.map(|(_, at)| *at)
            }
        };
        let stored = ended.partition_point(|(_, at)| until.is_some_and(|until| *at <= until));
        // A child can settle long after its run. That raises the revision, and
        // only the new handoff may count, since older events are forgotten.
        let (old, recent) = ended.split_at(stored.saturating_sub(RECENT_RUNS));
        let new: HashMap<_, _> = {
            let state = self.state();
            let since = old.last().map(|(_, at)| *at);
            let old = old.iter().filter(|(run, _)| run.revision > 1);
            old.map(|(run, _)| (run, since))
                .chain(recent.iter().map(|(run, _)| (run, None)))
                .filter(|(run, _)| !state.reported.contains(run))
                .map(|(run, since)| (run.clone(), since))
                .collect()
        };
        if new.is_empty() {
            return Ok((vec![], until));
        }
        // A run can use what an earlier one of its session was given.
        let ends: BTreeMap<_, _> = ended.into_iter().collect();
        let sources: Vec<_> = ends.keys().cloned().collect();
        let all = self.past.grouped_stretches(&self.owner, &sources).await?;
        let mut all: Vec<_> = all
            .into_iter()
            .filter_map(|run| ends.get(&run.stretch.source).map(|at| (run, *at)))
            .collect();
        all.sort_by_key(|(_, at)| *at);
        Ok((carry(all, |run| new.get(run).copied()), until))
    }

    /// When upkeep has work of its own. After a failure it waits a while.
    fn wake_at(&self) -> Option<At> {
        let state = self.state();
        let due = At(u64::try_from(state.due?.0).unwrap_or(0));
        let again = At(state.tried.saturating_add(REST_MS));
        Some(if due.0 <= state.tried { again } else { due })
    }
}

impl UsageLedger for Hygiene {
    fn habits(&self, owner: &Owner) -> Arc<Habits> {
        if *owner == self.owner {
            self.state().habits.clone()
        } else {
            Arc::default()
        }
    }

    fn ranked(&self, owner: &Owner, now: Moment, ranks: Vec<(u64, RankAudit)>) {
        if *owner == self.owner {
            let ranks = ranks
                .into_iter()
                .map(|(seq, audit)| (seq, LastRank { at: now, audit }));
            self.state().ranks.extend(ranks);
        }
    }
}

/// The stable ID of what one run did.
fn event(run: &SourceRef, what: &str) -> String {
    format!("{}#{what}", run.id)
}

/// The records behind the memories in one note.
fn memories(line: &Line) -> impl Iterator<Item = Ref> {
    let from = match &line.what {
        What::Noted { plug, from, .. } if plug.starts_with("moirai.") => from.as_slice(),
        _ => &[],
    };
    let from = from.iter().map(Ref::from);
    from.filter(|source| sequence(source).is_some())
}

/// Those that one run was given itself.
fn given(run: &Stretch) -> BTreeSet<Ref> {
    run.lines.iter().flat_map(memories).collect()
}

/// An ended run, and what it still had in view from earlier in its session.
struct Ended {
    run: Stretch,
    at: At,
    carried: BTreeSet<Ref>,
    /// What the person had said there.
    asked: String,
    /// The rest was reported before. Only a handoff since then is new.
    since: Option<At>,
}

impl Ended {
    fn memories(&self) -> BTreeSet<Ref> {
        given(&self.run).union(&self.carried).cloned().collect()
    }
}

/// Follow each session through its runs, oldest first. A note stays in view
/// until a compaction cut passes it. A copied session starts without the notes
/// of its original, because the journal does not report those as its own.
/// Returns the wanted runs, each with its [`Ended::since`].
fn carry(
    runs: Vec<(GroupedStretch, At)>,
    wanted: impl Fn(&SourceRef) -> Option<Option<At>>,
) -> Vec<Ended> {
    type Seen = (u64, Vec<Ref>, String);
    let mut sessions = BTreeMap::<String, Vec<Seen>>::new();
    let mut found = Vec::new();
    for (GroupedStretch { stretch, groups }, at) in runs {
        let seen = sessions.entry(stretch.session.clone()).or_default();
        let cut = groups.iter().map(|g| g.after_cut).min().unwrap_or(0);
        seen.retain(|(exchange, ..)| *exchange > cut);
        let view = wanted(&stretch.source).map(|since| {
            let carried = seen.iter().flat_map(|(_, from, _)| from).cloned().collect();
            let asked: Vec<_> = seen.iter().map(|(.., said)| &**said).collect();
            (carried, asked.join("\n"), since)
        });
        for (n, line) in stretch.lines.iter().enumerate() {
            let said = match &line.what {
                What::Said {
                    by: By::Person,
                    text,
                } => text.clone(),
                _ => String::new(),
            };
            let from: Vec<_> = memories(line).collect();
            if !from.is_empty() || !said.is_empty() {
                // A store without compaction keeps everything in view.
                let exchange = groups.get(n).map_or(u64::MAX, |g| g.exchange);
                seen.push((exchange, from, said));
            }
        }
        if let Some((carried, asked, since)) = view {
            found.push(Ended {
                run: stretch,
                at,
                carried,
                asked,
                since,
            });
        }
    }
    found
}

/// What one ended run did with the memories in its view. Showing a memory is
/// an exposure and never counts as use. It was used if the answer repeats what
/// only the memory said, and handed off if the task of a started child does.
fn reports(ended: &Ended, texts: &BTreeMap<Ref, String>) -> Vec<Report> {
    let (run, at) = (&ended.run, moment(ended.at));
    let (mut asked, mut answer) = (ended.asked.clone(), String::new());
    let mut tasks = Vec::new();
    let add = |to: &mut String, text: &str| {
        to.push('\n');
        to.push_str(text);
    };
    for line in &run.lines {
        match &line.what {
            What::Said {
                by: By::Person,
                text,
            } => add(&mut asked, text),
            What::Said {
                by: By::Agent,
                text,
            } => add(&mut answer, text),
            What::Did {
                tool,
                args,
                how: How::Done | How::Failed | How::Cut,
                ..
            } if tool == "delegate" => {
                let args: serde_json::Value = serde_json::from_str(&args.0).unwrap_or_default();
                let task = words(args["task"].as_str().unwrap_or_default());
                tasks.push((at.max(moment(line.at)), task));
            }
            _ => {}
        }
    }
    let shown = given(run);
    let sources = ended.memories();
    let given: Vec<_> = sources
        .iter()
        .filter_map(|source| Some((source, texts.get(source)?.as_str())))
        .collect();
    let asked = words(&asked);
    let used = repeated(&given, &asked, &words(&answer));
    // A memory was handed off when the first child whose task has it settled.
    // That can be long after the run, and a later child does not change it.
    tasks.sort_by_key(|(settled, _)| *settled);
    let mut attached = BTreeMap::new();
    for (settled, task) in &tasks {
        for source in repeated(&given, &asked, task) {
            attached.entry(source).or_insert(*settled);
        }
    }
    let report = |source: &Ref, what: &str, signal| Report {
        source: source.clone(),
        event: event(&run.source, what),
        signal,
        at,
    };
    let handoff = |(source, settled): (&&Ref, &Moment)| Report {
        at: *settled,
        ..report(source, "handoff", Signal::HandoffAttached)
    };
    if let Some(since) = ended.since.map(moment) {
        attached.retain(|_, settled| *settled > since);
        return attached.iter().map(handoff).collect();
    }
    let mut found: Vec<_> = given
        .iter()
        .filter(|(source, _)| shown.contains(source))
        .map(|(source, _)| report(source, "shown", Signal::Exposed))
        .collect();
    found.extend(used.iter().map(|s| report(s, "used", Signal::ConfirmedUse)));
    found.extend(attached.iter().map(handoff));
    found
}

/// Order all events by time, since a handoff can be later than the next runs,
/// and split them so that each batch comes from at most [`RECENT_RUNS`] runs.
fn batches(runs: impl Iterator<Item = Vec<Report>>) -> Vec<Vec<Report>> {
    let mut events: Vec<_> = (0..)
        .zip(runs)
        .flat_map(|(run, events): (usize, _)| events.into_iter().map(move |e| (run, e)))
        .collect();
    events.sort_by_key(|(_, event)| event.at);
    let mut found: Vec<Vec<_>> = vec![];
    let mut from = HashSet::new();
    for (run, event) in events {
        if found.is_empty() || (from.len() == RECENT_RUNS && !from.contains(&run)) {
            found.push(vec![]);
            from.clear();
        }
        from.insert(run);
        found.last_mut().expect("a batch").push(event);
    }
    found
}

/// Words that carry content. Short ASCII words are mostly grammar.
fn words(text: &str) -> BTreeSet<String> {
    const GRAMMAR: &[&str] = &[
        "about", "after", "also", "and", "are", "because", "been", "before", "but", "can", "did",
        "does", "for", "from", "had", "has", "have", "her", "his", "into", "its", "not", "now",
        "our", "she", "that", "the", "their", "them", "then", "there", "they", "this", "was",
        "were", "what", "when", "where", "which", "who", "will", "with", "would", "you", "your",
    ];
    text.split(|c: char| !c.is_alphanumeric())
        .map(str::to_lowercase)
        .filter(|w| !w.is_ascii() || w.len() > 2 || w.bytes().any(|b| b.is_ascii_digit()))
        .filter(|w| !w.is_empty() && !GRAMMAR.contains(&w.as_str()))
        .collect()
}

/// Korean attaches particles to a word, so compare how such words begin.
fn same(a: &str, b: &str) -> bool {
    if a == b || a.is_ascii() || b.is_ascii() {
        return a == b;
    }
    let shared = a.chars().zip(b.chars()).take_while(|(a, b)| a == b).count();
    shared >= 2 && shared * 2 >= a.chars().count().max(b.chars().count())
}

/// The given memories whose own words come back in `text`: at least half of
/// what the person had not said already. Of two that share words, such as an
/// old and a new value, only the one that explains more of the text counts.
fn repeated<'a>(
    given: &[(&'a Ref, &str)],
    asked: &BTreeSet<String>,
    text: &BTreeSet<String>,
) -> Vec<&'a Ref> {
    let hits: Vec<_> = given
        .iter()
        .map(|(source, memory)| {
            let own: BTreeSet<_> = words(memory)
                .into_iter()
                .filter(|w| !asked.iter().any(|a| same(a, w)))
                .collect();
            let hits: BTreeSet<_> = own
                .iter()
                .filter(|w| text.iter().any(|t| same(t, w)))
                .cloned()
                .collect();
            (*source, hits.len() * 2 >= own.len(), hits)
        })
        .collect();
    hits.iter()
        .filter(|(_, enough, own)| {
            *enough
                && !own.is_empty()
                && !hits
                    .iter()
                    .any(|(.., other)| own.len() < other.len() && own.is_subset(other))
        })
        .map(|(source, ..)| *source)
        .collect()
}

#[derive(Default)]
struct Rest {
    /// The last exchange in the journal, whichever process had it. Unknown
    /// until the first look.
    since: Option<u64>,
    /// The latest of everything that was learned from.
    learned: u64,
    /// Steps handed out for each reflection. A retry has the same key and
    /// counts once.
    asked: [HashSet<StepKey>; 3],
    /// Reflections that used up their requests.
    spent: [bool; 3],
    done: bool,
}

/// The memory worker with its upkeep. New statements always come first. Names,
/// readings and pages follow once the conversation rests, so writing a memory
/// costs no more than before and a page never delays an answer. A process that
/// ended too early leaves them to the next one.
pub(crate) struct Tended {
    engine: Engine,
    /// One engine for each, so that the later ones read what the earlier wrote.
    reflections: [Engine; 3],
    past: Arc<dyn Past>,
    /// The conversations alone. Mail or a screen does not disturb a rest.
    talks: Arc<dyn Past>,
    hygiene: Option<Arc<Hygiene>>,
    documents: Option<Documents>,
    /// One for each store of originals that it learns from.
    arrivals: Vec<Arrivals>,
    /// Somebody was told that the documents have to wait.
    waiting: AtomicBool,
    rest: Mutex<Rest>,
}

impl Tended {
    pub fn new(engine: Engine, past: Arc<dyn Past>, hygiene: Option<Arc<Hygiene>>) -> Self {
        Self {
            reflections: reflections().map(|thought| engine.clone().with_thought(thought)),
            engine,
            talks: past.clone(),
            past,
            hygiene,
            documents: None,
            arrivals: vec![],
            waiting: AtomicBool::new(false),
            rest: Mutex::default(),
        }
    }

    /// Where the conversations stand alone, if `past` also holds originals.
    pub fn with_talks(mut self, talks: Arc<dyn Past>) -> Self {
        self.talks = talks;
        self
    }

    /// Also learns from these documents, after the conversations.
    pub fn with_documents(mut self, documents: Option<Documents>) -> Self {
        self.documents = documents;
        self
    }

    /// Also learns from messages and screens, after the conversations.
    pub fn with_arrivals(mut self, arrivals: Vec<Arrivals>) -> Self {
        self.arrivals = arrivals;
        self
    }

    /// The conversations go on without the documents. Each later look tries them again, and the
    /// first failure of a conversation is told.
    fn or_later<T: Default>(&self, result: Result<T, WorkerError>) -> T {
        result.unwrap_or_else(|WorkerError(cause)| {
            if !self.waiting.swap(true, Ordering::Relaxed) {
                crate::report()(&format!(
                    "documents or messages wait to be learned ({cause})"
                ));
            }
            T::default()
        })
    }

    fn rest(&self) -> std::sync::MutexGuard<'_, Rest> {
        self.rest.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn reflect(&self, owner: &Owner, now: At) -> Result<Option<Todo>, WorkerError> {
        let last = async |past: &dyn Past| {
            let ended = past.ended(owner).await.map_err(|e| WorkerError(e.0))?;
            Ok::<_, WorkerError>(ended.iter().map(|(_, at)| at.0).max().unwrap_or(0))
        };
        let talked = last(self.talks.as_ref()).await?;
        let learned = last(self.past.as_ref()).await?;
        {
            let mut rest = self.rest();
            if rest.since.is_none_or(|since| talked > since) || learned > rest.learned {
                *rest = Rest {
                    since: rest.since.max(Some(talked)),
                    learned: learned.max(rest.learned),
                    ..Rest::default()
                };
            }
            let since = rest.since.unwrap_or(0);
            if rest.done || now.0 < since.saturating_add(REST_MS) {
                return Ok(None);
            }
        }
        for (n, engine) in self.reflections.iter().enumerate() {
            if self.rest().spent[n] {
                continue;
            }
            let Some(todo) = engine.next(owner, now).await? else {
                continue;
            };
            if let Todo::Ask(step, _) = &todo {
                let mut rest = self.rest();
                let asked = &mut rest.asked[n];
                if !asked.contains(&step.key) && asked.len() == ASKS_PER_REST {
                    rest.spent[n] = true;
                    continue;
                }
                asked.insert(step.key.clone());
            }
            return Ok(Some(todo));
        }
        self.rest().done = true;
        Ok(None)
    }
}

impl Worker for Tended {
    fn name(&self) -> &str {
        self.engine.name()
    }

    fn next<'a>(
        &'a self,
        owner: &'a Owner,
        now: At,
    ) -> BoxFuture<'a, Result<Option<Todo>, WorkerError>> {
        Box::pin(async move {
            if let Some(documents) = &self.documents {
                self.or_later(documents.settle(owner, now).await);
            }
            for arrivals in &self.arrivals {
                self.or_later(arrivals.settle(owner, now).await);
            }
            if let Some(todo) = self.engine.next(owner, now).await? {
                return Ok(Some(todo));
            }
            if let Some(hygiene) = &self.hygiene
                && let Err(cause) = hygiene.tend(now).await
            {
                // The records are safe in the seat. The next exchange retries.
                eprintln!("psyche: memory upkeep is waiting ({})", cause.0);
            }
            if let Some(documents) = &self.documents
                && let Some(todo) = self.or_later(documents.next(owner, now).await)
            {
                return Ok(Some(todo));
            }
            for arrivals in &self.arrivals {
                if let Some(todo) = self.or_later(arrivals.next(owner, now).await) {
                    return Ok(Some(todo));
                }
            }
            self.reflect(owner, now).await
        })
    }

    fn wake_at<'a>(
        &'a self,
        _: &'a Owner,
        _: At,
    ) -> BoxFuture<'a, Result<Option<At>, WorkerError>> {
        Box::pin(async move {
            let reflection = {
                let rest = self.rest();
                let since = rest.since.filter(|_| !rest.done);
                since.map(|since| At(since.saturating_add(REST_MS)))
            };
            let upkeep = self.hygiene.as_ref().and_then(|h| h.wake_at());
            let documents = self.documents.as_ref().and_then(Documents::wake_at);
            let arrivals = self.arrivals.iter().filter_map(Arrivals::wake_at);
            let learning = documents.into_iter().chain(arrivals);
            Ok(reflection.into_iter().chain(upkeep).chain(learning).min())
        })
    }

    fn read(&self, step: &Step, asked: &[Asked<'_>]) -> Result<Vec<Proposal>, WorkerError> {
        if Documents::owns(step) {
            return Documents::read(asked);
        }
        if Arrivals::owns(step) {
            return Arrivals::read(asked);
        }
        self.engine.read(step, asked)
    }

    fn shorter(&self, step: &Step, run: &Private) -> Option<Private> {
        self.engine.shorter(step, run)
    }

    fn give_up(&self, step: &Step) -> Vec<Proposal> {
        if Documents::owns(step) || Arrivals::owns(step) {
            // The next version brings what this one could not.
            return vec![];
        }
        self.engine.give_up(step)
    }
}

#[cfg(test)]
mod tests;
