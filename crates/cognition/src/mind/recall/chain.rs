// SPDX-License-Identifier: AGPL-3.0-only
//! Walk from a name in the question to the answer, one stated relation at a
//! time. "The capital of the country the sport of Ana's club comes from" needs
//! three facts, and only the first of them shares a name with the question.
//! Each step looks for one entity together with the relations that are still
//! open, so a name mentioned everywhere can be followed too. No model is asked.
use super::{
    Query,
    hints::{self, Tense, tense},
    limits, rank, sequence, wording,
};
use crate::mind::{
    claim::{Moment, Ref, Standing, Why},
    ports::{Hit, Item, Kept, View},
};
use psyche_outlets::commit::Unsure;
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet, HashSet},
    future::poll_fn,
    task::Poll,
};

/// The fact that names the question's subject and two hops beyond it.
const HOPS: usize = 3;
/// Entities looked up in one hop.
const WIDTH: usize = 4;
/// Entries read for one entity. Equal matches come oldest first, so this also
/// bounds how many values of one thing a later value can stand behind.
const LOOK: usize = 128;
/// Facts of one entity that are followed.
const FAN: usize = 6;
/// Facts whose place in the note is kept.
pub(super) const HELD: usize = 6;
/// A longer sentence is read in parts.
const SENTENCE: usize = 400;

/// One relation in the words people use for it. A relation listed here has one
/// value at a time, so a later statement about the same subject succeeds an
/// earlier one.
struct Family {
    /// "the capital OF it", "ITS capital".
    noun: &'static [&'static str],
    /// "IT was created in".
    after: &'static [&'static str],
    /// "she wrote IT".
    before: &'static [&'static str],
    /// Whether a new value always ends the one before it. A book can have two
    /// authors and a person two citizenships, so there an earlier statement
    /// is only older.
    single: bool,
}

const FAMILIES: &[Family] = &[
    Family {
        noun: &["capital"],
        after: &[],
        before: &[],
        single: true,
    },
    Family {
        noun: &["citizenship", "nationality"],
        after: &["citizen"],
        before: &[],
        single: false,
    },
    Family {
        noun: &["spouse", "husband", "wife"],
        after: &["married", "wed"],
        before: &["married", "wed"],
        single: true,
    },
    Family {
        noun: &["author", "writer"],
        after: &["written", "authored"],
        before: &["wrote", "authored"],
        single: false,
    },
    Family {
        noun: &["origin"],
        after: &[
            "created",
            "invented",
            "originate",
            "originated",
            "originates",
        ],
        before: &[],
        single: true,
    },
    Family {
        noun: &["birthplace"],
        after: &["born"],
        before: &[],
        single: true,
    },
    Family {
        noun: &["headquarters"],
        after: &["headquartered"],
        before: &[],
        single: true,
    },
];

/// What kind of thing is asked for. It fits facts about anything.
const KINDS: &[&str] = &[
    "city", "country", "kind", "nation", "person", "place", "state", "thing", "town", "type",
];
/// Links that say nothing about what they link.
const LINKS: &[&str] = &["affiliated", "associated", "called", "known", "named"];
/// Relations that happened once. "Where did it originate?" asks for the fact
/// as it stands, not for how things were at the time.
const EVENTS: &[&str] = &[
    "authored",
    "born",
    "created",
    "invented",
    "originate",
    "originated",
    "written",
    "wrote",
];
/// With one of these a sentence is about another time than its own.
const ELSEWHEN: &[&str] = &[
    "become",
    "becomes",
    "could",
    "former",
    "formerly",
    "had",
    "may",
    "might",
    "once",
    "previously",
    "until",
    "used",
    "was",
    "were",
    "will",
    "would",
];
/// A sentence with one of these does not state that something holds.
const UNSURE: &[&str] = &[
    "cannot", "if", "longer", "maybe", "never", "no", "not", "perhaps", "whether",
];

impl Family {
    fn words(&self) -> impl Iterator<Item = &'static str> {
        [self.noun, self.after, self.before]
            .into_iter()
            .flatten()
            .copied()
    }

    fn event(&self) -> bool {
        self.words().any(|word| EVENTS.contains(&word))
    }
}

/// A relation the question asks about.
struct Open {
    forms: BTreeSet<String>,
    family: Option<&'static Family>,
}

/// Every relation in the question, each family once.
fn relations(question: &str) -> Vec<Open> {
    let mut found = Vec::<Open>::new();
    for mut forms in wording::subjects(question) {
        if KINDS.iter().any(|kind| forms.contains(*kind)) {
            continue;
        }
        let family = FAMILIES
            .iter()
            .find(|family| family.words().any(|word| forms.contains(word)));
        if let Some(family) = family {
            if found
                .iter()
                .any(|open| open.family.is_some_and(|f| std::ptr::eq(f, family)))
            {
                continue;
            }
            forms.extend(family.words().map(str::to_owned));
        }
        found.push(Open { forms, family });
    }
    found
}

struct Word {
    lower: String,
    cased: bool,
    /// Nothing but a space or hyphen stands before it.
    joined: bool,
    /// Followed by "'s".
    owns: bool,
}

fn read(text: &str) -> Vec<Word> {
    let mut words = Vec::<Word>::new();
    let mut end = 0;
    let mut rest = text;
    while let Some(at) = rest.find(char::is_alphanumeric) {
        let start = text.len() - rest.len() + at;
        let size = text[start..]
            .find(|c: char| !c.is_alphanumeric())
            .unwrap_or(text.len() - start);
        let (gap, word) = (&text[end..start], &text[start..start + size]);
        end = start + size;
        rest = &text[end..];
        if matches!(gap, "'" | "\u{2019}")
            && word.eq_ignore_ascii_case("s")
            && let Some(last) = words.last_mut()
        {
            last.owns = true;
            continue;
        }
        // "Isn't" and "can't" deny as plainly as "not".
        let denies = matches!(gap, "'" | "\u{2019}")
            && word.eq_ignore_ascii_case("t")
            && words.last().is_some_and(|last| last.lower.ends_with('n'));
        words.push(Word {
            lower: if denies {
                "not".to_owned()
            } else {
                word.to_lowercase()
            },
            cased: !denies && word.starts_with(char::is_uppercase),
            joined: !words.is_empty()
                && gap
                    .chars()
                    .all(|c| c.is_whitespace() || matches!(c, '-' | '\'' | '\u{2019}')),
            owns: false,
        });
    }
    words
}

fn family_word(word: &str) -> bool {
    FAMILIES.iter().any(|f| f.words().any(|w| w == word))
}

/// Capitalised runs such as "Bank of Ireland", as word ranges.
fn names(words: &[Word]) -> Vec<(usize, usize)> {
    const INNER: &[&str] = &["de", "der", "du", "la", "of", "van", "von"];
    let mut found = Vec::new();
    let mut at = 0;
    while at < words.len() {
        if !words[at].cased {
            at += 1;
            continue;
        }
        let mut end = at + 1;
        while let Some(next) = words.get(end) {
            let inner = INNER.contains(&next.lower.as_str())
                && words
                    .get(end + 1)
                    .is_some_and(|w| w.cased && w.joined && next.joined);
            let number = next.lower.starts_with(char::is_numeric);
            if words[end - 1].owns || !next.joined || !(next.cased || inner || number) {
                break;
            }
            end += 1 + usize::from(inner);
        }
        // "The" or "What" opens a sentence, not a name.
        let mut start = at;
        while start < end {
            let word = &words[start].lower;
            let mut initial = word.chars();
            let title = initial
                .next()
                .map(|c| c.to_uppercase().chain(initial).collect::<String>());
            // So does "Capital" in "The Capital of Italy", but not in a bank's name.
            let relation = family_word(word)
                && (start == 0 || !words.get(start + 1).is_some_and(|next| next.cased));
            if words[start].cased
                && title.is_some_and(|t| !hints::cased_names(&t).is_empty())
                && !relation
            {
                break;
            }
            start += 1;
        }
        if start < end {
            found.push((start, end));
        }
        at = end;
    }
    found
}

fn phrase(words: &[Word], (start, end): (usize, usize)) -> Vec<String> {
    words[start..end].iter().map(|w| w.lower.clone()).collect()
}

fn places(words: &[Word], entity: &[String]) -> Vec<(usize, usize)> {
    if entity.is_empty() {
        return vec![];
    }
    words
        .windows(entity.len())
        .enumerate()
        .filter(|(_, window)| window.iter().map(|w| &w.lower).eq(entity))
        .map(|(at, _)| (at, at + entity.len()))
        .collect()
}

/// The question may continue a name in lower case, as in "Tunisia national
/// football team". Those words are the subject here, not open relations.
fn widen(question: &[Word], words: &[Word], entity: &[String], at: (usize, usize)) -> Span {
    let mut best = at;
    for (first, last) in places(question, entity) {
        let (mut start, mut end) = at;
        let (mut left, mut right) = (first, last);
        while left > 1
            && start > 0
            && question[left - 1].cased
            && question[left - 1].lower == words[start - 1].lower
        {
            (left, start) = (left - 1, start - 1);
        }
        while let (Some(asked), Some(said)) = (question.get(right), words.get(end)) {
            let plain = !wording::grammar(&asked.lower) && !family_word(&asked.lower);
            if asked.lower != said.lower
                || !asked.joined
                || question[right - 1].owns
                || !(asked.cased || plain)
            {
                break;
            }
            (right, end) = (right + 1, end + 1);
        }
        if end - start > best.1 - best.0 {
            best = (start, end);
        }
    }
    best
}

type Span = (usize, usize);

/// Whether `entity` is what the family's relation belongs to in this sentence.
/// "Rome is the capital of Italy" gives Italy one capital. It does not say
/// that Rome could not be the capital of something else.
fn subject(family: &Family, words: &[Word], (start, end): Span) -> bool {
    let filler = |range: &[Word]| {
        range
            .iter()
            .all(|w| wording::grammar(&w.lower) || KINDS.contains(&w.lower.as_str()))
    };
    words.iter().enumerate().any(|(at, word)| {
        let is = |list: &[&str]| list.contains(&word.lower.as_str());
        if at < start {
            let gap = &words[at + 1..start];
            is(family.noun) && gap.iter().any(|w| w.lower == "of") && filler(gap)
                || is(family.before) && filler(gap)
        } else if at >= end {
            let gap = &words[end..at];
            is(family.noun) && words[end - 1].owns && filler(gap) || is(family.after) && filler(gap)
        } else {
            false
        }
    })
}

/// Order in which statements were made. Later is greater.
type When = (Moment, u64, u32);

#[derive(Clone)]
struct Fact {
    item: Item,
    /// The sentence that states it, as it stands in the entry.
    text: String,
    when: When,
    /// Relations of the question that it answers.
    met: BTreeSet<usize>,
    /// Relations that turned out to be part of the subject's name.
    part: BTreeSet<usize>,
    /// The other things it mentions.
    next: Vec<Vec<String>>,
    /// Another statement gives another value for the same thing.
    contested: bool,
    speaker: String,
    session: Option<String>,
    /// What the sentence says beyond its subject, relation and value. `None`
    /// if it names several values or speaks of another time.
    limits: Option<BTreeSet<String>>,
}

impl Fact {
    /// Whether this value took the place of `old`: one speaker, the same
    /// scope, one value each, and an order that is certain.
    fn succeeds(&self, old: &Self) -> bool {
        self.speaker == old.speaker
            && self.limits.is_some()
            && self.limits == old.limits
            && (self.when.0 > old.when.0
                || self.when > old.when && self.session.is_some() && self.session == old.session)
    }
}

struct Reader<'a> {
    question: Vec<Word>,
    open: Vec<Open>,
    /// Owner and agent. Everything is about them.
    parties: HashSet<String>,
    tense: Tense,
    query: &'a Query<'a>,
}

/// One entry with its place in time.
struct Entry {
    item: Item,
    text: String,
    when: When,
    speaker: String,
    session: Option<String>,
}

impl Reader<'_> {
    /// Read the facts about one entity out of the entries that mention it.
    fn facts(
        &self,
        entries: &[Entry],
        entity: &[String],
        left: &BTreeSet<usize>,
        first: bool,
        earlier: &mut Vec<Earlier>,
    ) -> Vec<Fact> {
        let mut found = BTreeMap::<Vec<String>, (Fact, Option<usize>)>::new();
        for entry in entries {
            for range in limits::pieces(&entry.text, SENTENCE) {
                let text = entry.text[range.clone()].trim();
                // Most of a long entry is about something else.
                if !text.to_lowercase().contains(entity[0].as_str()) {
                    continue;
                }
                let words = read(text);
                if text.ends_with(['?', '\u{ff1f}'])
                    || words.iter().any(|w| UNSURE.contains(&w.lower.as_str()))
                {
                    continue;
                }
                let Some(&at) = places(&words, entity).first() else {
                    continue;
                };
                let span = if first {
                    widen(&self.question, &words, entity, at)
                } else {
                    at
                };
                let Some(mut fact) = self.fact(&words, span, left) else {
                    continue;
                };
                let slot = fact.met.iter().copied().find(|&i| {
                    self.open[i]
                        .family
                        .is_some_and(|f| subject(f, &words, span))
                });
                let offset = u32::try_from(range.start).unwrap_or(u32::MAX);
                fact.speaker.clone_from(&entry.speaker);
                fact.session.clone_from(&entry.session);
                fact.limits =
                    slot.and_then(|i| limits_of(self.open[i].family?, &words, span, &fact.next));
                fact.item = entry.item.clone();
                fact.text = text.to_owned();
                fact.when = (
                    entry.when.0,
                    entry.when.1,
                    entry.when.2.saturating_add(offset),
                );
                // A statement and the words it was drawn from are one fact.
                let key = words.into_iter().map(|w| w.lower).collect();
                let better = found.get(&key).is_none_or(|(old, _)| {
                    let rank = |f: &Fact| (f.when.0, f.when.1, matches!(f.item, Item::Claim(_)));
                    rank(&fact) > rank(old)
                });
                if better {
                    found.insert(key, (fact, slot));
                }
            }
        }
        let mut found: Vec<_> = found.into_values().collect();
        found.sort_by(|(a, _), (b, _)| {
            (Reverse(a.met.len()), Reverse(a.when), &a.item).cmp(&(
                Reverse(b.met.len()),
                Reverse(b.when),
                &b.item,
            ))
        });
        let mut latest = BTreeMap::<usize, Fact>::new();
        for (fact, slot) in &found {
            if let Some(slot) = slot {
                latest
                    .entry(*slot)
                    .and_modify(|old| {
                        if fact.when > old.when {
                            old.clone_from(fact);
                        }
                    })
                    .or_insert_with(|| fact.clone());
            }
        }
        let mut other = BTreeSet::new();
        found.retain(|(fact, slot)| {
            let Some(slot) = slot else { return true };
            let last = &latest[slot];
            let same = last.next == fact.next;
            if !same {
                other.insert(*slot);
                if last.succeeds(fact) {
                    earlier.push(Earlier {
                        item: fact.item.clone(),
                        text: fact.text.clone(),
                        speaker: fact.speaker.clone(),
                        at: fact.when.0,
                        by: last.item.clone(),
                    });
                }
            }
            // Only the present has a single value. A question about then
            // may mean any of them, the latest first.
            same || self.tense != Tense::Present
        });
        for (fact, slot) in &mut found {
            fact.contested = slot.is_some_and(|slot| other.contains(&slot));
        }
        found.truncate(FAN);
        found.into_iter().map(|(fact, _)| fact).collect()
    }

    fn fact(&self, words: &[Word], (start, end): Span, left: &BTreeSet<usize>) -> Option<Fact> {
        let inside = |at: usize| (start..end).contains(&at);
        let named = names(words);
        let matches = |i: usize, at: usize| {
            // A capital letter alone does not make a word part of a name.
            self.open[i].forms.contains(&words[at].lower)
                && (at == 0 || !named.iter().any(|&(a, b)| (a..b).contains(&at)))
        };
        let part: BTreeSet<_> = left
            .iter()
            .copied()
            .filter(|&i| (start..end).any(|at| self.open[i].forms.contains(&words[at].lower)))
            .collect();
        let met: BTreeSet<_> = left
            .difference(&part)
            .copied()
            .filter(|&i| (0..words.len()).any(|at| !inside(at) && matches(i, at)))
            .collect();
        if met.is_empty() {
            return None;
        }
        let known = |name: &[String]| {
            name.iter().all(|w| self.parties.contains(w))
                || !places(&self.question, name).is_empty()
                    && name.iter().all(|w| {
                        self.question
                            .iter()
                            .any(|asked| &asked.lower == w && asked.cased)
                    })
        };
        let mut next: Vec<_> = named
            .iter()
            .copied()
            .filter(|&(a, b)| b <= start || a >= end)
            .map(|range| phrase(words, range))
            .filter(|name| !known(name))
            .collect();
        if next.is_empty() {
            // "Basketball" and "beekeeping" are not capitalised.
            let plain = |at: usize| {
                let word = &words[at];
                !inside(at)
                    && word.lower.chars().count() > 2
                    && !wording::grammar(&word.lower)
                    && !KINDS.contains(&word.lower.as_str())
                    && !LINKS.contains(&word.lower.as_str())
                    && !met.iter().any(|&i| matches(i, at))
            };
            let mut run = Vec::new();
            for at in 0..=words.len() {
                let more = at < words.len() && plain(at);
                if !run.is_empty() && (!more || !words[at].joined) {
                    next.push(std::mem::take(&mut run));
                }
                if more {
                    run.push(words[at].lower.clone());
                }
            }
        }
        // What a sentence is about to say tends to stand at its end.
        next.reverse();
        next.truncate(3);
        Some(Fact {
            item: Item::Claim(0),
            text: String::new(),
            when: (Moment(0), 0, 0),
            met,
            part,
            next,
            contested: false,
            speaker: String::new(),
            session: None,
            limits: None,
        })
    }

    /// Claims that the question's tense rules out, by the same rules as
    /// `Evidence::retire`. A change announced for later has not happened yet,
    /// so until then its new value is ruled out instead of the old one.
    async fn settled(&self, view: &dyn View, rows: &[Kept]) -> Result<BTreeSet<u64>, Unsure> {
        let q = self.query;
        let mut out = BTreeSet::new();
        if self.tense == Tense::History || rows.is_empty() {
            return Ok(out);
        }
        let present = self.tense == Tense::Present;
        let future = |at: Option<Moment>| at.is_some_and(|at| at > q.now);
        let ids: Vec<_> = rows.iter().map(|row| row.seq).collect();
        let changes: Vec<_> = view
            .verdicts(q.owner, &ids)
            .await?
            .into_iter()
            .filter(|(_, v)| q.scope.known_by.is_none_or(|cut| v.learned_at <= cut))
            .filter_map(|(_, v)| match v.standing {
                Standing::Replaces(why) => {
                    Some((sequence(&v.earlier)?, sequence(&v.later)?, why, v.boundary))
                }
                _ => None,
            })
            .collect();
        // The new value may not mention what was looked up, and it can hold
        // the only date.
        let missing: Vec<_> = changes
            .iter()
            .filter(|(_, new, _, boundary)| boundary.is_none() && !ids.contains(new))
            .map(|(_, new, ..)| *new)
            .collect();
        let others = if present && !missing.is_empty() {
            view.recallable_at(q.owner, &missing, q.scope.known_by)
                .await?
        } else {
            vec![]
        };
        let begins = |id: u64| {
            let row = rows.iter().chain(&others).find(|row| row.seq == id)?;
            row.claim.held.from
        };
        if present {
            let ahead = rows.iter().filter(|row| future(row.claim.held.from));
            out.extend(ahead.map(|row| row.seq));
            // Without a verdict the replacement is part of the new record.
            let inline = rows.iter().filter(|row| {
                row.replaced_by.is_some_and(|new| !future(begins(new)))
                    && !changes.iter().any(|(old, ..)| *old == row.seq)
            });
            out.extend(inline.map(|row| row.seq));
        }
        for (old, new, why, boundary) in changes {
            match why {
                Why::Corrected => {
                    out.insert(old);
                }
                Why::Changed | Why::Reread if present => {
                    let ahead = future(boundary.or_else(|| begins(new)));
                    out.insert(if ahead { new } else { old });
                }
                Why::Changed | Why::Reread | Why::Ended => {}
            }
        }
        Ok(out)
    }

    /// Load entries. Invented ones and settled predecessors lead nowhere, and
    /// neither do the originals that only they cite. A question about the past
    /// still follows what was true once, but never a corrected mistake.
    async fn load(&self, view: &dyn View, hits: Vec<Hit>) -> Result<Vec<Entry>, Unsure> {
        let q = self.query;
        let (mut ids, mut refs) = (vec![], BTreeSet::new());
        for hit in hits {
            match hit.item {
                Item::Claim(id) => ids.push(id),
                Item::Said(line) => {
                    refs.insert(line);
                }
            }
        }
        let rows = if ids.is_empty() {
            vec![]
        } else {
            view.recallable_at(q.owner, &ids, q.scope.known_by).await?
        };
        let settled = self.settled(view, &rows).await?;
        let (gone, live): (Vec<_>, Vec<_>) = rows
            .into_iter()
            .partition(|row| row.claim.fiction || settled.contains(&row.seq));
        let cited = |row: &Kept| -> Vec<Ref> {
            row.claim.evidence.iter().map(|q| q.line.clone()).collect()
        };
        let standing: BTreeSet<_> = live.iter().flat_map(cited).collect();
        for line in gone.iter().flat_map(cited) {
            if !standing.contains(&line) {
                refs.remove(&line);
            }
        }
        let wanted: Vec<_> = refs.union(&standing).cloned().collect();
        let lines = if wanted.is_empty() {
            vec![]
        } else {
            view.lines(q.owner, &wanted, 0).await?
        };
        let mut entries: Vec<_> = live
            .into_iter()
            .map(|row| {
                let claim = row.claim;
                let quote = claim.evidence.first();
                let line = quote.and_then(|q| lines.iter().find(|l| l.source == q.line));
                Entry {
                    when: (
                        claim.said_at.unwrap_or(claim.learned_at),
                        line.map_or(0, |l| l.place),
                        quote.map_or(0, |q| q.start),
                    ),
                    item: Item::Claim(row.seq),
                    text: claim.text,
                    speaker: claim.holder,
                    session: line.map(|l| l.session.clone()),
                }
            })
            .collect();
        entries.extend(
            lines
                .into_iter()
                .filter(|line| refs.contains(&line.source))
                .map(|line| Entry {
                    when: (line.at, line.place, 0),
                    item: Item::Said(line.source),
                    text: line.text,
                    speaker: line.speaker,
                    session: Some(line.session),
                }),
        );
        Ok(entries)
    }
}

/// How far one line of facts has come.
#[derive(Clone)]
struct Walk {
    entity: Vec<String>,
    left: BTreeSet<usize>,
    met: usize,
    facts: Vec<Fact>,
}

/// An entry whose place in the note is kept, with the sentence that counts.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Link {
    pub item: Item,
    pub text: String,
}

/// What the walk hands to the note.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Links {
    /// Every fact on the way, in the order it is offered space.
    pub steps: Vec<Link>,
    /// Facts that lead to an answer only together, the most recently stated
    /// line first. Empty for a question about the past.
    pub lines: Vec<Vec<Step>>,
    /// Values that a later statement replaced, for the same kind of question.
    pub earlier: Vec<Earlier>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Step {
    pub item: Item,
    pub text: String,
    pub at: Moment,
}

/// A former value of a relation that has one value at a time.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Earlier {
    pub item: Item,
    pub text: String,
    pub speaker: String,
    pub at: Moment,
    /// The statement with the value that holds now.
    pub by: Item,
}

/// The words that narrow a statement, as in "the winter capital of Peru".
fn limits_of(
    family: &Family,
    words: &[Word],
    (start, end): Span,
    next: &[Vec<String>],
) -> Option<BTreeSet<String>> {
    let [value] = next else { return None };
    if !family.single {
        return None;
    }
    let said = |list: &[&str]| words.iter().any(|w| list.contains(&w.lower.as_str()));
    // "Was" belongs to "was born in" as much as "is" does to "is the capital".
    let event = family.event() && said(EVENTS);
    let plain = |w: &&Word| {
        !wording::grammar(&w.lower)
            && !family.words().any(|word| word == w.lower)
            && !KINDS.contains(&w.lower.as_str())
            && !LINKS.contains(&w.lower.as_str())
            && !value.contains(&w.lower)
    };
    if words
        .iter()
        .any(|w| ELSEWHEN.contains(&w.lower.as_str()) && !(event && w.lower == "was"))
    {
        return None;
    }
    let around = words[..start].iter().chain(&words[end..]);
    Some(around.filter(plain).map(|w| w.lower.clone()).collect())
}

/// Whether the answer is the state that holds now. "Where did it originate?"
/// is past only because its verb is, unlike "What was its capital?".
fn current(reader: &Reader<'_>) -> bool {
    let q = reader.query;
    let has = |list: &[&str]| {
        let mut words = reader.question.iter();
        words.any(|w| list.contains(&w.lower.as_str()))
    };
    let mut families = reader.open.iter().filter_map(|o| o.family);
    let asked = match reader.tense {
        Tense::Present => true,
        Tense::Past => {
            has(EVENTS) && (!has(&["was", "were", "had"]) || families.all(Family::event))
        }
        Tense::History => false,
    };
    asked && q.scope.known_by.is_none() && q.scope.within.is_none()
}

async fn together(mut pending: Vec<rank::Search<'_>>) -> Result<Vec<Vec<Hit>>, Unsure> {
    let mut found: Vec<_> = pending.iter().map(|_| None).collect();
    poll_fn(move |cx| {
        for (search, slot) in pending.iter_mut().zip(&mut found) {
            if slot.is_none()
                && let Poll::Ready(hits) = search.as_mut().poll(cx)
            {
                *slot = Some(hits?);
            }
        }
        if found.iter().any(Option::is_none) {
            return Poll::Pending;
        }
        Poll::Ready(Ok(std::mem::take(&mut found)
            .into_iter()
            .flatten()
            .collect()))
    })
    .await
}

/// The facts that lead from a name in the question to its answer, in order.
/// Empty unless they add something that ranking alone cannot tell: a fact that
/// needs another one, or one of several values for the same thing.
pub(super) async fn walk(view: &dyn View, q: &Query<'_>) -> Result<Links, Unsure> {
    let question = read(q.question);
    let mut starts: Vec<_> = names(&question)
        .into_iter()
        .map(|range| phrase(&question, range))
        .collect();
    starts.truncate(WIDTH);
    let open = relations(q.question);
    if starts.is_empty() || open.is_empty() {
        return Ok(Links::default());
    }
    let reader = Reader {
        tense: tense(q.question, q.now, q.utc_offset_min),
        question,
        parties: [q.owner.agent(), q.owner.person()]
            .into_iter()
            .flat_map(wording::words)
            .collect(),
        query: q,
        open,
    };
    let mut visited: BTreeSet<Vec<String>> = starts.iter().cloned().collect();
    let mut frontier: Vec<_> = starts
        .into_iter()
        .map(|entity| {
            // The words of the name itself are not a relation.
            let left = (0..reader.open.len())
                .filter(|&i| !entity.iter().any(|w| reader.open[i].forms.contains(w)))
                .collect();
            Walk {
                entity,
                left,
                met: 0,
                facts: vec![],
            }
        })
        .collect();
    let mut ends = Vec::<Walk>::new();
    let mut earlier = Vec::new();
    for hop in 0..HOPS {
        let queries: Vec<_> = frontier
            .iter()
            .map(|walk| {
                let mut terms = walk.entity.join(" ");
                for word in walk.left.iter().flat_map(|&i| &reader.open[i].forms) {
                    terms.push(' ');
                    terms.push_str(word);
                }
                terms
            })
            .collect();
        let pending = queries
            .iter()
            .map(|terms| view.by_words(q.owner, terms, q.scope, LOOK))
            .collect();
        let mut reached = Vec::new();
        for (walk, hits) in frontier.iter().zip(together(pending).await?) {
            let entries = reader.load(view, hits).await?;
            for fact in reader.facts(&entries, &walk.entity, &walk.left, hop == 0, &mut earlier) {
                let mut left = walk.left.clone();
                left.retain(|i| !fact.met.contains(i) && !fact.part.contains(i));
                let mut on = Walk {
                    entity: vec![],
                    met: walk.met + fact.met.len(),
                    left,
                    facts: walk.facts.clone(),
                };
                let next = fact.next.clone();
                on.facts.push(fact);
                if !on.left.is_empty() {
                    reached.extend(next.into_iter().map(|entity| Walk {
                        entity,
                        ..on.clone()
                    }));
                }
                ends.push(on);
            }
        }
        // Stable, so better and later facts keep their lead.
        reached.sort_by_key(|walk| Reverse(walk.met));
        reached.retain(|walk| visited.insert(walk.entity.clone()));
        reached.truncate(WIDTH);
        frontier = reached;
        if frontier.is_empty() {
            break;
        }
    }
    let order = |walk: &Walk| (Reverse(walk.met), walk.facts.len());
    let Some(best) = ends.iter().map(order).min() else {
        return Ok(Links::default());
    };
    let now = current(&reader);
    let replaced = |fact: &Fact| {
        earlier
            .iter()
            .any(|old| old.item == fact.item && old.text == fact.text)
    };
    let mut lines = Vec::new();
    let mut links = Vec::<Link>::new();
    for walk in ends.iter().filter(|walk| order(walk) == best) {
        if walk.facts.len() < 2 && !walk.facts.iter().any(|fact| fact.contested) {
            continue;
        }
        let fresh: Vec<_> = walk
            .facts
            .iter()
            .map(|fact| Link {
                item: fact.item.clone(),
                text: fact.text.clone(),
            })
            .filter(|link| !links.contains(link))
            .collect();
        // Part of a line of facts explains nothing.
        if links.len() + fresh.len() <= HELD {
            links.extend(fresh);
            if now && walk.facts.len() > 1 && !walk.facts.iter().any(replaced) {
                let steps = walk.facts.iter().map(|fact| Step {
                    item: fact.item.clone(),
                    text: fact.text.clone(),
                    at: fact.when.0,
                });
                let steps: Vec<_> = steps.collect();
                if !lines.contains(&steps) {
                    lines.push(steps);
                }
            }
        }
    }
    if !now {
        earlier.clear();
    }
    Ok(Links {
        steps: links,
        lines,
        earlier,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(text: &str) -> Vec<String> {
        let words = read(text);
        names(&words)
            .into_iter()
            .map(|range| phrase(&words, range).join(" "))
            .collect()
    }

    #[test]
    fn names_are_runs_without_the_word_that_opens_the_sentence() {
        assert_eq!(
            named("The Bank of Ireland hired Amala Paul, Ken's cousin."),
            ["bank of ireland", "amala paul", "ken"]
        );
        assert_eq!(named("What is the capital of Italy?"), ["italy"]);
        assert!(named("where is it?").is_empty());
        assert_eq!(named("The Capital of Italy is Rome."), ["italy", "rome"]);
        assert_eq!(named("Ana banks with Capital One."), ["ana", "capital one"]);
    }

    #[test]
    fn a_relation_has_one_value_only_from_its_subjects_side() {
        let holds = |family: usize, text: &str, entity: &str| {
            let words = read(text);
            let entity: Vec<_> = entity.split(' ').map(str::to_owned).collect();
            subject(&FAMILIES[family], &words, places(&words, &entity)[0])
        };
        for text in [
            "Rome is the capital of Italy.",
            "The capital city of Italy is Rome.",
            "Italy's capital is Rome.",
        ] {
            assert!(holds(0, text, "italy"), "{text}");
            assert!(!holds(0, text, "rome"), "{text}");
        }
        assert!(holds(3, "Ada Bell wrote Low Tide.", "low tide"));
        assert!(!holds(3, "Ada Bell wrote Low Tide.", "ada bell"));
        assert!(!holds(2, "Ada said that Ben is married to Cy.", "ada"));
    }

    #[test]
    fn a_question_names_each_relation_once_and_no_kind_of_thing() {
        let open = relations("In which country was the wife or spouse of Ben born?");
        let families: Vec<_> = open.iter().filter(|o| o.family.is_some()).collect();
        assert_eq!(families.len(), 2);
        assert!(!open.iter().any(|o| o.forms.contains("country")));
    }
}
