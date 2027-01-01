// SPDX-License-Identifier: AGPL-3.0-only
//! Memories whose source lies outside of every conversation, such as a file or a page. The core
//! hands in words that code found in the original. They are kept as what that source says, never
//! as what the person said, and each rests on the original itself and on nobody's summary.
//!
//! When an original changes, the earlier words stay with the time they held. When it is
//! withdrawn, everything here that came from it falls in the same way as for a spoken line.
use super::{
    claim::{Claim, Kind, Moment, Quote, Ref, Span, Standing, Verdict, Why},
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

/// The record of the quoted words, so that each claim has its line to point at.
const ORIGINAL: &str = "mind_original";
// A file seat reads its whole file for every page.
const PAGE: usize = 4096;
/// Another writer of the same step moved first. Its result counts as much.
const RACES: usize = 3;

/// One version of an original with what is worth remembering of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Version {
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

#[derive(Clone)]
struct Said {
    seq: u64,
    root: String,
    text: String,
}

#[derive(Clone, Default)]
struct State {
    record: u64,
    receipt: u64,
    fallen: u64,
    done: HashSet<String>,
    kept: BTreeMap<String, Kept>,
    /// In the order they were written.
    said: Vec<Said>,
    /// The records of each step that holds claims.
    written: HashMap<String, Vec<(u64, Claim)>>,
    /// The claims whose place was taken, by the verdict that says so.
    replaced: BTreeMap<u64, (u64, Verdict)>,
    records: HashSet<u64>,
    /// Which space wrote each claim, and since when it holds.
    seen: HashMap<u64, (String, Moment)>,
}

impl State {
    fn add(&mut self, row: Record) -> Result<(), Unsure> {
        self.record = row.seq;
        let broken = |_| Unsure(format!("record {}: unreadable", row.seq));
        if row.proposal.kind == ORIGINAL {
            let kept: Kept = serde_json::from_str(&row.proposal.body.0).map_err(broken)?;
            self.records.insert(row.seq);
            self.kept.insert(kept.source.id.clone(), kept);
        } else if row.proposal.kind == kind::CLAIM && row.key.0.starts_with("form/external/") {
            let claim: Claim = serde_json::from_str(&row.proposal.body.0).map_err(broken)?;
            self.records.insert(row.seq);
            let own = claim
                .evidence
                .first()
                .and_then(|q| self.kept.get(&q.line.id));
            if let Some(kept) = own {
                self.said.push(Said {
                    seq: row.seq,
                    root: kept.root.id.clone(),
                    text: claim.text.clone(),
                });
            }
            if let Some(from) = claim.held.from {
                self.seen.insert(row.seq, (space_of(&row.key.0), from));
            }
            let written = self.written.entry(row.key.0).or_default();
            written.push((row.seq, claim));
        } else if row.proposal.kind == kind::VERDICT && row.key.0.starts_with("external/") {
            let verdict: Verdict = serde_json::from_str(&row.proposal.body.0).map_err(broken)?;
            let earlier = verdict.earlier.id.strip_prefix("record:");
            if let Some(earlier) = earlier.and_then(|seq| seq.parse().ok()) {
                self.records.insert(row.seq);
                self.replaced.insert(row.seq, (earlier, verdict));
            }
        }
        Ok(())
    }

    /// The claims with these words that came from this original and still hold. There is more
    /// than one if several spaces watch it.
    fn standing<'a>(&'a self, root: &'a str, text: &'a str) -> impl Iterator<Item = u64> + 'a {
        let said = self.said.iter();
        let same = said.filter(move |said| said.root == root && said.text == text);
        let holds = |seq: &u64| !self.replaced.values().any(|(gone, _)| gone == seq);
        same.map(|said| said.seq).filter(holds)
    }

    /// Since when this claim holds, if another space took it from a later version than this one.
    /// The versions of one space come in their order.
    fn newer(&self, seq: u64, version: &Version) -> Option<Moment> {
        let (space, from) = self.seen.get(&seq)?;
        let later = *from > moment(version.at) && *space != space_of(&words_key(&version.source));
        later.then_some(*from)
    }

    /// What a faster space already saw in the place of these words. This slower one then tells
    /// history and not what holds now.
    fn overtaken(&self, version: &Version, own: u64, texts: &[&str]) -> Option<Verdict> {
        let said = self.said.iter().filter(|said| {
            said.seq != own && said.root == version.root.id && texts.contains(&&*said.text)
        });
        let said: Vec<_> = said.map(|said| said.seq).collect();
        let replaced = self
            .replaced
            .values()
            .filter(|(gone, _)| said.contains(gone));
        let replaced = replaced.filter_map(|(_, verdict)| {
            let later = verdict.later.id.strip_prefix("record:")?.parse().ok()?;
            Some((later, verdict.standing))
        });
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
    states: Mutex<HashMap<Owner, State>>,
}

fn record(seq: u64) -> Ref {
    Ref {
        id: format!("record:{seq}"),
        revision: 1,
    }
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
        }
    }

    /// What stands now. Only what came since the last look is read.
    async fn state(&self, owner: &Owner) -> Result<State, Unsure> {
        let held = |states: &Mutex<HashMap<Owner, State>>| {
            let states = states.lock().unwrap_or_else(PoisonError::into_inner);
            states.get(owner).cloned().unwrap_or_default()
        };
        let mut state = held(&self.states);
        loop {
            let page = self.seat.done(NAME, owner, state.receipt, PAGE).await?;
            let Some((last, _)) = page.last() else { break };
            state.receipt = *last;
            let ours =
                |key: &String| key.starts_with("form/external/") || key.starts_with("external/");
            let keys = page.into_iter().map(|(_, key)| key.0);
            state.done.extend(keys.filter(ours));
        }
        loop {
            let page = self.seat.read(NAME, owner, state.record, PAGE).await?;
            if page.is_empty() {
                break;
            }
            for row in page {
                state.add(row)?;
            }
        }
        // Looked at last, so that one that fell during the read counts too.
        let mut gone = HashSet::new();
        loop {
            let page = self.seat.fallen_since(state.fallen, PAGE).await?;
            let Some((last, _)) = page.last() else { break };
            state.fallen = *last;
            gone.extend(page.iter().filter_map(|(_, source)| {
                let seq = source.id.strip_prefix("record:")?;
                seq.parse::<u64>().ok()
            }));
        }
        if gone.iter().any(|seq| state.records.contains(seq)) {
            state.kept.clear();
            state.said.retain(|said| !gone.contains(&said.seq));
            for written in state.written.values_mut() {
                written.retain(|(seq, _)| !gone.contains(seq));
            }
            state.replaced.retain(|seq, _| !gone.contains(seq));
            state.records.retain(|seq| !gone.contains(seq));
            // The lines are few. Read them again rather than guess which are left.
            let records = state.records.iter().copied().collect::<Vec<_>>();
            for seq in records {
                let rows = self.seat.read(NAME, owner, seq - 1, 1).await?;
                let row = rows.into_iter().find(|row| row.seq == seq);
                if let Some(row) = row.filter(|row| row.proposal.kind == ORIGINAL) {
                    let kept: Kept = serde_json::from_str(&row.proposal.body.0)
                        .map_err(|_| Unsure(format!("record {seq}: unreadable")))?;
                    state.kept.insert(kept.source.id.clone(), kept);
                }
            }
        }
        let mut states = self.states.lock().unwrap_or_else(PoisonError::into_inner);
        states.insert(owner.clone(), state.clone());
        Ok(state)
    }

    /// Remembers what one version of an original says. Hand versions of one original in the
    /// order they came. Handing one in again changes nothing and finishes what was cut off.
    /// `false` if the original is withdrawn.
    ///
    /// # Errors
    /// The seat could not be read or written. Nothing is half told: a memory without its link
    /// stands beside the older one until the next try.
    pub async fn promote(&self, owner: &Owner, version: &Version, now: At) -> Result<bool, Unsure> {
        let (words, links) = (words_key(&version.source), links_key(&version.source));
        let mut races = 0;
        loop {
            let state = self.state(owner).await?;
            if state.done.contains(&links) {
                return Ok(state.kept.contains_key(&version.source.id) || version.facts.is_empty());
            }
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
        let mut basis = vec![version.root.clone(), version.source.clone()];
        let mut proposals = vec![];
        let claim = |text: String, evidence, derived_from| Claim {
            // The source says so. Whether it is true is for whoever reads it.
            kind: Kind::Hearsay,
            confidence: None,
            visibility: Default::default(),
            layer: Default::default(),
            revision_state: None,
            holder: version.address.clone(),
            origin: Some(version.address.clone()),
            text,
            relation: None,
            about: vec![version.title.clone()],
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
            made_from.push(version.root.clone());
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
                made_from: vec![version.root.clone(), version.source.clone()],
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
            let old: Vec<_> = (state.standing(&version.root.id, quote))
                .filter(|old| state.newer(*old, version).is_none())
                .map(record)
                .collect();
            if old.is_empty() {
                continue;
            }
            basis.extend(old.iter().map(SourceRef::from));
            let text = format!("{} no longer says: {quote}", version.title);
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
                let old = texts.into_iter();
                let old = old.flat_map(|text| state.standing(&version.root.id, text));
                let old = old.filter(|old| old < seq && state.newer(*old, version).is_none());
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
        Ok(state.kept.get(line).map(|kept| kept.workspace.clone()))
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
    fn ended<'a>(
        &'a self,
        owner: &'a Owner,
    ) -> BoxFuture<'a, Result<Vec<(SourceRef, At)>, Unsure>> {
        Box::pin(async move {
            let mut all = self.talks.ended(owner).await?;
            let state = self.originals.state(owner).await?;
            let kept = state.kept.values();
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
            match state.kept.get(&source.id) {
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
            match state.kept.get(&source.id) {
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
