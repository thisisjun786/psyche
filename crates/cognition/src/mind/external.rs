// SPDX-License-Identifier: AGPL-3.0-only
//! Memories whose source lies outside of every conversation, such as a file or a page. The core
//! hands in words that code found in the original. They are kept as what that source says, never
//! as what the person said, and each rests on the original itself and on nobody's summary.
//!
//! When an original changes, the earlier words stay with the time they held. When it is
//! withdrawn, everything here that came from it falls in the same way as for a spoken line.
use super::{
    claim::{Claim, Kind, Moment, Quote, Ref, Span, Standing, Verdict, Why, number, record},
    engine::{NAME, kind},
};
use psys_outlets::{
    At, BoxFuture, Json, Owner,
    commit::{Claimed, Commit, Committed, Proposal, Record, Refusal, Step, StepKey, Unsure},
    outlets::SourceRef,
    past::{By, Line, Past, Stretch, What},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::{Arc, Mutex, PoisonError},
};

pub mod arrivals;
pub mod documents;
mod trace;

pub use trace::trace;

/// The record of the quoted words, so that each claim has its line to point at.
const ORIGINAL: &str = "mind_original";
// A file seat reads its whole file for every page.
const PAGE: usize = 4096;
/// The most letters of a title that name a memory, as for a name that a model gives. The
/// title of a page can hold a whole address, which is longer than an index takes.
const LONGEST_NAME: usize = 128;
/// Another writer of the same step moved first. Its result counts as much.
const RACES: usize = 3;

/// What sort of original it is. An address alone makes nothing an outside source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceKind {
    /// A file that lies in a folder where agents work too.
    Document,
    /// A version that somebody put into a library for good, such as a commit.
    Published,
    Message,
    /// What was on a screen or heard.
    Screen,
}

/// Who wrote it, as far as the core knows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Author {
    /// A person, or nobody knows who.
    Person,
    /// An agent, by its name.
    Agent(String),
}

/// Where a version comes from. [`Originals::promote`] looks at this before it remembers anything.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Provenance {
    pub kind: SourceKind,
    pub author: Author,
    /// Not for anything from a hypothetical or a fictional space. Only what is real says
    /// something about the world.
    pub real: bool,
}

impl Provenance {
    /// Something real that people write.
    #[must_use]
    pub const fn person(kind: SourceKind) -> Self {
        Self {
            kind,
            author: Author::Person,
            real: true,
        }
    }
}

/// Tells the words of agents from those of people, where an original does not say who wrote it.
pub trait OwnWords: Send + Sync {
    /// The quotes of this version that an agent of the owner had put down itself before the
    /// original became as it is.
    fn among<'a>(
        &'a self,
        owner: &'a Owner,
        version: &'a Version,
    ) -> BoxFuture<'a, Result<HashSet<String>, Unsure>>;
}

/// One version of an original with what is worth remembering of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Version {
    pub from: Provenance,
    /// The original whatever its version.
    pub root: SourceRef,
    /// This version of it. An identity of its own, so that older ones stand as history.
    pub source: SourceRef,
    /// Where anyone can look it up again.
    pub address: String,
    pub title: String,
    /// When it changed out there.
    pub at: At,
    /// Where a recall may use it, as [`super::workspace::Workspace::id`] has it.
    pub workspace: String,
    /// Copied exactly from the original.
    pub facts: Vec<Fact>,
    /// Earlier quotes that it no longer has, with nothing in their place.
    pub ended: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fact {
    pub quote: String,
    /// The earlier quote of the same original whose place it takes.
    pub replaces: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Kept {
    v: u8,
    root: Ref,
    source: Ref,
    address: String,
    title: String,
    at: u64,
    workspace: String,
    /// The quotes, one to a line. The rest of the original never enters the memory.
    words: String,
}

/// A record that says something about an original.
enum Told {
    Kept(Kept),
    Claim(Claim),
    Verdict(Verdict),
    Drawn(documents::Drawn),
    Taken(arrivals::Taken),
}

impl Told {
    fn read(row: &Record) -> Result<Option<Self>, Unsure> {
        let text = &row.proposal.body.0;
        let (kind, key) = (row.proposal.kind.as_str(), &row.key.0);
        let told = if kind == ORIGINAL {
            serde_json::from_str(text).map(Self::Kept)
        } else if kind == documents::DRAWN {
            serde_json::from_str(text).map(Self::Drawn)
        } else if kind == arrivals::TAKEN {
            serde_json::from_str(text).map(Self::Taken)
        } else if kind == kind::CLAIM && key.starts_with("form/external/") {
            serde_json::from_str(text).map(Self::Claim)
        } else if kind == kind::VERDICT && key.starts_with("external/") {
            serde_json::from_str(text).map(Self::Verdict)
        } else {
            return Ok(None);
        };
        told.map(Some)
            .map_err(|_| Unsure(format!("record {}: unreadable", row.seq)))
    }
}

/// What came since a look.
#[derive(Default)]
struct News {
    done: Vec<String>,
    told: Vec<(u64, String, Told)>,
    gone: HashSet<u64>,
}

#[derive(Clone, Default)]
struct State {
    /// How far each list of the seat was read.
    record: u64,
    receipt: u64,
    fallen: u64,
    done: HashSet<String>,
    /// The last version of a document that was read, and what stands of each by its number.
    read: u64,
    drawn: BTreeMap<u64, (u64, documents::Drawn)>,
    /// The same for each shelf of originals.
    arrived: HashMap<String, u64>,
    taken: BTreeMap<(String, u64), (u64, arrivals::Taken)>,
    /// By the version, with the number of each record. The last one counts.
    kept: BTreeMap<String, Vec<(u64, Kept)>>,
    /// The claims with the same words from the same original, in the order they were written.
    said: HashMap<String, HashMap<String, Vec<u64>>>,
    /// The records of each step that holds claims.
    written: HashMap<String, Vec<(u64, Claim)>>,
    /// The claims whose place was taken, with each verdict that says so.
    replaced: HashMap<u64, BTreeMap<u64, Verdict>>,
    /// Which space wrote each claim, and since when it holds.
    seen: HashMap<u64, (String, Moment)>,
}

impl State {
    fn take(&mut self, news: News) {
        let read = news.done.iter().filter_map(|key| documents::read_by(key));
        self.read = read.max().unwrap_or_default().max(self.read);
        for (shelf, number) in news.done.iter().filter_map(|key| arrivals::read_by(key)) {
            let read = self.arrived.entry(shelf.to_owned()).or_default();
            *read = number.max(*read);
        }
        self.done.extend(news.done);
        for (seq, key, told) in news.told {
            self.add(seq, key, told);
        }
        if news.gone.is_empty() {
            return;
        }
        let stands = |seq: &u64| !news.gone.contains(seq);
        self.drawn.retain(|_, (seq, _)| stands(seq));
        self.taken.retain(|_, (seq, _)| stands(seq));
        self.kept.retain(|_, rows| {
            rows.retain(|(seq, _)| stands(seq));
            !rows.is_empty()
        });
        for said in self.said.values_mut() {
            said.retain(|_, seqs| {
                seqs.retain(stands);
                !seqs.is_empty()
            });
        }
        for written in self.written.values_mut() {
            written.retain(|(seq, _)| stands(seq));
        }
        self.replaced.retain(|_, verdicts| {
            verdicts.retain(|seq, _| stands(seq));
            !verdicts.is_empty()
        });
    }

    fn add(&mut self, seq: u64, key: String, told: Told) {
        match told {
            Told::Drawn(drawn) => {
                self.drawn.insert(drawn.edition.number, (seq, drawn));
            }
            Told::Taken(taken) => {
                self.taken.insert(taken.place(), (seq, taken));
            }
            Told::Kept(kept) => {
                let rows = self.kept.entry(kept.source.id.clone()).or_default();
                rows.push((seq, kept));
            }
            Told::Claim(claim) => {
                let line = claim.evidence.first().map(|quote| quote.line.id.as_str());
                if let Some(kept) = line.and_then(|line| self.original(line)) {
                    let root = kept.root.id.clone();
                    let said = self.said.entry(root).or_default();
                    said.entry(claim.text.clone()).or_default().push(seq);
                }
                if let Some(from) = claim.held.from {
                    self.seen.insert(seq, (space_of(&key), from));
                }
                self.written.entry(key).or_default().push((seq, claim));
            }
            Told::Verdict(verdict) => {
                if let Some(earlier) = number(&verdict.earlier.id) {
                    let verdicts = self.replaced.entry(earlier).or_default();
                    verdicts.insert(seq, verdict);
                }
            }
        }
    }

    fn original(&self, line: &str) -> Option<&Kept> {
        self.kept.get(line)?.last().map(|(_, kept)| kept)
    }

    fn originals(&self) -> impl Iterator<Item = &Kept> {
        self.kept
            .values()
            .flat_map(|rows| rows.last())
            .map(|(_, kept)| kept)
    }

    fn said(&self, root: &str, text: &str) -> &[u64] {
        let said = self.said.get(root).and_then(|said| said.get(text));
        said.map_or(&[], Vec::as_slice)
    }

    /// The claims with these words that came from this original and still hold. There is more
    /// than one if several spaces watch it.
    fn standing(&self, root: &str, text: &str) -> impl Iterator<Item = u64> {
        let said = self.said(root, text).iter().copied();
        said.filter(|seq| !self.replaced.contains_key(seq))
    }

    /// Since when this claim holds, if another space took it from a later version than this one.
    /// The versions of one space come in their order.
    fn newer(&self, seq: u64, version: &Version) -> Option<Moment> {
        let (space, from) = self.seen.get(&seq)?;
        let later = *from > moment(version.at) && *space != space_of(&words_key(&version.source));
        later.then_some(*from)
    }

    /// The claims that are over because this version no longer has these words. If none of them
    /// stands, the last one is named again, unless a later moment is known already. Otherwise a
    /// slower space could tell of a moment in between and the words would hold again.
    fn over(&self, version: &Version, text: &str, before: u64) -> Vec<u64> {
        let said = self.said(&version.root.id, text).iter().copied();
        let said: Vec<_> = said.filter(|seq| *seq < before).collect();
        let (newer, mut old): (Vec<_>, Vec<_>) =
            (said.iter().copied()).partition(|seq| self.newer(*seq, version).is_some());
        let last = old.last().copied();
        old.retain(|seq| !self.replaced.contains_key(seq));
        if !old.is_empty() || !newer.is_empty() {
            return old;
        }
        let verdicts = said.iter().filter_map(|seq| self.replaced.get(seq));
        let mut later = verdicts
            .flat_map(BTreeMap::values)
            .filter_map(|verdict| self.seen.get(&number(&verdict.later.id)?));
        let known = later.any(|(_, since)| *since >= moment(version.at));
        last.filter(|_| !known).into_iter().collect()
    }

    /// What a faster space already saw in the place of these words. This slower one then tells
    /// history and not what holds now.
    fn overtaken(&self, version: &Version, own: u64, texts: &[&str]) -> Option<Verdict> {
        let said = texts
            .iter()
            .flat_map(|text| self.said(&version.root.id, text));
        let mut said: Vec<_> = said.copied().filter(|seq| *seq != own).collect();
        said.sort_unstable();
        let replaced = said
            .iter()
            .filter_map(|seq| self.replaced.get(seq))
            .flatten();
        let mut replaced: Vec<_> = replaced.collect();
        replaced.sort_unstable_by_key(|(seq, _)| **seq);
        let replaced = replaced.into_iter();
        let replaced = replaced
            .filter_map(|(_, verdict)| Some((number(&verdict.later.id)?, verdict.standing)));
        let same = said
            .iter()
            .map(|seq| (*seq, Standing::Replaces(Why::Changed)));
        let newer = replaced.chain(same).filter_map(|(later, standing)| {
            let since = self.newer(later, version)?;
            Some((since, later, standing))
        });
        // Of equals the last counts: the same words say more than what replaced them.
        let (since, later, standing) = newer.max_by_key(|(since, ..)| *since)?;
        Some(Verdict {
            earlier: record(own),
            later: record(later),
            standing,
            boundary: Some(since),
            learned_at: since,
        })
    }
}

/// Writes memories of originals, and lends their words to the engine as a past.
pub struct Originals {
    seat: Arc<dyn Commit>,
    /// Shared with whoever looks at it, so that a look at many memories copies none.
    states: Mutex<HashMap<Owner, Arc<State>>>,
    own: Option<Arc<dyn OwnWords>>,
}

fn escaped(id: &str) -> String {
    id.replace('%', "%25").replace('/', "%2F")
}

/// The single line of this version is the whole of chunk zero, so the same key also settles the
/// ordinary extraction of it.
fn words_key(source: &SourceRef) -> String {
    let id = escaped(&source.id);
    format!("form/external/{id}/{}/0", source.revision)
}

/// The first letters of a title. The index cuts the whole title in the same way, so a memory
/// is found by either.
fn start(title: &str, letters: usize) -> &str {
    let title = title.trim_matches(' ');
    let end = title.char_indices().nth(letters);
    title[..end.map_or(title.len(), |(at, _)| at)].trim_end_matches(' ')
}

/// The space whose version a step of [`words_key`] tells.
fn space_of(key: &str) -> String {
    key.rsplit_once("%2F")
        .map_or(key, |(space, _)| space)
        .to_owned()
}

fn links_key(source: &SourceRef) -> String {
    format!("external/1/{}", escaped(&source.id))
}

fn moment(at: At) -> Moment {
    Moment(i64::try_from(at.0).unwrap_or(i64::MAX))
}

fn body(value: &impl Serialize) -> Result<Json, Unsure> {
    let text = serde_json::to_string(value).map_err(|_| Unsure("invalid memory".into()))?;
    Ok(Json(text))
}

impl Originals {
    #[must_use]
    pub fn new(seat: Arc<dyn Commit>) -> Self {
        Self {
            seat,
            states: Mutex::default(),
            own: None,
        }
    }

    /// Asks this before it remembers the words of a file, a message or a screen.
    #[must_use]
    pub fn with_own_words(mut self, own: Arc<dyn OwnWords>) -> Self {
        self.own = Some(own);
        self
    }

    /// The version as far as it is an outside source. `None` if it is none: it is not real, a
    /// record of an engine, or the words of an agent that nobody published. What an agent did
    /// publish stays, and says whose words they are.
    async fn admitted(&self, owner: &Owner, version: &Version) -> Result<Option<Version>, Unsure> {
        let conclusion = |source: &SourceRef| number(&source.id).is_some();
        let from = &version.from;
        if !from.real || conclusion(&version.root) || conclusion(&version.source) {
            return Ok(None);
        }
        let mut version = version.clone();
        match (&from.author, from.kind) {
            (Author::Agent(name), SourceKind::Published) => {
                // The name of a memory is cut at its end, and whose words it has must stay.
                let by = format!(" (written by the agent {name})");
                let room = LONGEST_NAME.saturating_sub(by.chars().count());
                version.title = format!("{}{by}", start(&version.title, room));
            }
            (Author::Agent(_), _) => return Ok(None),
            (Author::Person, SourceKind::Published) => {}
            (Author::Person, _) => {
                let Some(own) = &self.own else {
                    return Ok(Some(version));
                };
                if version.facts.is_empty() {
                    return Ok(Some(version));
                }
                let own = own.among(owner, &version).await?;
                // What an agent wrote over is gone all the same.
                let (agents, facts) = std::mem::take(&mut version.facts)
                    .into_iter()
                    .partition::<Vec<_>, _>(|fact| own.contains(&fact.quote));
                version.facts = facts;
                let gone = agents.into_iter().filter_map(|fact| fact.replaces);
                version.ended.extend(gone);
            }
        }
        Ok(Some(version))
    }

    /// What stands now. Only what came since the last look is read.
    async fn state(&self, owner: &Owner) -> Result<Arc<State>, Unsure> {
        let states = || self.states.lock().unwrap_or_else(PoisonError::into_inner);
        let held = states().entry(owner.clone()).or_default().clone();
        let (mut receipt, mut record, mut fallen) = (held.receipt, held.record, held.fallen);
        let mut news = News::default();
        loop {
            let page = self.seat.done(NAME, owner, receipt, PAGE).await?;
            let Some((last, _)) = page.last() else { break };
            receipt = *last;
            let ours =
                |key: &String| key.starts_with("form/external/") || key.starts_with("external/");
            let keys = page.into_iter().map(|(_, key)| key.0);
            news.done.extend(keys.filter(ours));
        }
        loop {
            let page = self.seat.read(NAME, owner, record, PAGE).await?;
            let Some(last) = page.last() else { break };
            record = last.seq;
            for row in page {
                if let Some(told) = Told::read(&row)? {
                    news.told.push((row.seq, row.key.0, told));
                }
            }
        }
        // Looked at last, so that one that fell during the read counts too.
        loop {
            let page = self.seat.fallen_since(fallen, PAGE).await?;
            let Some((last, _)) = page.last() else { break };
            fallen = *last;
            let gone = page.iter().filter_map(|(_, source)| number(&source.id));
            news.gone.extend(gone);
        }
        if (receipt, record, fallen) == (held.receipt, held.record, held.fallen) {
            return Ok(held);
        }
        let mut states = states();
        let slot = states.entry(owner.clone()).or_default();
        // Nobody but this look has the state then, and nothing is copied. Somebody else who
        // looked meanwhile may have gone further, and then this look is for its caller alone.
        let mut own = held;
        let first = Arc::ptr_eq(slot, &own);
        if first {
            *slot = Arc::default();
        }
        let next = Arc::make_mut(&mut own);
        (next.receipt, next.record, next.fallen) = (receipt, record, fallen);
        next.take(news);
        if first {
            slot.clone_from(&own);
        }
        Ok(own)
    }

    /// Remembers what one version of an original says. Hand versions of one original in the
    /// order they came. Handing one in again changes nothing and finishes what was cut off.
    /// `false` if the original is withdrawn or no outside source, see [`Provenance`].
    ///
    /// # Errors
    /// The seat could not be read or written. Nothing is half told: a memory without its link
    /// stands beside the older one until the next try.
    pub async fn promote(&self, owner: &Owner, version: &Version, now: At) -> Result<bool, Unsure> {
        let (words, links) = (words_key(&version.source), links_key(&version.source));
        let mut races = 0;
        let mut admitted = None;
        loop {
            let state = self.state(owner).await?;
            if state.done.contains(&links) {
                let kept = state.original(&version.source.id).is_some();
                // All it had to say may have been an agent's.
                let silent = |version: &Version| version.facts.is_empty();
                return Ok(kept || silent(version) || admitted.as_ref().is_some_and(silent));
            }
            if admitted.is_none() {
                admitted = self.admitted(owner, version).await?;
            }
            let Some(version) = &admitted else {
                return Ok(false);
            };
            let (key, basis, proposals) = if state.done.contains(&words) {
                let (basis, proposals) = Self::link(&state, version, &words, now)?;
                (links.clone(), basis, proposals)
            } else {
                let (basis, proposals) = Self::words(&state, version, now)?;
                (words.clone(), basis, proposals)
            };
            let step = Step {
                engine: NAME.into(),
                owner: owner.clone(),
                key: StepKey(key),
                basis,
                seen: None,
            };
            let refused = match self.seat.claim(step, now, 30_000, u8::MAX).await? {
                Claimed::Yours(claim) => match self.seat.commit(claim, proposals).await? {
                    Committed::Written(_) | Committed::Already(_) => None,
                    Committed::Refused(why) => Some(why),
                },
                Claimed::Already => None,
                Claimed::No(why) => Some(why),
                Claimed::Held(_) => return Err(Unsure("another process writes this".into())),
                Claimed::GiveUp(claim) => {
                    self.seat.release(claim).await?;
                    return Err(Unsure("this memory could not be written".into()));
                }
            };
            match refused {
                None => races = 0,
                Some(Refusal::Withdrawn) => {
                    let own = [version.root.clone(), version.source.clone()];
                    if !self.seat.fallen(&own).await?.is_empty() {
                        return Ok(false);
                    }
                    // An earlier claim fell. The next look no longer has it.
                    races += 1;
                }
                Some(why) => return Err(Unsure(format!("refused: {why:?}"))),
            }
            if races > RACES {
                return Err(Unsure("the memory kept changing".into()));
            }
        }
    }

    /// The quotes and what ended, as claims.
    fn words(
        state: &State,
        version: &Version,
        now: At,
    ) -> Result<(Vec<SourceRef>, Vec<Proposal>), Unsure> {
        // An original that never changes has one source for both.
        let mut own = vec![version.root.clone(), version.source.clone()];
        own.dedup();
        let title = start(&version.title, LONGEST_NAME);
        let mut basis = own.clone();
        let mut proposals = vec![];
        let claim = |text: String, evidence, derived_from| Claim {
            // The source says so. Whether it is true is for whoever reads it.
            kind: Kind::Hearsay,
            confidence: None,
            other: false,
            visibility: Default::default(),
            layer: Default::default(),
            revision_state: None,
            holder: version.address.clone(),
            origin: Some(version.address.clone()),
            text,
            relation: None,
            about: vec![title.to_owned()],
            held: Span {
                from: Some(moment(version.at)),
                to: None,
            },
            said_at: Some(moment(version.at)),
            utc_offset_min: None,
            held_utc_offset_min: None,
            learned_at: moment(now),
            fiction: false,
            evidence,
            derived_from,
            replaces: None,
        };
        let propose = |claim: &Claim| {
            // The original itself as well, so that forgetting it reaches the versions of every
            // space at once.
            let mut made_from = claim.rests_on();
            if !made_from.contains(&version.root) {
                made_from.push(version.root.clone());
            }
            Ok::<_, Unsure>(Proposal {
                kind: kind::CLAIM.into(),
                at: now,
                made_from,
                body: body(claim)?,
            })
        };
        let mut words = String::new();
        let mut claims = vec![];
        for fact in &version.facts {
            if fact.quote.trim().is_empty() {
                continue;
            }
            if !words.is_empty() {
                words.push('\n');
            }
            let start = words.len();
            words.push_str(&fact.quote);
            let place = |at: usize| u32::try_from(at).map_err(|_| Unsure("too long".into()));
            let quote = Quote {
                line: Ref::from(&version.source),
                start: place(start)?,
                end: place(words.len())?,
            };
            claims.push(claim(fact.quote.clone(), vec![quote], vec![]));
        }
        if !words.is_empty() {
            proposals.push(Proposal {
                kind: ORIGINAL.into(),
                at: now,
                made_from: own,
                body: body(&Kept {
                    v: 1,
                    root: Ref::from(&version.root),
                    source: Ref::from(&version.source),
                    address: version.address.clone(),
                    title: version.title.clone(),
                    at: version.at.0,
                    workspace: version.workspace.clone(),
                    words,
                })?,
            });
        }
        for quote in &version.ended {
            let old = state.over(version, quote, u64::MAX);
            let old: Vec<_> = old.into_iter().map(record).collect();
            if old.is_empty() {
                continue;
            }
            basis.extend(old.iter().map(SourceRef::from));
            let text = format!("{title} no longer says: {quote}");
            claims.push(claim(text, vec![], old));
        }
        for claim in &claims {
            proposals.push(propose(claim)?);
        }
        Ok((basis, proposals))
    }

    /// Which of the new claims takes the place of which older one, and since when.
    fn link(
        state: &State,
        version: &Version,
        words: &str,
        now: At,
    ) -> Result<(Vec<SourceRef>, Vec<Proposal>), Unsure> {
        let (mut basis, mut proposals) = (vec![], vec![]);
        for (seq, claim) in state.written.get(words).into_iter().flatten() {
            let mut tell = |verdict: Verdict| {
                basis.extend(verdict.rests_on());
                proposals.push(Proposal {
                    kind: kind::VERDICT.into(),
                    at: now,
                    made_from: verdict.rests_on(),
                    body: body(&verdict)?,
                });
                Ok::<_, Unsure>(())
            };
            let mut earlier = vec![];
            if claim.derived_from.is_empty() {
                let fact = version.facts.iter().find(|fact| fact.quote == claim.text);
                let old = fact.and_then(|fact| fact.replaces.as_ref());
                let old = old.filter(|old| **old != claim.text);
                // Another space that watches the same original may have said the same.
                let texts: Vec<&str> = old.into_iter().chain([&claim.text]).map(|t| &**t).collect();
                if let Some(verdict) = state.overtaken(version, *seq, &texts) {
                    tell(Verdict {
                        learned_at: moment(now),
                        ..verdict
                    })?;
                }
                let same = state.standing(&version.root.id, &claim.text);
                let same = same.filter(|old| old < seq && state.newer(*old, version).is_none());
                let old = old.map(|old| state.over(version, old, *seq));
                let old = old.into_iter().flatten().chain(same);
                earlier.extend(old.map(|old| (record(old), Why::Changed)));
            } else {
                let old = claim.derived_from.iter().cloned();
                earlier.extend(old.map(|old| (old, Why::Ended)));
            }
            for (earlier, why) in earlier {
                tell(Verdict {
                    earlier,
                    later: record(*seq),
                    standing: Standing::Replaces(why),
                    boundary: Some(moment(version.at)),
                    learned_at: moment(now),
                })?;
            }
        }
        Ok((basis, proposals))
    }

    /// The workspace that one of its lines belongs to. `None` for a line of a conversation.
    ///
    /// # Errors
    /// The seat could not be read.
    pub async fn workspace(&self, owner: &Owner, line: &str) -> Result<Option<String>, Unsure> {
        let state = self.state(owner).await?;
        Ok(state.original(line).map(|kept| kept.workspace.clone()))
    }

    fn stretch(kept: &Kept) -> Stretch {
        let source = SourceRef::from(&kept.source);
        Stretch {
            session: kept.source.id.clone(),
            lines: vec![Line {
                source: source.clone(),
                of: None,
                at: At(kept.at),
                utc_offset_min: None,
                what: What::Said {
                    by: By::Other(kept.address.clone()),
                    text: kept.words.clone(),
                },
            }],
            source,
        }
    }
}

/// The conversations together with the quoted words of originals.
pub struct WithOriginals {
    pub talks: Arc<dyn Past>,
    pub originals: Arc<Originals>,
}

impl Past for WithOriginals {
    /// Kept originals change through the seat, which reports them itself.
    fn gone<'a>(
        &'a self,
        owner: &'a Owner,
        sources: &'a [SourceRef],
    ) -> BoxFuture<'a, Result<Vec<SourceRef>, Unsure>> {
        self.talks.gone(owner, sources)
    }

    fn ended<'a>(
        &'a self,
        owner: &'a Owner,
    ) -> BoxFuture<'a, Result<Vec<(SourceRef, At)>, Unsure>> {
        Box::pin(async move {
            let mut all = self.talks.ended(owner).await?;
            let state = self.originals.state(owner).await?;
            let kept = state.originals();
            all.extend(kept.map(|kept| (SourceRef::from(&kept.source), At(kept.at))));
            all.sort_by_key(|(_, at)| *at);
            Ok(all)
        })
    }

    fn stretch<'a>(
        &'a self,
        owner: &'a Owner,
        source: &'a SourceRef,
    ) -> BoxFuture<'a, Result<Option<Stretch>, Unsure>> {
        Box::pin(async move {
            let state = self.originals.state(owner).await?;
            match state.original(&source.id) {
                Some(kept) => Ok(Some(Originals::stretch(kept)).filter(|s| s.source == *source)),
                None => self.talks.stretch(owner, source).await,
            }
        })
    }

    fn stretches<'a>(
        &'a self,
        owner: &'a Owner,
        sources: &'a [SourceRef],
    ) -> BoxFuture<'a, Result<Vec<Stretch>, Unsure>> {
        Box::pin(async move {
            let (mut own, rest) = self.split(owner, sources).await?;
            own.extend(self.talks.stretches(owner, &rest).await?);
            Ok(own)
        })
    }

    fn grouped_stretches<'a>(
        &'a self,
        owner: &'a Owner,
        sources: &'a [SourceRef],
    ) -> BoxFuture<'a, Result<Vec<psys_outlets::past::GroupedStretch>, Unsure>> {
        Box::pin(async move {
            let (own, rest) = self.split(owner, sources).await?;
            let mut all = self.talks.grouped_stretches(owner, &rest).await?;
            let own = own
                .into_iter()
                .map(|stretch| psys_outlets::past::GroupedStretch {
                    stretch,
                    groups: vec![],
                });
            all.extend(own);
            Ok(all)
        })
    }
}

impl WithOriginals {
    /// The stretches of originals, and the sources that are conversations.
    async fn split(
        &self,
        owner: &Owner,
        sources: &[SourceRef],
    ) -> Result<(Vec<Stretch>, Vec<SourceRef>), Unsure> {
        let state = self.originals.state(owner).await?;
        let (mut own, mut rest) = (vec![], vec![]);
        for source in sources {
            match state.original(&source.id) {
                Some(kept) => own.extend(
                    Some(Originals::stretch(kept)).filter(|stretch| stretch.source == *source),
                ),
                None => rest.push(source.clone()),
            }
        }
        Ok((own, rest))
    }
}

#[cfg(test)]
mod tests;
