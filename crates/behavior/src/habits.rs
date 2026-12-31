// SPDX-License-Identifier: AGPL-3.0-only
//! Corrections of one agent, evaluated afresh before every message. The person
//! classifies and decides. No model text reaches these records.
//!
//! A first correction holds in its own case. Repeated in enough separate cases
//! it is proposed as a rule, and only the person approves it. One the person
//! says lasts, as in "From now on", holds in every case of its scope until they
//! change or withdraw it. A request for one time only is never kept.
use crate::{
    adaptation::{
        Case, Core, Correction, Kind, Origin, Rule, Scope, Status, Verdict, mistaken, restated,
    },
    host::{Conversation, Host, Judges, Said, Store},
    judge::CANDIDATE_LIMIT,
    log::{ATTEMPTS, BUSY, Log, Row, record},
    speech, wording,
};
use psys_outlets::{
    BoxFuture,
    outlets::{Cx, Heard, HeardIn, Plug, PlugError},
};
use psys_types::{Cancel, Note, Seen, SessionKey, SourceRef};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
};

const CORRECTION: &str = "pieria_correction";
const RULE: &str = "pieria_rule";
const CASE: &str = "pieria_case";
const ADVICE: &str = "pieria_advice";
/// A switch to a kind of work that the person said was wrong.
const SWITCH: &str = "pieria_switch";
/// Marks a message whose correction the person withdrew.
const DROPPED: &str = "pieria_dropped";
/// Names the notes about corrections.
pub const NOTE: &str = "pieria.corrections";
const APPLIES: &str = "A correction from the person. Follow it in this and every later answer until they change it. A later correction wins";
const HINT: &str = "Learned from the person's recent corrections. Use it only if it fits this message. Their own words win";
const NOTE_CHARS: usize = 8_000;
/// A learner reads this many of the latest corrections.
const LESSONS: usize = 8;
/// All hints for one message.
const HINTS: usize = 2;
const HINT_CHARS: usize = 400;
/// How much of a message a note about a switch quotes.
const EXCERPT: usize = 120;
/// How much the judge reads from each end of a long message.
const PASSAGE: usize = 1_000;
const ONCE: &str = "This asks for one time only, so it was not kept as a correction.";

/// What the person decided about a rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Approve,
    /// Hold a rule that conflicts with another until the person resolves it.
    Suspend,
    Resume,
    Withdraw,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    CaseOnly,
    /// The person said that it lasts. It holds in every case of its scope.
    Lasting,
    Proposed,
    Approved,
    Conflict,
}

/// One rule as the person sees it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuleView {
    pub rule: String,
    pub task: String,
    pub recipient: String,
    pub kind: Kind,
    pub change: String,
    /// Separate cases with an original correction that still stands.
    pub cases: u64,
    pub state: State,
    /// Whether it applies to the current case.
    pub applies: bool,
    /// What a judge made of a proposed rule. It approves nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub advice: Option<Verdict>,
}

/// The current case and every rule that stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listing {
    pub task: String,
    pub case: String,
    pub recipient: String,
    pub rules: Vec<RuleView>,
}

/// One recent correction, as a [`Learner`] reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lesson {
    pub change: String,
    pub kind: Kind,
    pub task: String,
    /// Whether it was made in the case that is open now.
    pub here: bool,
    pub lasting: bool,
    pub source: SourceRef,
}

/// What a learner suggests for the next message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hint {
    pub text: String,
    /// The lessons it was made from. Forgetting one takes the hint along. A
    /// hint without a source, or with a foreign one, is dropped.
    pub from: Vec<SourceRef>,
}

/// Generalizes recent corrections after a turn, for example how the person
/// sorts requests or when they move on to something else. It runs in the
/// background and only prepares hints for the next message. No turn ever waits
/// for one, and a hint is neither an approval nor part of the fixed
/// instructions.
pub trait Learner: Send + Sync {
    /// A short stable name for diagnostics.
    fn name(&self) -> &str;

    /// `lessons` are the latest direct corrections for the open case's task
    /// and recipient, newest first.
    fn learn<'a>(
        &'a self,
        lessons: &'a [Lesson],
        judges: &'a dyn Judges,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<Hint>, String>>;
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Place {
    task: String,
    case: String,
    recipient: String,
}

#[derive(Serialize, Deserialize)]
struct SavedCase {
    session: String,
    /// The last message before the person chose this case. What the agent made
    /// of an earlier one belongs to another case.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    since: Option<String>,
    #[serde(flatten)]
    place: Place,
}

#[derive(Clone, Serialize, Deserialize)]
struct SavedCorrection {
    /// Names the rule without copying its text into any decision.
    rule: String,
    #[serde(flatten)]
    place: Place,
    kind: Kind,
    origin: Origin,
    change: String,
    /// Taken from the conversation without a command.
    #[serde(default)]
    heard: bool,
    /// A command that classified a correction the person said would last.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    lasting: bool,
}

impl SavedCorrection {
    /// Only a lasting request is ever heard without a command.
    fn lasts(&self) -> bool {
        self.heard || self.lasting
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Standing {
    Noted,
    Approved,
    Conflict,
    Withdrawn,
}

#[derive(Serialize, Deserialize)]
struct SavedRule {
    rule: String,
    recipient: String,
    standing: Standing,
}

/// A judge's view of one proposed rule. It decides nothing.
#[derive(Serialize, Deserialize)]
struct SavedAdvice {
    rule: String,
    /// Names what it was asked about. See [`Book::basis`].
    basis: String,
    advice: Verdict,
}

/// What the agent took for the wrong kind of work, in the person's words.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct SavedSwitch {
    #[serde(flatten)]
    place: Place,
    to: String,
    before: String,
    after: String,
}

/// The current decision per rule and recipient, with its row.
type Decided = BTreeMap<(String, String), (u64, Standing)>;

#[derive(Default)]
struct Book {
    latest: u64,
    case: Option<(u64, Place)>,
    /// See [`SavedCase::since`].
    since: Option<String>,
    corrections: Vec<(u64, SavedCorrection, SourceRef)>,
    /// The current decision per rule and recipient. Notes cite its row.
    standing: Decided,
    advice: BTreeMap<String, (u64, SavedAdvice)>,
    /// Each with the two messages it came from.
    switches: Vec<(u64, SavedSwitch, Vec<SourceRef>)>,
    /// Rows that an interrupted change has yet to erase.
    stale: Vec<u64>,
}

fn case_of<'a>(key: &'a SessionKey, place: &'a Place) -> Case<'a> {
    Case {
        scope: Scope {
            owner: &key.owner,
            recipient: &place.recipient,
            task_class: &place.task,
        },
        id: &place.case,
    }
}

/// The start of the person's own words on one line.
fn excerpt(words: &str) -> String {
    let own = words
        .lines()
        .filter(|line| !line.trim_start().starts_with('>'));
    let own: Vec<_> = own.flat_map(str::split_whitespace).collect();
    let own = own.join(" ");
    match own.char_indices().nth(EXCERPT) {
        Some((end, _)) => format!("{}…", &own[..end]),
        None => own,
    }
}

/// The whole message for the judge. Of a long one, usually pasted, the two
/// ends say what the person wants.
fn passage(words: &str) -> String {
    let chars: Vec<_> = words.chars().collect();
    if chars.len() <= 2 * PASSAGE {
        return words.into();
    }
    let head: String = chars[..PASSAGE].iter().collect();
    let tail: String = chars[chars.len() - PASSAGE..].iter().collect();
    format!("{head} … {tail}")
}

/// The person's own words, or only lines they quoted?
fn only_quoted(message: &str, change: &str) -> bool {
    let change = change.to_lowercase();
    let mut found = message
        .lines()
        .filter(|line| line.to_lowercase().contains(&change))
        .peekable();
    found.peek().is_some() && found.all(|line| line.trim_start().starts_with('>'))
}

/// The corrections of one conversation, kept in the core's seat.
pub struct Habits {
    log: Log,
    talk: Arc<dyn Conversation>,
    key: SessionKey,
    repetitions: usize,
    judges: Arc<dyn Judges>,
    learners: Vec<Box<dyn Learner>>,
    /// What the learners prepared for the next message, and for which place.
    hints: Mutex<Option<(Place, Vec<Hint>)>>,
    review: Review,
    /// Pairs a judge has compared in this process. A switch is its message
    /// and its kind.
    compared: Mutex<BTreeSet<(String, String)>>,
    /// Whether this conversation began as a copy of another.
    forked: AtomicBool,
    /// Messages whose requests are kept for good here, as of the last read.
    kept: Mutex<BTreeSet<String>>,
}

/// One review at a time, so that none pays for the same question twice. A
/// request during a review repeats it afterwards.
#[derive(Default)]
struct Review {
    busy: AtomicBool,
    again: AtomicBool,
}

/// Frees the review even if its task is dropped halfway.
struct Reviewing<'a>(&'a Review);

impl Drop for Reviewing<'_> {
    fn drop(&mut self) {
        self.0.busy.store(false, Ordering::SeqCst);
    }
}

fn lock<T>(value: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Habits {
    /// `repetitions` is how many separate cases make a correction a proposal.
    /// The host chooses it, and fewer than two never do.
    pub fn new(
        store: Store,
        host: Arc<dyn Host>,
        talk: Arc<dyn Conversation>,
        judges: Arc<dyn Judges>,
        key: SessionKey,
        repetitions: usize,
    ) -> Self {
        Self {
            log: Log {
                store,
                host,
                owner: key.owner.clone(),
            },
            talk,
            key,
            repetitions,
            judges,
            learners: vec![],
            hints: Mutex::default(),
            review: Review::default(),
            compared: Mutex::default(),
            forked: AtomicBool::new(false),
            kept: Mutex::default(),
        }
    }

    /// Whether a request in this message is kept here for later sessions, or
    /// was withdrawn here. That is a lasting one, or one that the person has
    /// decided about. Another engine that remembers the same message then
    /// leaves the request out. Call it after [`Habits::open`].
    pub fn keeps(&self, message: &SourceRef) -> bool {
        lock(&self.kept).contains(&message.id)
    }

    /// Add a learner for [`Habits::after_turn`]. There is none by default.
    pub fn with_learner(mut self, learner: Box<dyn Learner>) -> Self {
        self.learners.push(learner);
        self
    }

    async fn load(&self) -> Result<Book, &'static str> {
        const DAMAGED: &str = "Correction records are damaged.";
        let read = self.log.read().await?;
        let mut book = Book {
            latest: read.latest,
            ..Book::default()
        };
        let mut kept = BTreeSet::new();
        for row in read.rows {
            let text = &row.proposal.body.0;
            match row.proposal.kind.as_str() {
                CORRECTION => {
                    let saved = serde_json::from_str(text).map_err(|_| DAMAGED)?;
                    let [source] = row.proposal.made_from.as_slice() else {
                        return Err(DAMAGED);
                    };
                    book.corrections.push((row.seq, saved, source.clone()));
                }
                RULE => {
                    let saved: SavedRule = serde_json::from_str(text).map_err(|_| DAMAGED)?;
                    let old = book
                        .standing
                        .insert((saved.rule, saved.recipient), (row.seq, saved.standing));
                    book.stale.extend(old.map(|(seq, _)| seq));
                }
                ADVICE => {
                    let saved: SavedAdvice = serde_json::from_str(text).map_err(|_| DAMAGED)?;
                    let old = book.advice.insert(saved.rule.clone(), (row.seq, saved));
                    book.stale.extend(old.map(|(seq, _)| seq));
                }
                SWITCH => {
                    let saved = serde_json::from_str(text).map_err(|_| DAMAGED)?;
                    book.switches
                        .push((row.seq, saved, row.proposal.made_from.clone()));
                }
                CASE => {
                    let saved: SavedCase = serde_json::from_str(text).map_err(|_| DAMAGED)?;
                    if saved.session == self.key.name {
                        book.since = saved.since;
                        let old = book.case.replace((row.seq, saved.place));
                        book.stale.extend(old.map(|(seq, _)| seq));
                    }
                }
                DROPPED => kept.extend(row.proposal.made_from.into_iter().map(|s| s.id)),
                _ => {}
            }
        }
        let Book {
            corrections,
            standing,
            advice,
            stale,
            ..
        } = &mut book;
        // A correction and its first decision row are saved together.
        corrections.retain(|(seq, c, _)| {
            let home = (c.rule.clone(), c.place.recipient.clone());
            let stands = standing
                .get(&home)
                .is_some_and(|(_, s)| *s != Standing::Withdrawn);
            if !stands {
                stale.push(*seq);
            }
            stands
        });
        let decided = |c: &SavedCorrection| {
            let home = (c.rule.clone(), c.place.recipient.clone());
            standing
                .get(&home)
                .is_some_and(|(_, s)| *s != Standing::Noted)
        };
        let ours = corrections
            .iter()
            .filter(|(_, c, _)| c.lasts() || decided(c));
        kept.extend(ours.map(|(_, _, from)| from.id.clone()));
        *lock(&self.kept) = kept;
        // Advice holds only for the corrections it compared.
        let advice = std::mem::take(advice);
        for (rule, (seq, saved)) in advice {
            let current = book
                .rule(&rule)
                .is_some_and(|c| book.basis(&self.key, c) == saved.basis);
            if current {
                book.advice.insert(rule, (seq, saved));
            } else {
                book.stale.push(seq);
            }
        }
        Ok(book)
    }

    /// Finish what an interrupted change had started to erase.
    async fn settled(&self) -> Result<Book, &'static str> {
        let mut book = self.load().await?;
        for seq in std::mem::take(&mut book.stale) {
            self.log.retire(seq).await?;
        }
        Ok(book)
    }

    /// Give the session a case, so that every note can cite one and leave the
    /// conversation with it.
    pub async fn open(&self) -> Result<(), &'static str> {
        self.log.start().await?;
        // A fork carries on the conversation, so it carries on the case too.
        let parent = self.talk.parent();
        self.forked.store(parent.is_some(), Ordering::Relaxed);
        let inherited = match parent {
            Some(name) => self.place_of(&name).await?,
            None => None,
        };
        for _ in 0..ATTEMPTS {
            let book = self.settled().await?;
            if book.case.is_some() {
                return Ok(());
            }
            let (place, since) = inherited.clone().unwrap_or_else(|| {
                let place = Place {
                    task: "conversation".into(),
                    case: self.key.name.clone(),
                    recipient: self.key.owner.person().into(),
                };
                (place, None)
            });
            self.save_case(&book, place, since).await?;
        }
        Err(BUSY)
    }

    async fn place_of(
        &self,
        session: &str,
    ) -> Result<Option<(Place, Option<String>)>, &'static str> {
        let rows = self.log.read().await?.rows;
        Ok(rows
            .iter()
            .rev()
            .filter(|row| row.proposal.kind == CASE)
            .filter_map(|row| serde_json::from_str::<SavedCase>(&row.proposal.body.0).ok())
            .find(|saved| saved.session == session)
            .map(|saved| (saved.place, saved.since)))
    }

    async fn save_case(
        &self,
        book: &Book,
        place: Place,
        since: Option<String>,
    ) -> Result<bool, &'static str> {
        let row = SavedCase {
            session: self.key.name.clone(),
            since,
            place,
        };
        let written = self
            .log
            .append(book.latest, vec![Row::new(CASE, &row)])
            .await?;
        if written.is_none() {
            return Ok(false);
        }
        if let Some((old, _)) = &book.case {
            self.log.retire(*old).await?;
        }
        Ok(true)
    }

    fn checked(&self, text: &str, limit: usize) -> Result<String, &'static str> {
        let text = text.trim();
        if text.chars().count() > limit || text.chars().any(char::is_control) {
            return Err("Use one short line.");
        }
        if self.log.host.permitted(text).as_deref() != Some(text) {
            return Err("An exclusion covers this text. Nothing was saved.");
        }
        Ok(text.into())
    }

    pub async fn set_case(
        &self,
        task: &str,
        case: &str,
        recipient: Option<&str>,
    ) -> Result<Listing, &'static str> {
        let place = Place {
            task: self.checked(task, 100)?,
            case: self.checked(case, 100)?,
            recipient: self.checked(recipient.unwrap_or(self.key.owner.person()), 100)?,
        };
        let latest = self.talk.latest();
        let latest = latest.map_err(|_| "Cannot read this conversation.")?;
        let since = latest.map(|message| message.id);
        for _ in 0..ATTEMPTS {
            let book = self.load().await?;
            if book.case.as_ref().is_some_and(|(_, old)| *old == place)
                || self.save_case(&book, place.clone(), since.clone()).await?
            {
                return self.list().await;
            }
        }
        Err(BUSY)
    }

    /// Keep a lasting correction that the person simply said, as in "From now
    /// on, use commas". Only their words count. It holds for this task and
    /// recipient, also in later conversations, until they change or withdraw
    /// it. Returns whether the message held one.
    pub async fn hear(&self, source: SourceRef, message: &str) -> Result<bool, &'static str> {
        if !speech::correction(message) {
            return Ok(false);
        }
        let own: Vec<_> = message
            .lines()
            .filter(|line| !line.trim_start().starts_with('>'))
            .flat_map(str::split_whitespace)
            .collect();
        let change = self.checked(&own.join(" "), 500)?;
        let class = (Kind::Ambiguous, Origin::Direct);
        self.save(source, change, class, (true, false)).await?;
        Ok(true)
    }

    pub async fn correct(
        &self,
        (source, message): (SourceRef, &str),
        change: &str,
        kind: Kind,
        origin: Origin,
    ) -> Result<Listing, &'static str> {
        let change = self.checked(change, 500)?;
        if speech::once(&change) {
            return Err(ONCE);
        }
        let origin = if origin == Origin::Direct && only_quoted(message, &change) {
            Origin::Quote
        } else {
            origin
        };
        // It replaces what was only heard in the same message, and lasts as
        // long as the person said there.
        let book = self.load().await?;
        let same =
            |(_, c, from): &(u64, SavedCorrection, SourceRef)| from.id == source.id && c.lasts();
        let lasting = origin == Origin::Direct && book.corrections.iter().any(same);
        self.save(source.clone(), change, (kind, origin), (false, lasting))
            .await?;
        let book = self.load().await?;
        for (seq, c, from) in &book.corrections {
            if c.heard && from.id == source.id {
                self.log.retire(*seq).await?;
            }
        }
        self.list().await
    }

    async fn save(
        &self,
        source: SourceRef,
        change: String,
        (kind, origin): (Kind, Origin),
        (heard, lasting): (bool, bool),
    ) -> Result<(), &'static str> {
        let wording = wording::key(&change);
        for _ in 0..ATTEMPTS {
            let book = self.load().await?;
            let (_, place) = book.case.as_ref().ok_or("Set the case first.")?;
            let same = book.corrections.iter().filter(|(_, c, _)| {
                c.place.task == place.task
                    && c.place.recipient == place.recipient
                    && c.kind == kind
                    && wording::key(&c.change) == wording
            });
            if same.clone().any(|(_, c, from)| {
                c.place.case == place.case && from.id == source.id && c.heard == heard
            }) {
                return Ok(());
            }
            let known = same.map(|(_, c, _)| c.rule.clone()).next();
            let rule = known.unwrap_or_else(|| {
                // Never derive the name from the text, which can be forgotten.
                let seed = format!("{}/{}", source.id, book.latest);
                base16ct::lower::encode_string(&Sha256::digest(seed))[..8].into()
            });
            let row = SavedCorrection {
                rule: rule.clone(),
                place: place.clone(),
                kind,
                origin,
                change: change.clone(),
                heard,
                lasting,
            };
            let mut rows = vec![Row::new(CORRECTION, &row).from(source.clone())];
            let home = (rule, place.recipient.clone());
            if !book.standing.contains_key(&home) {
                // The decision outlives any single message, so it cites none.
                rows.push(Row::new(
                    RULE,
                    &SavedRule {
                        rule: home.0,
                        recipient: home.1,
                        standing: Standing::Noted,
                    },
                ));
            }
            if self.log.append(book.latest, rows).await?.is_some() {
                return Ok(());
            }
        }
        Err(BUSY)
    }

    /// Learn from the latest corrections. Call it in the background after a
    /// turn, a correction or a decision. It counts paraphrases together, asks
    /// whether repeated corrections hold beyond their cases, notices a switch to
    /// the wrong kind of work, and lets every
    /// [`Learner`] prepare hints for the next message. Only the person can
    /// approve a rule, so a missing answer changes nothing.
    pub async fn after_turn(&self, cancel: &Cancel) -> Result<(), &'static str> {
        self.review.again.store(true, Ordering::SeqCst);
        // Whoever holds the review sees `again` before giving it up, or has
        // given it up already.
        while self.review.again.load(Ordering::SeqCst)
            && !cancel.is_cancelled()
            && !self.review.busy.swap(true, Ordering::SeqCst)
        {
            let _busy = Reviewing(&self.review);
            self.review.again.store(false, Ordering::SeqCst);
            self.consolidate(cancel).await?;
            self.advise(cancel).await?;
            self.notice(cancel).await?;
            self.learn(cancel).await?;
        }
        Ok(())
    }

    /// Count a correction said in other words with the earlier one. Only two
    /// rules that nobody has decided about are ever joined.
    async fn consolidate(&self, cancel: &Cancel) -> Result<(), &'static str> {
        let book = self.load().await?;
        let mut rules: Vec<_> = book.rules().collect();
        rules.reverse();
        for (at, rule) in rules.iter().enumerate() {
            let pair = |old: &SavedCorrection| (old.rule.clone(), rule.rule.clone());
            let others: Vec<_> = rules[at + 1..]
                .iter()
                .filter(|old| {
                    old.kind == rule.kind
                        && old.place.task == rule.place.task
                        && old.place.recipient == rule.place.recipient
                        && book.undecided(old)
                        && book.undecided(rule)
                        && wording::related(book.wording(old), book.wording(rule))
                        && !lock(&self.compared).contains(&pair(old))
                })
                .take(CANDIDATE_LIMIT)
                .collect();
            if others.is_empty() {
                continue;
            }
            let asked = |name: &str| rule.rule == name || others.iter().any(|o| o.rule == name);
            let sources = book.corrections.iter().filter(|(_, c, _)| asked(&c.rule));
            let sources = sources.map(|(_, _, from)| from.clone()).collect();
            let (scope, outlet) = self
                .judges
                .snapshot(format!("paraphrase/{}", self.key.name), sources);
            let texts: Vec<_> = others.iter().map(|old| book.wording(old)).collect();
            let found = restated(
                outlet.as_ref(),
                scope,
                book.wording(rule),
                &texts,
                self.judges.min_confidence(),
                cancel,
            )
            .await;
            let Ok((found, answered)) = found else {
                continue;
            };
            if answered {
                lock(&self.compared).extend(others.iter().map(|old| pair(old)));
            }
            if let Some(old) = found.map(|i| others[i]) {
                self.join(&rule.rule, &old.rule).await?;
                // The snapshot is out of date. The next pass sees the rest.
                self.review.again.store(true, Ordering::SeqCst);
                return Ok(());
            }
        }
        Ok(())
    }

    /// Move the corrections of `from` to `to` in one write.
    async fn join(&self, from: &str, to: &str) -> Result<(), &'static str> {
        for _ in 0..ATTEMPTS {
            let book = self.load().await?;
            let (Some(old), Some(new)) = (book.rule(to), book.rule(from)) else {
                return Ok(());
            };
            // Judging took time, and the person may have decided meanwhile.
            if !book.undecided(old) || !book.undecided(new) {
                return Ok(());
            }
            let moved = book.corrections.iter().filter(|(_, c, _)| c.rule == from);
            let mut rows: Vec<_> = moved
                .map(|(_, c, source)| {
                    let row = SavedCorrection {
                        rule: to.into(),
                        ..c.clone()
                    };
                    Row::new(CORRECTION, &row).from(source.clone())
                })
                .collect();
            // The rows left behind go with their rule.
            let gone = SavedRule {
                rule: from.into(),
                recipient: new.place.recipient.clone(),
                standing: Standing::Withdrawn,
            };
            rows.push(Row::new(RULE, &gone));
            if self.log.append(book.latest, rows).await?.is_some() {
                return self.settled().await.map(drop);
            }
        }
        Err(BUSY)
    }

    /// Ask whether newly repeated corrections hold beyond their cases and agree
    /// with the others. The person sees the answer beside the proposal.
    async fn advise(&self, cancel: &Cancel) -> Result<(), &'static str> {
        let book = self.load().await?;
        for rule in book.rules() {
            let found = book.evaluate(&self.key, self.repetitions, &rule.place, rule);
            if !found.propose || book.advice.contains_key(&rule.rule) {
                continue;
            }
            let basis = book.basis(&self.key, rule);
            // The question quotes every correction it compares.
            let sources = book.corrections.iter().map(|(_, _, from)| from.clone());
            let (scope, outlet) = self
                .judges
                .snapshot(format!("correction/{}", self.key.name), sources.collect());
            let found = {
                let corrections = book.records(&self.key);
                let decisions = book.decided(&book.standing, &self.key);
                let original_case = |target: Rule<'_>, source: &SourceRef| {
                    book.original_case(&book.standing, target, source)
                };
                let asked = Core {
                    corrections: &corrections,
                    decisions: &decisions,
                    repetitions: self.repetitions,
                    original_case: &original_case,
                }
                .generalize(
                    case_of(&self.key, &rule.place),
                    book.rule_for(&self.key, rule, &rule.place.recipient),
                    outlet.as_ref(),
                    scope,
                    self.judges.min_confidence(),
                    cancel,
                );
                asked.await.map(|found| (found.verdict, found.answered))
            };
            let Ok((advice, true)) = found else { continue };
            let row = SavedAdvice {
                rule: rule.rule.clone(),
                basis,
                advice,
            };
            for _ in 0..ATTEMPTS {
                let latest = self.load().await?;
                // Judging took time. The rule, or what it was compared with,
                // may have changed. Whoever changed it asks again.
                let current = latest
                    .rule(&rule.rule)
                    .is_some_and(|c| latest.basis(&self.key, c) == row.basis);
                if !current
                    || self
                        .log
                        .append(latest.latest, vec![Row::new(ADVICE, &row)])
                        .await?
                        .is_some()
                {
                    break;
                }
            }
        }
        self.settled().await.map(drop)
    }

    /// Keep each switch that the person said was wrong. It holds in this case
    /// only, like a first correction. A request that already lasts, or one for
    /// this time only, is no reason to weigh later messages differently.
    async fn notice(&self, cancel: &Cancel) -> Result<(), &'static str> {
        let book = self.load().await?;
        let Some((_, place)) = &book.case else {
            return Ok(());
        };
        let switches = match self.talk.switches(book.since.as_deref()) {
            Ok(switches) => switches,
            Err(cause) => {
                self.log.host.report(&cause);
                return Ok(());
            }
        };
        let clean = |said: &Said| self.log.host.permitted(&said.text).as_ref() == Some(&said.text);
        let first = switches.len().saturating_sub(LESSONS);
        let open: Vec<_> = switches[first..]
            .iter()
            .filter(|s| {
                let seen = (s.after.source.id.clone(), s.to.clone());
                !lock(&self.compared).contains(&seen)
                    && !book.noticed(&s.to, &s.after.source)
                    && !speech::correction(&s.after.text)
                    && !speech::once(&s.after.text)
                    && clean(&s.before)
                    && clean(&s.after)
            })
            .map(|s| {
                let saved = SavedSwitch {
                    place: place.clone(),
                    to: s.to.clone(),
                    before: excerpt(&s.before.text),
                    after: excerpt(&s.after.text),
                };
                (s, saved)
            })
            .filter(|(_, saved)| !saved.before.is_empty() && !saved.after.is_empty())
            .collect();
        if open.is_empty() {
            return Ok(());
        }
        let sources = open
            .iter()
            .flat_map(|(s, _)| [s.before.source.clone(), s.after.source.clone()]);
        let (scope, outlet) = self
            .judges
            .snapshot(format!("switch/{}", self.key.name), sources.collect());
        let texts: Vec<_> = open
            .iter()
            .map(|(s, _)| {
                (
                    s.to.clone(),
                    passage(&s.before.text),
                    passage(&s.after.text),
                )
            })
            .collect();
        let min = self.judges.min_confidence();
        let found = mistaken(outlet.as_ref(), scope, &texts, min, cancel).await;
        let Ok((wrong, answered)) = found else {
            return Ok(());
        };
        for ((switch, saved), _) in open.iter().zip(wrong).filter(|(_, wrong)| *wrong) {
            for _ in 0..ATTEMPTS {
                let book = self.load().await?;
                let row = Row::new(SWITCH, saved)
                    .from(switch.before.source.clone())
                    .from(switch.after.source.clone());
                if book.noticed(&switch.to, &switch.after.source)
                    || self.log.append(book.latest, vec![row]).await?.is_some()
                {
                    break;
                }
            }
        }
        if answered {
            let seen = open
                .iter()
                .map(|(s, _)| (s.after.source.id.clone(), s.to.clone()));
            lock(&self.compared).extend(seen);
        }
        Ok(())
    }

    /// Replace the hints as a whole. A learner that fails leaves none behind.
    async fn learn(&self, cancel: &Cancel) -> Result<(), &'static str> {
        if self.learners.is_empty() {
            return Ok(());
        }
        let book = self.load().await?;
        let lessons = book.lessons();
        let mut hints = Vec::new();
        for learner in &self.learners {
            if lessons.is_empty() || cancel.is_cancelled() {
                break;
            }
            match learner.learn(&lessons, self.judges.as_ref(), cancel).await {
                Ok(found) => hints.extend(found),
                Err(cause) => {
                    let line = format!("the learner {} failed ({cause})", learner.name());
                    self.log.host.report(&line);
                }
            }
        }
        let known = |source: &SourceRef| lessons.iter().any(|l| l.source == *source);
        hints.retain(|hint: &Hint| {
            !hint.text.trim().is_empty()
                && hint.text.chars().count() <= HINT_CHARS
                && !hint.from.is_empty()
                && hint.from.iter().all(known)
        });
        hints.truncate(HINTS);
        *lock(&self.hints) = book.case.map(|(_, place)| (place, hints));
        Ok(())
    }

    /// Commit the new decision before erasing the one it replaces.
    async fn stand(&self, at: &(String, String), standing: Standing) -> Result<(), &'static str> {
        for _ in 0..ATTEMPTS {
            let book = self.load().await?;
            if book.rule(&at.0).is_none() {
                return Err("No such rule.");
            }
            let old = book.standing.get(at);
            if old.is_some_and(|(_, s)| *s == standing) {
                return Ok(());
            }
            let row = SavedRule {
                rule: at.0.clone(),
                recipient: at.1.clone(),
                standing,
            };
            let mut rows = vec![Row::new(RULE, &row)];
            if standing == Standing::Withdrawn {
                // The corrections are erased, but their messages stay.
                let gone = book
                    .corrections
                    .iter()
                    .filter(|(_, c, _)| c.rule == at.0 && c.place.recipient == at.1);
                rows.extend(gone.map(|(_, _, from)| Row::new(DROPPED, &()).from(from.clone())));
            }
            if self.log.append(book.latest, rows).await?.is_some() {
                if let Some((seq, _)) = old {
                    self.log.retire(*seq).await?;
                }
                return Ok(());
            }
        }
        Err(BUSY)
    }

    pub async fn decide(
        &self,
        rule: &str,
        decision: Decision,
        recipient: Option<&str>,
    ) -> Result<Listing, &'static str> {
        let book = self.load().await?;
        let (_, first, _) = book
            .corrections
            .iter()
            .find(|(_, c, _)| c.rule == rule)
            .ok_or("No such rule.")?;
        let home = first.place.recipient.clone();
        let at = (
            rule.to_owned(),
            recipient.map_or(home.clone(), |r| r.trim().to_owned()),
        );
        let standing = match decision {
            Decision::Withdraw => {
                // Nothing applies from this row on, even if this process
                // stops before the corrections themselves are erased.
                self.stand(&at, Standing::Withdrawn).await?;
                self.settled().await?;
                return self.list().await;
            }
            Decision::Suspend => Standing::Conflict,
            Decision::Resume => Standing::Noted,
            Decision::Approve if at.1 == home => {
                // Count the cases alone, whatever was decided before.
                let undecided = BTreeMap::new();
                let found =
                    book.weigh(&undecided, &self.key, self.repetitions, &first.place, first);
                if !found.propose {
                    return Err("This correction has not been repeated in enough separate cases.");
                }
                Standing::Approved
            }
            Decision::Approve => {
                if first.kind != Kind::Method {
                    return Err("Only a method can be approved for someone else.");
                }
                if book.standing.get(&(at.0.clone(), home)).map(|(_, s)| *s)
                    != Some(Standing::Approved)
                {
                    return Err("Approve the rule for its own recipient first.");
                }
                self.checked(&at.1, 100)?;
                Standing::Approved
            }
        };
        self.stand(&at, standing).await?;
        self.list().await
    }

    pub async fn list(&self) -> Result<Listing, &'static str> {
        let book = self.load().await?;
        let (_, place) = book.case.clone().ok_or("Set the case first.")?;
        let rules = book
            .rules()
            .map(|c| {
                let home = book.evaluate(&self.key, self.repetitions, &c.place, c);
                let here = book.evaluate(&self.key, self.repetitions, &place, c);
                let standing = |to: &str| {
                    book.standing
                        .get(&(c.rule.clone(), to.to_owned()))
                        .map(|(_, s)| *s)
                };
                let state = match (standing(&c.place.recipient), standing(&place.recipient)) {
                    (Some(Standing::Conflict), _) | (_, Some(Standing::Conflict)) => {
                        State::Conflict
                    }
                    (Some(Standing::Approved), _) => State::Approved,
                    _ if home.propose => State::Proposed,
                    _ if book.lasts(c) => State::Lasting,
                    _ => State::CaseOnly,
                };
                RuleView {
                    rule: c.rule.clone(),
                    task: c.place.task.clone(),
                    recipient: c.place.recipient.clone(),
                    kind: c.kind,
                    change: book.wording(c).to_owned(),
                    cases: home.basis.len() as u64,
                    state,
                    applies: here.apply,
                    advice: book
                        .advice
                        .get(&c.rule)
                        .filter(|_| state == State::Proposed)
                        .map(|(_, saved)| saved.advice),
                }
            })
            .collect();
        Ok(Listing {
            task: place.task,
            case: place.case,
            recipient: place.recipient,
            rules,
        })
    }

    /// Notes of this kind that later requests still carry.
    async fn shown(&self) -> Result<BTreeSet<String>, String> {
        let mut shown = self.talk.notes()?;
        // Notes carried past a shortening lose their plug name.
        shown.retain(|(name, _)| name.is_empty() || name == NOTE);
        let sources: Vec<_> = shown.iter().flat_map(|(_, n)| n.from.clone()).collect();
        let seat = self.log.store.seat();
        let gone = seat.fallen(&sources).await.map_err(|e| e.0)?;
        shown.retain(|(_, n)| n.from.iter().all(|source| !gone.contains(source)));
        Ok(shown.into_iter().map(|(_, note)| note.text).collect())
    }

    async fn notes(&self) -> Result<Vec<Note>, String> {
        let book = self.settled().await?;
        let Some((case, place)) = &book.case else {
            return Ok(vec![]);
        };
        // Offer every correction with every message. One that is said once sinks
        // under later turns, and the model returns to its habit.
        let mut notes = Vec::new();
        let mut said = BTreeSet::new();
        let mut left = NOTE_CHARS;
        // Saying a correction again makes it the latest one.
        let mut rules: Vec<_> = book.rules().collect();
        rules.sort_by_key(|rule| {
            let said = |(_, c, _): &(u64, SavedCorrection, SourceRef)| {
                c.rule == rule.rule && c.origin == Origin::Direct
            };
            book.corrections.iter().rposition(said)
        });
        // A note is recorded once. Citing the message it stands beside makes it
        // a new one there, without a word of difference for the model.
        let beside = self.talk.latest()?;
        // The newest corrections matter most if they do not all fit.
        for rule in rules.into_iter().rev() {
            let found = book.evaluate(&self.key, self.repetitions, place, rule);
            let change = book.wording(rule);
            if !found.apply || !said.insert(wording::key(change)) {
                continue;
            }
            let text = format!(
                "{APPLIES} (task: {}, case: {}, recipient: {}): {change}",
                place.task, place.case, place.recipient
            );
            let Some(rest) = left.checked_sub(text.chars().count()) else {
                let line = "too many corrections apply. The oldest were left out";
                self.log.host.report(line);
                break;
            };
            left = rest;
            let mut from = found.basis;
            // The note quotes the latest wording, so it falls with it too.
            from.extend(book.newest(rule).map(|(_, source)| source.clone()));
            from.sort();
            from.dedup();
            from.push(record(*case));
            for to in BTreeSet::from([&rule.place.recipient, &place.recipient]) {
                if let Some((seq, _)) = book.standing.get(&(rule.rule.clone(), to.clone())) {
                    from.push(record(*seq));
                }
            }
            from.extend(beside.clone());
            notes.push(Note {
                text,
                from,
                seen: Seen::ModelOnly,
            });
        }
        // Prepared after an earlier turn, for the same task and recipient.
        // Nothing is asked now.
        let prepared = lock(&self.hints).clone();
        let here = prepared
            .into_iter()
            .filter(|(at, _)| at.task == place.task && at.recipient == place.recipient);
        for hint in here.flat_map(|(_, hints)| hints) {
            // It leaves the conversation once the case changes or the person
            // decides anew about a rule it was made from.
            let decided: Option<Vec<_>> =
                hint.from.iter().map(|s| book.teaches(s, place)).collect();
            if let Some(decided) = decided {
                let mut from = hint.from.clone();
                from.push(record(*case));
                from.extend(decided.concat().into_iter().map(record));
                from.extend(beside.clone());
                notes.push(Note {
                    text: format!("{HINT}: {}", hint.text),
                    from,
                    seen: Seen::ModelOnly,
                });
            }
        }
        let wrong = book
            .switches
            .iter()
            .rev()
            .filter(|(_, s, _)| s.place == *place);
        for (seq, switch, said) in wrong.take(HINTS) {
            let mut from = said.clone();
            from.extend([record(*seq), record(*case)]);
            from.extend(beside.clone());
            notes.push(Note {
                text: format!(
                    "{HINT}: you took {:?} for work of the kind {}, and they said it was not: {:?}",
                    switch.before, switch.to, switch.after
                ),
                from,
                seen: Seen::ModelOnly,
            });
        }
        // In the order they were made, so a later one has the last word.
        notes.reverse();
        // A fork's copied notes and summary cite its parent's case, which
        // stands on. Shortening can rename or reword them, so do not look for them.
        let learned = !book.corrections.is_empty() || !book.switches.is_empty();
        if self.forked.load(Ordering::Relaxed) && learned {
            let text = format!(
                "The current case is {} for {} (task: {}). Corrections noted for any other case do not apply.",
                place.case, place.recipient, place.task
            );
            if !self.shown().await?.contains(&text) {
                notes.push(Note {
                    text,
                    from: vec![record(*case)],
                    seen: Seen::ModelOnly,
                });
            }
        }
        Ok(notes)
    }
}

/// Only the person's own session hears corrections. A delegated worker gets
/// its task and nothing about the person.
pub struct Corrections(pub Arc<Habits>);

impl Plug<Heard> for Corrections {
    fn name(&self) -> &str {
        NOTE
    }

    fn at<'a>(
        &'a self,
        input: &'a HeardIn,
        _: &'a Cx,
    ) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
        Box::pin(async move {
            if input.owner != self.0.key.owner || input.session != self.0.key.name {
                return Ok(vec![]);
            }
            self.0.notes().await.map_err(PlugError)
        })
    }
}

impl Book {
    fn noticed(&self, to: &str, after: &SourceRef) -> bool {
        let mut saved = self.switches.iter();
        saved.any(|(_, s, from)| s.to == to && from.contains(after))
    }

    /// The latest words the person used for a rule. Older ones differ only in
    /// ways that do not change what they ask for.
    fn wording<'a>(&'a self, of: &'a SavedCorrection) -> &'a str {
        self.newest(of).map_or(&of.change, |(c, _)| &c.change)
    }

    /// The correction that gives a rule its wording, and its message.
    fn newest(&self, of: &SavedCorrection) -> Option<(&SavedCorrection, &SourceRef)> {
        let mut said = self
            .corrections
            .iter()
            .rev()
            .filter(|(_, c, _)| c.rule == of.rule);
        let direct = said.clone().find(|(_, c, _)| c.origin == Origin::Direct);
        direct.or_else(|| said.next()).map(|(_, c, from)| (c, from))
    }

    fn lasts(&self, of: &SavedCorrection) -> bool {
        let mut said = self
            .corrections
            .iter()
            .filter(|(_, c, _)| c.rule == of.rule);
        said.any(|(_, c, _)| c.lasts() && c.origin == Origin::Direct)
    }

    /// Whether nobody has decided about this rule yet.
    fn undecided(&self, of: &SavedCorrection) -> bool {
        let mut decided = self
            .standing
            .iter()
            .filter(|((rule, _), _)| *rule == of.rule);
        decided.all(|(_, (_, standing))| *standing == Standing::Noted)
    }

    /// The decisions behind what this message corrected for this task and
    /// recipient. `None` if it corrected nothing there or the person has
    /// suspended any of it, so that nobody learns from it.
    fn teaches(&self, message: &SourceRef, place: &Place) -> Option<Vec<u64>> {
        let said = self.corrections.iter().filter(|(_, c, source)| {
            source == message
                && c.origin == Origin::Direct
                && c.place.task == place.task
                && c.place.recipient == place.recipient
        });
        let decided: Option<Vec<_>> = said
            .map(|(_, c, _)| {
                let home = (c.rule.clone(), c.place.recipient.clone());
                let (seq, standing) = self.standing.get(&home)?;
                (*standing != Standing::Conflict).then_some(*seq)
            })
            .collect();
        decided.filter(|rows| !rows.is_empty())
    }

    fn lessons(&self) -> Vec<Lesson> {
        let Some((_, place)) = &self.case else {
            return vec![];
        };
        let direct = self.corrections.iter().rev().filter(|(_, c, source)| {
            c.origin == Origin::Direct
                && c.place.task == place.task
                && c.place.recipient == place.recipient
                && self.teaches(source, place).is_some()
        });
        let lesson = |(_, c, source): &(u64, SavedCorrection, SourceRef)| Lesson {
            change: c.change.clone(),
            kind: c.kind,
            task: c.place.task.clone(),
            here: c.place.case == place.case,
            lasting: c.lasts(),
            source: source.clone(),
        };
        direct.take(LESSONS).map(lesson).collect()
    }

    fn rule_for<'a>(
        &'a self,
        key: &'a SessionKey,
        c: &'a SavedCorrection,
        recipient: &'a str,
    ) -> Rule<'a> {
        Rule {
            scope: Scope {
                owner: &key.owner,
                recipient,
                task_class: &c.place.task,
            },
            kind: c.kind,
            change: self.wording(c),
        }
    }

    /// The first correction stands for its rule, in the order they were made.
    fn rules(&self) -> impl Iterator<Item = &SavedCorrection> {
        let mut seen = BTreeSet::new();
        self.corrections
            .iter()
            .map(|(_, c, _)| c)
            .filter(move |c| seen.insert(&c.rule))
    }

    fn rule(&self, name: &str) -> Option<&SavedCorrection> {
        self.rules().find(|c| c.rule == name)
    }

    /// Everything a judge weighs about this rule: how many cases it has and
    /// which other corrections it could conflict with.
    fn basis(&self, key: &SessionKey, of: &SavedCorrection) -> String {
        let corrections = self.records(key);
        let decisions = self.decided(&self.standing, key);
        let original_case = |target: Rule<'_>, source: &SourceRef| {
            self.original_case(&self.standing, target, source)
        };
        let core = Core {
            corrections: &corrections,
            decisions: &decisions,
            repetitions: 0,
            original_case: &original_case,
        };
        let rule = self.rule_for(key, of, &of.place.recipient);
        let cases = core.evaluate(case_of(key, &of.place), rule).basis.len();
        let text = serde_json::json!([cases, core.peers(rule)]).to_string();
        base16ct::lower::encode_string(&Sha256::digest(text))
    }

    fn evaluate(
        &self,
        key: &SessionKey,
        repetitions: usize,
        place: &Place,
        of: &SavedCorrection,
    ) -> Found {
        self.weigh(&self.standing, key, repetitions, place, of)
    }

    fn records<'a>(&'a self, key: &'a SessionKey) -> Vec<Correction<'a>> {
        self.corrections
            .iter()
            .map(|(_, c, source)| Correction {
                rule: self.rule_for(key, c, &c.place.recipient),
                source: source.clone(),
                origin: c.origin,
                lasting: c.lasts(),
            })
            .collect()
    }

    fn decided<'a>(
        &'a self,
        standing: &'a Decided,
        key: &'a SessionKey,
    ) -> Vec<(Rule<'a>, Status)> {
        standing
            .iter()
            .filter_map(|((name, to), (_, standing))| {
                let status = match standing {
                    Standing::Noted => return None,
                    Standing::Approved => Status::Approved,
                    Standing::Conflict => Status::Conflict,
                    Standing::Withdrawn => Status::Withdrawn,
                };
                Some((self.rule_for(key, self.rule(name)?, to), status))
            })
            .collect()
    }

    /// The rows come from the seat, which has dropped every withdrawn message.
    /// Someone else's audience needs its own approval first.
    fn original_case(
        &self,
        standing: &Decided,
        target: Rule<'_>,
        source: &SourceRef,
    ) -> Option<&str> {
        self.corrections.iter().find_map(|(_, c, from)| {
            let to = target.scope.recipient;
            let visible = c.place.recipient == to
                || standing
                    .get(&(c.rule.clone(), to.to_owned()))
                    .is_some_and(|(_, s)| *s == Standing::Approved);
            (from == source
                && visible
                && self.wording(c) == target.change
                && c.place.task == target.scope.task_class)
                .then_some(c.place.case.as_str())
        })
    }

    /// Rebuild the engine's snapshot from the rows that stand right now.
    fn weigh(
        &self,
        standing: &Decided,
        key: &SessionKey,
        repetitions: usize,
        place: &Place,
        of: &SavedCorrection,
    ) -> Found {
        let corrections = self.records(key);
        let decisions = self.decided(standing, key);
        let original_case =
            |target: Rule<'_>, source: &SourceRef| self.original_case(standing, target, source);
        let core = Core {
            corrections: &corrections,
            decisions: &decisions,
            repetitions,
            original_case: &original_case,
        };
        let found = core.evaluate(
            case_of(key, place),
            self.rule_for(key, of, &of.place.recipient),
        );
        Found {
            basis: found.basis.into_iter().cloned().collect(),
            propose: found.propose,
            apply: found.apply,
        }
    }
}

#[derive(Default)]
struct Found {
    basis: Vec<SourceRef>,
    propose: bool,
    apply: bool,
}
