// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Corrections of one agent, evaluated afresh before every message. The person
//! classifies and decides. No model text reaches these records.
use super::log::{ATTEMPTS, BUSY, Log, Row, record};
use crate::{
    live::judgments::{CONFIDENCE, Judge, Watched},
    protocol::{
        CorrectionKind, CorrectionOrigin, Event, RuleAdvice, RuleDecision, RuleState, RuleView,
    },
};
use psyche_behavior::adaptation::{
    Case, Core, Correction, Kind, Origin, Rule, Scope, Status, Verdict,
};
use psyche_kit::{exclusions::Exclusions, seat::CoreSeat};
use psyche_outlets::{
    BoxFuture,
    outlets::{Cx, Heard, HeardIn, Plug, PlugError},
};
use psyche_record::Sessions;
use psyche_types::{Cancel, Note, Seen, SessionKey, SourceRef};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

const CORRECTION: &str = "pieria_correction";
const RULE: &str = "pieria_rule";
const CASE: &str = "pieria_case";
const ADVICE: &str = "pieria_advice";
pub(super) const NOTE: &str = "pieria.corrections";
const APPLIES: &str = "A correction from the person. Follow it in this and every later answer until they change it. A later correction wins";
const NOTE_CHARS: usize = 8_000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Place {
    task: String,
    case: String,
    recipient: String,
}

#[derive(Serialize, Deserialize)]
struct SavedCase {
    session: String,
    #[serde(flatten)]
    place: Place,
}

#[derive(Serialize, Deserialize)]
struct SavedCorrection {
    /// Names the rule without copying its text into any decision.
    rule: String,
    #[serde(flatten)]
    place: Place,
    kind: CorrectionKind,
    origin: CorrectionOrigin,
    change: String,
    /// Taken from the conversation without a command.
    #[serde(default)]
    heard: bool,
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
    advice: RuleAdvice,
}

/// The current decision per rule and recipient, with its row.
type Decided = BTreeMap<(String, String), (u64, Standing)>;

#[derive(Default)]
struct Book {
    latest: u64,
    case: Option<(u64, Place)>,
    corrections: Vec<(u64, SavedCorrection, SourceRef)>,
    /// The current decision per rule and recipient. Notes cite its row.
    standing: Decided,
    advice: BTreeMap<String, (u64, SavedAdvice)>,
    /// Rows that an interrupted change has yet to erase.
    stale: Vec<u64>,
}

fn kind(kind: CorrectionKind) -> Kind {
    match kind {
        CorrectionKind::Method => Kind::Method,
        CorrectionKind::Greeting => Kind::Greeting,
        CorrectionKind::Personal => Kind::Personal,
        CorrectionKind::Promise => Kind::Promise,
        CorrectionKind::Ambiguous => Kind::Ambiguous,
    }
}

fn origin(origin: CorrectionOrigin) -> Origin {
    match origin {
        CorrectionOrigin::Direct => Origin::Direct,
        CorrectionOrigin::Copy => Origin::Copy,
        CorrectionOrigin::Quote => Origin::Quote,
        CorrectionOrigin::Relay => Origin::Relay,
    }
}

fn rule_for<'a>(key: &'a SessionKey, c: &'a SavedCorrection, recipient: &'a str) -> Rule<'a> {
    Rule {
        scope: Scope {
            owner: &key.owner,
            recipient,
            task_class: &c.place.task,
        },
        kind: kind(c.kind),
        change: &c.change,
    }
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

/// The person's own words, or only lines they quoted?
fn only_quoted(message: &str, change: &str) -> bool {
    let change = change.to_lowercase();
    let mut found = message
        .lines()
        .filter(|line| line.to_lowercase().contains(&change))
        .peekable();
    found.peek().is_some() && found.all(|line| line.trim_start().starts_with('>'))
}

pub(crate) struct Adaptation {
    log: Log,
    db: Sessions,
    key: SessionKey,
    exclusions: Exclusions,
    repetitions: usize,
    judge: Arc<Judge>,
    /// One review at a time, so that none pays for the same question twice.
    advising: tokio::sync::Mutex<()>,
    /// Whether this conversation began as a copy of another.
    forked: AtomicBool,
}

impl Adaptation {
    pub fn new(
        seat: Arc<dyn CoreSeat>,
        db: Sessions,
        key: SessionKey,
        exclusions: Exclusions,
        repetitions: usize,
        judge: Arc<Judge>,
    ) -> Self {
        Self {
            log: Log {
                seat,
                owner: key.owner.clone(),
            },
            db,
            key,
            exclusions,
            repetitions,
            judge,
            advising: Default::default(),
            forked: AtomicBool::new(false),
        }
    }

    async fn load(&self) -> Result<Book, &'static str> {
        const DAMAGED: &str = "Correction records are damaged.";
        let read = self.log.read().await?;
        let mut book = Book {
            latest: read.latest,
            ..Book::default()
        };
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
                CASE => {
                    let saved: SavedCase = serde_json::from_str(text).map_err(|_| DAMAGED)?;
                    if saved.session == self.key.name {
                        let old = book.case.replace((row.seq, saved.place));
                        book.stale.extend(old.map(|(seq, _)| seq));
                    }
                }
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
        self.log
            .seat
            .start(super::log::ENGINE)
            .await
            .map_err(|_| super::log::UNAVAILABLE)?;
        // A fork carries on the conversation, so it carries on the case too.
        let parent = self
            .db
            .entries(&self.key)
            .ok()
            .and_then(|e| e.origins.last().map(|(_, key)| key.name.clone()));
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
            let place = inherited.clone().unwrap_or_else(|| Place {
                task: "conversation".into(),
                case: self.key.name.clone(),
                recipient: self.key.owner.person().into(),
            });
            self.save_case(&book, place).await?;
        }
        Err(BUSY)
    }

    async fn place_of(&self, session: &str) -> Result<Option<Place>, &'static str> {
        let rows = self.log.read().await?.rows;
        Ok(rows
            .iter()
            .rev()
            .filter(|row| row.proposal.kind == CASE)
            .filter_map(|row| serde_json::from_str::<SavedCase>(&row.proposal.body.0).ok())
            .find(|saved| saved.session == session)
            .map(|saved| saved.place))
    }

    async fn save_case(&self, book: &Book, place: Place) -> Result<bool, &'static str> {
        let row = SavedCase {
            session: self.key.name.clone(),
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
        if self.exclusions.receipt(text.into()).as_deref() != Some(text) {
            return Err("An exclusion covers this text. Nothing was saved.");
        }
        Ok(text.into())
    }

    pub async fn set_case(
        &self,
        id: u64,
        task: &str,
        case: &str,
        recipient: Option<&str>,
    ) -> Result<Event, &'static str> {
        let place = Place {
            task: self.checked(task, 100)?,
            case: self.checked(case, 100)?,
            recipient: self.checked(recipient.unwrap_or(self.key.owner.person()), 100)?,
        };
        for _ in 0..ATTEMPTS {
            let book = self.load().await?;
            if book.case.as_ref().is_some_and(|(_, old)| *old == place)
                || self.save_case(&book, place.clone()).await?
            {
                return self.list(id).await;
            }
        }
        Err(BUSY)
    }

    /// Keep a lasting correction that the person simply said, as in "From now
    /// on, use commas". Only their words count, and the case stays narrow: it
    /// holds here until they change or withdraw it.
    pub async fn hear(&self, source: SourceRef, message: &str) -> Result<bool, &'static str> {
        if !psyche_behavior::speech::correction(message) {
            return Ok(false);
        }
        let own: Vec<_> = message
            .lines()
            .filter(|line| !line.trim_start().starts_with('>'))
            .flat_map(str::split_whitespace)
            .collect();
        let change = self.checked(&own.join(" "), 500)?;
        let heard = (CorrectionKind::Ambiguous, CorrectionOrigin::Direct);
        self.save(source, change, heard, true).await?;
        Ok(true)
    }

    pub async fn correct(
        &self,
        id: u64,
        (source, message): (SourceRef, &str),
        change: &str,
        kind: CorrectionKind,
        origin: CorrectionOrigin,
    ) -> Result<Event, &'static str> {
        let change = self.checked(change, 500)?;
        let origin = if origin == CorrectionOrigin::Direct && only_quoted(message, &change) {
            CorrectionOrigin::Quote
        } else {
            origin
        };
        self.save(source.clone(), change, (kind, origin), false)
            .await?;
        // A classified correction replaces what was only heard in the same words.
        let book = self.load().await?;
        for (seq, c, from) in &book.corrections {
            if c.heard && from.id == source.id {
                self.log.retire(*seq).await?;
            }
        }
        self.list(id).await
    }

    async fn save(
        &self,
        source: SourceRef,
        change: String,
        (kind, origin): (CorrectionKind, CorrectionOrigin),
        heard: bool,
    ) -> Result<(), &'static str> {
        for _ in 0..ATTEMPTS {
            let book = self.load().await?;
            let (_, place) = book.case.as_ref().ok_or("Set the case first.")?;
            let same = book.corrections.iter().filter(|(_, c, _)| {
                c.place.task == place.task
                    && c.place.recipient == place.recipient
                    && c.kind == kind
                    && c.change == change
                    && c.heard == heard
            });
            if same
                .clone()
                .any(|(_, c, from)| c.place.case == place.case && from.id == source.id)
            {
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

    /// Ask whether newly repeated corrections hold beyond their cases and agree
    /// with the others. The person sees the answer beside the proposal. Only
    /// they can approve it, so a missing answer changes nothing.
    pub async fn advise(&self) -> Result<(), &'static str> {
        let _one = self.advising.lock().await;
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
                .judge
                .snapshot(format!("correction/{}", self.key.name), sources.collect());
            let cancel = Cancel::default();
            let watched = Watched::new(outlet.as_ref());
            let verdict = {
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
                    rule_for(&self.key, rule, &rule.place.recipient),
                    &watched,
                    scope,
                    CONFIDENCE,
                    &cancel,
                );
                asked.await.map(|found| found.verdict)
            };
            let (Ok(verdict), true) = (verdict, watched.answered()) else {
                continue;
            };
            let row = SavedAdvice {
                rule: rule.rule.clone(),
                basis,
                advice: match verdict {
                    Verdict::Supported => RuleAdvice::Supported,
                    Verdict::Conflict => RuleAdvice::Conflict,
                    Verdict::Hold => RuleAdvice::Hold,
                },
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
            if self
                .log
                .append(book.latest, vec![Row::new(RULE, &row)])
                .await?
                .is_some()
            {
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
        id: u64,
        rule: &str,
        decision: RuleDecision,
        recipient: Option<&str>,
    ) -> Result<Event, &'static str> {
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
            RuleDecision::Withdraw => {
                // Nothing applies from this row on, even if this process
                // stops before the corrections themselves are erased.
                self.stand(&at, Standing::Withdrawn).await?;
                self.settled().await?;
                return self.list(id).await;
            }
            RuleDecision::Suspend => Standing::Conflict,
            RuleDecision::Resume => Standing::Noted,
            RuleDecision::Approve if at.1 == home => {
                // Count the cases alone, whatever was decided before.
                let undecided = BTreeMap::new();
                let found =
                    book.weigh(&undecided, &self.key, self.repetitions, &first.place, first);
                if !found.propose {
                    return Err("This correction has not been repeated in enough separate cases.");
                }
                Standing::Approved
            }
            RuleDecision::Approve => {
                if first.kind != CorrectionKind::Method {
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
        self.list(id).await
    }

    pub async fn list(&self, id: u64) -> Result<Event, &'static str> {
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
                        RuleState::Conflict
                    }
                    (Some(Standing::Approved), _) => RuleState::Approved,
                    _ if home.propose => RuleState::Proposed,
                    _ => RuleState::CaseOnly,
                };
                RuleView {
                    rule: c.rule.clone(),
                    task: c.place.task.clone(),
                    recipient: c.place.recipient.clone(),
                    kind: c.kind,
                    change: c.change.clone(),
                    cases: home.basis.len() as u64,
                    state,
                    applies: here.apply,
                    advice: book
                        .advice
                        .get(&c.rule)
                        .filter(|_| state == RuleState::Proposed)
                        .map(|(_, saved)| saved.advice),
                }
            })
            .collect();
        Ok(Event::Rules {
            id,
            task: place.task,
            case: place.case,
            recipient: place.recipient,
            rules,
        })
    }

    /// Notes of this kind that later requests still carry.
    async fn shown(&self) -> Result<BTreeSet<String>, String> {
        let mut shown = self
            .db
            .shown(&self.key)
            .map_err(|e| format!("cannot read this conversation: {e:?}"))?
            .notes;
        // Notes carried past a shortening lose their plug name.
        shown.retain(|(name, _)| name.is_empty() || name == NOTE);
        let sources: Vec<_> = shown.iter().flat_map(|(_, n)| n.from.clone()).collect();
        let gone = psyche_runtime::host::fallen(self.log.seat.as_ref(), &sources)
            .await
            .map_err(|e| e.0)?;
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
                c.rule == rule.rule && c.origin == CorrectionOrigin::Direct
            };
            book.corrections.iter().rposition(said)
        });
        let number = super::message_number(&self.db, &self.key)?;
        // The newest corrections matter most if they do not all fit.
        for rule in rules.into_iter().rev() {
            let found = book.evaluate(&self.key, self.repetitions, place, rule);
            if !found.apply || !said.insert(&rule.change) {
                continue;
            }
            let text = format!(
                "{APPLIES} (message: {number}, task: {}, case: {}, recipient: {}): {}",
                place.task, place.case, place.recipient, rule.change
            );
            let Some(rest) = left.checked_sub(text.chars().count()) else {
                eprintln!("psyche: too many corrections apply. The oldest were left out");
                break;
            };
            left = rest;
            let mut from = found.basis;
            from.push(record(*case));
            for to in BTreeSet::from([&rule.place.recipient, &place.recipient]) {
                if let Some((seq, _)) = book.standing.get(&(rule.rule.clone(), to.clone())) {
                    from.push(record(*seq));
                }
            }
            notes.push(Note {
                text,
                from,
                seen: Seen::ModelOnly,
            });
        }
        // In the order they were made, so a later one has the last word.
        notes.reverse();
        // A fork's copied notes and summary cite its parent's case, which
        // stands on. Shortening can rename or reword them, so do not look for them.
        if self.forked.load(Ordering::Relaxed) && !book.corrections.is_empty() {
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
pub(crate) struct Corrections(pub Arc<Adaptation>);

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
        let rule = rule_for(key, of, &of.place.recipient);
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
                rule: rule_for(key, c, &c.place.recipient),
                source: source.clone(),
                origin: origin(c.origin),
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
                Some((rule_for(key, self.rule(name)?, to), status))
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
                && c.change == target.change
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
        let found = core.evaluate(case_of(key, place), rule_for(key, of, &of.place.recipient));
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
