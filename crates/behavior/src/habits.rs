// SPDX-License-Identifier: AGPL-3.0-only
//! Corrections of one agent, evaluated afresh before every message. The person
//! classifies and decides. No model text reaches these records.
//!
//! A first correction holds in its own case. Repeated in enough separate cases
//! it is proposed as a rule, and only the person approves it. One the person
//! says lasts, as in "From now on", holds in every case of its scope until they
//! change or withdraw it. A request for one time only is never kept.
//!
//! The person needs no command for any of it. After each turn a judge reads what
//! they meant: a correction, one that lasts, an answer to the agent's question or
//! the end of a rule. [`Habits::hear`] acts at once on the few wordings that
//! leave no doubt, which also hold where no judge answers. Only the person's own
//! words make, approve or end a rule.
//!
//! How far a rule reaches follows its [`Kind`]. Tone holds in every project of
//! this agent. A method belongs to its project and to every agent that works
//! there. Anything unclear stays with this agent in this project.
use crate::{
    adaptation::{
        Case, Core, Correction, Kind, Message, Origin, Reaches, Rule, Scope, Status, Verdict,
        meant, mistaken, restated,
    },
    host::{Conversation, Host, Judges, Said, Store},
    judge::CANDIDATE_LIMIT,
    log::{ATTEMPTS, BUSY, Log, Row, record},
    speech,
    voice::{Rules, Voice},
    wording,
};
use psys_outlets::{
    BoxFuture,
    canon::{Basis, Event, Rule as Approved, RuleEnded, RuleScope, Terms},
    outlets::{Cx, Heard, HeardIn, Outlet, Plug, PlugError},
    stream::Scope as Stream,
};
use psys_types::{Cancel, Note, Owner, Record, Seen, SessionKey, SourceRef};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

const CORRECTION: &str = "pieria_correction";
/// A decision about a rule that the person has not approved. An approved one
/// and its end are canonical records.
const RULE: &str = "pieria_rule";
const CASE: &str = "pieria_case";
const ADVICE: &str = "pieria_advice";
/// A switch to a kind of work that the person said was wrong.
const SWITCH: &str = "pieria_switch";
/// Marks a message whose correction the person withdrew.
const DROPPED: &str = "pieria_dropped";
/// Marks a message whose preference was offered as a rule. It is asked once.
const ASKED: &str = "pieria_asked";
/// How far a question about a rule has come.
const OFFER: &str = "pieria_offer";
/// Names the notes about corrections.
pub const NOTE: &str = "pieria.corrections";
/// The person's rules about how the agent speaks. They bind like any other.
pub const TONE: &str = "pieria.tone";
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
/// A longer sentence is no request about the agent's conduct.
const SENTENCE: usize = 300;
/// A question the agent does not put to the person is dropped after this many
/// messages.
const OFFERS: u8 = 3;
const ASK: &str = "Ask the person once, at a fitting moment in this answer, whether to keep this as a standing rule. Quote it word for word inside one yes or no question. It is no rule yet, so do not follow or announce it as one";
const ASK_WHICH: &str = "Two requests from the person may not both hold. Ask once, at a fitting moment in this answer, which one holds. Quote both word for word with their numbers";
const DAMAGED: &str = "Correction records are damaged.";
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
    /// Counts the approved wordings of this rule. Absent before an approval.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<u32>,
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
    pub heard: Heeded,
}

/// What the engine made of the conversation without any command.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Heeded {
    /// Messages read since this process opened the conversation.
    pub messages: u64,
    /// Standing corrections taken from a message, also in earlier conversations.
    pub corrections: u64,
    /// Messages that no judge has read yet.
    pub waiting: u64,
}

/// Something the person likes that keeps coming back, as the memory module
/// reports it. It stays a memory. Lachesis only asks once whether to make it a
/// rule.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Taste {
    pub text: String,
    /// The separate messages that said it.
    pub from: Vec<SourceRef>,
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
    /// Taken from the conversation without a command and without a word that it
    /// lasts. It holds in its own case, like a first correction by command.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    noticed: bool,
    /// A command that classified a correction the person said would last.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    lasting: bool,
    /// The only project it holds in. Tone has none, and neither has a row of an
    /// earlier version, which holds wherever it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    project: Option<String>,
    /// Kept in the stream that the agents of a project share.
    #[serde(skip)]
    shared: bool,
}

impl SavedCorrection {
    /// Only a lasting request is ever heard without a command.
    fn lasts(&self) -> bool {
        self.heard || self.lasting
    }
}

/// What a message made of the agent's question about a rule.
enum Answer {
    /// There was no such question, or the message picked none of its two rules.
    Unasked,
    Decided,
    /// It may still answer the question about this rule.
    Unclear(String),
}

/// How a correction came to be kept.
#[derive(Clone, Copy, PartialEq, Eq)]
enum By {
    Command {
        lasting: bool,
    },
    /// The person said in the conversation that it lasts.
    Lasting,
    /// The person only said it in the conversation.
    Noticed,
}

/// A message that a judge has yet to read, and the case it was said in.
#[derive(Clone)]
struct Unread {
    source: SourceRef,
    sentences: Vec<String>,
    place: Place,
    /// The rule that the agent had just asked about.
    offered: Option<String>,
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
    /// Its own words, once it was offered from a taste or approved. A row of an
    /// earlier version leans on its corrections alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    words: Option<Words>,
}

impl SavedRule {
    /// The rule in an approved record of this version.
    fn of(rule: Approved, person: &str) -> Result<Self, &'static str> {
        let Approved {
            id,
            version,
            text,
            held,
            terms,
            ..
        } = rule;
        let terms = terms.unwrap_or_else(|| Terms {
            recipient: person.into(),
            home: person.into(),
            task: "conversation".into(),
            kind: kind_name(Kind::Ambiguous),
            project: None,
        });
        let kind = serde_json::from_value(terms.kind.into()).map_err(|_| DAMAGED)?;
        Ok(Self {
            rule: id,
            recipient: terms.recipient,
            standing: if held {
                Standing::Conflict
            } else {
                Standing::Approved
            },
            words: Some(Words {
                task: terms.task,
                home: terms.home,
                kind,
                text,
                version: u32::try_from(version).map_err(|_| DAMAGED)?,
                project: terms.project,
            }),
        })
    }

    /// The row of this decision. `ends` is the approved version that a
    /// withdrawal ends, and `shared` says that a project holds the rule.
    fn row(&self, ends: Option<u32>, shared: bool, basis: Option<&SourceRef>) -> Row {
        let held = match self.standing {
            Standing::Approved => Some(false),
            Standing::Conflict => Some(true),
            Standing::Noted | Standing::Withdrawn => None,
        };
        let approved = self.words.as_ref().filter(|words| words.version > 0);
        let row = match (held, approved, ends) {
            (Some(held), Some(words), _) => Row::event(&Event::Rule(Approved {
                id: self.rule.clone(),
                version: words.version.into(),
                scope: if shared {
                    RuleScope::Project
                } else {
                    RuleScope::Conversation
                },
                text: words.text.clone(),
                basis: basis.map(Basis::from).into_iter().collect(),
                held,
                terms: Some(Terms {
                    recipient: self.recipient.clone(),
                    home: words.home.clone(),
                    task: words.task.clone(),
                    kind: kind_name(words.kind),
                    project: words.project.clone(),
                }),
            })),
            (None, _, Some(version)) if self.standing == Standing::Withdrawn => {
                Row::event(&Event::RuleEnded(RuleEnded {
                    id: self.rule.clone(),
                    version: version.into(),
                    recipient: Some(self.recipient.clone()),
                }))
            }
            _ => Row::new(RULE, self),
        };
        basis.cloned().into_iter().fold(row, Row::based_on)
    }
}

fn kind_name(kind: Kind) -> String {
    let name = serde_json::to_value(kind).expect("a plain name");
    name.as_str().expect("a plain name").to_owned()
}

/// A question about a rule, beside the last message it was given with.
#[derive(Clone, Serialize, Deserialize)]
struct SavedOffer {
    rule: String,
    times: u8,
    beside: String,
    /// The conversation that asks. No other one asks as well or reads a yes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    session: Option<String>,
    /// The agent has asked, so nobody asks again.
    done: bool,
}

/// Which rule a message was offered as, so that withdrawing the rule also keeps
/// the taste behind it out of recall.
#[derive(Serialize, Deserialize)]
struct SavedAsked {
    rule: String,
}

/// How a decision words its rule.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Wording {
    /// As it stands.
    Kept,
    /// Fixed by an approval, if enough corrections still stand behind it.
    Approved,
    /// Fixed without counting corrections. An earlier version recorded the
    /// approval without words, or the person picked this rule over another.
    Settled,
}

/// An approved rule as an original of its own. It outlives the corrections
/// behind it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Words {
    task: String,
    /// The recipient it was made for.
    home: String,
    kind: Kind,
    text: String,
    /// Zero before the first approval.
    version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    project: Option<String>,
}

/// The current decision about a rule for one recipient, and its row.
#[derive(Clone)]
struct Decided {
    seq: u64,
    standing: Standing,
    words: Option<Words>,
    /// The messages an offered taste came from. An approved rule needs none.
    from: Vec<SourceRef>,
    shared: bool,
}

/// A judge's view of one proposed rule. It decides nothing.
#[derive(Serialize, Deserialize)]
struct SavedAdvice {
    rule: String,
    /// Names what it was asked about. See [`Book::basis`].
    basis: String,
    advice: Verdict,
    /// The rules it conflicts with.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    against: Vec<String>,
    /// Each project asks for itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    project: Option<String>,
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
type Decisions = BTreeMap<(String, String), Decided>;

#[derive(Default)]
struct Book {
    latest: u64,
    /// The last row of the stream that the project's agents share.
    shared: u64,
    case: Option<(u64, Place)>,
    /// See [`SavedCase::since`].
    since: Option<String>,
    corrections: Vec<(u64, SavedCorrection, SourceRef)>,
    /// The current decision per rule and recipient. Notes cite its row.
    standing: Decisions,
    /// Rules whose words stand without any correction, oldest first.
    alone: Vec<SavedCorrection>,
    /// Messages whose preference was already offered as a rule.
    asked: BTreeMap<String, (String, SourceRef)>,
    offers: BTreeMap<String, (u64, SavedOffer, bool)>,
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

/// What the person wrote themselves, sentence by sentence. Of a long message,
/// usually pasted, the two ends say what the person wants.
fn own_sentences(message: &str) -> Vec<String> {
    const ENDS: usize = 4;
    let own = message
        .lines()
        .filter(|line| !line.trim_start().starts_with('>'));
    let own: Vec<_> = own.collect();
    let flat = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut all: Vec<_> = speech::sentences(&own.join("\n"))
        .into_iter()
        .map(|(sentence, asks)| flat(&sentence) + if asks { "?" } else { "" })
        .filter(|sentence| sentence.chars().count() <= SENTENCE)
        .collect();
    if all.len() > 2 * ENDS {
        all.drain(ENDS..all.len() - ENDS);
    }
    all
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

/// Where the records of this conversation belong. Without one, everything
/// stays with the session's own agent and holds wherever it works.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reach {
    /// The agent that owns its tone and its unclear requests. Two agents that
    /// share a session owner need separate ones.
    pub agent: Owner,
    /// The project of this conversation, by a stable name without its path.
    /// Every agent of the same product and person that works in it shares its
    /// work rules.
    pub project: Option<String>,
}

/// The corrections of one conversation, kept in the core's seat.
pub struct Habits {
    log: Log,
    /// The stream that the agents of this project share.
    shared: Option<Log>,
    /// Where an earlier version kept that stream.
    older: Option<Owner>,
    project: Option<String>,
    talk: Arc<dyn Conversation>,
    key: SessionKey,
    repetitions: usize,
    judges: Arc<dyn Judges>,
    learners: Vec<Box<dyn Learner>>,
    /// What the learners prepared for the next message, and for which place.
    hints: Mutex<Option<(Place, Vec<Hint>)>>,
    review: Review,
    /// The latest messages that no judge has read. A restart loses them, and
    /// then only their plain wordings counted.
    unread: Mutex<Vec<Unread>>,
    /// How many messages this process has read.
    messages: AtomicU64,
    /// Pairs a judge has compared in this process. A switch is its message
    /// and its kind.
    compared: Mutex<BTreeSet<(String, String)>>,
    /// Whether this conversation began as a copy of another.
    forked: AtomicBool,
    /// Messages whose requests are kept for good here, as of the last read.
    kept: Mutex<BTreeSet<String>>,
    /// Messages whose requests the person withdrew, as of the last read.
    gone: Mutex<BTreeSet<String>>,
}

/// A plug of another engine that asks [`Habits::withdrew`]. It answers from the
/// current decisions, also right after another process changed them.
pub struct Fresh<P> {
    pub rules: Arc<Habits>,
    pub plug: P,
}

impl<O: Outlet, P: Plug<O>> Plug<O> for Fresh<P> {
    fn name(&self) -> &str {
        self.plug.name()
    }

    fn at<'a>(&'a self, input: &'a O::In, cx: &'a Cx) -> BoxFuture<'a, Result<O::Out, PlugError>> {
        Box::pin(async move {
            let fresh = self.rules.refresh().await;
            fresh.map_err(|cause| PlugError(cause.into()))?;
            self.plug.at(input, cx).await
        })
    }
}

/// Whether the text puts this wording into a question, or right behind one.
fn asks_about(text: &str, wording: &str) -> bool {
    const CLOSE: [char; 7] = ['"', '\'', '\u{201d}', '\u{2019}', '」', '』', '`'];
    const OPEN: [char; 11] = [
        '"', '\'', '\u{201c}', '\u{2018}', '「', '『', '`', ':', '-', '*', ' ',
    ];
    text.match_indices(wording).any(|(at, _)| {
        let before = text[..at].trim_end_matches(OPEN);
        let rest = &text[at + wording.len()..];
        // A full stop inside the quotation ends no sentence of the agent.
        let inside = rest.trim_start_matches(['.', '!']);
        let rest = if inside.starts_with(CLOSE) {
            inside
        } else {
            rest
        };
        let mut chars = rest.char_indices();
        let end = chars.find_map(|(i, c)| match c {
            '?' | '？' => Some(true),
            '.' | '!' | '。' | '！' => {
                let next = rest[i + c.len_utf8()..].chars().next();
                next.is_none_or(|n| !n.is_alphanumeric()).then_some(false)
            }
            _ => None,
        });
        end == Some(true) || before.ends_with(['?', '？'])
    })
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
            shared: None,
            older: None,
            project: None,
            talk,
            key,
            repetitions,
            judges,
            learners: vec![],
            hints: Mutex::default(),
            review: Review::default(),
            unread: Mutex::default(),
            messages: AtomicU64::new(0),
            compared: Mutex::default(),
            forked: AtomicBool::new(false),
            kept: Mutex::default(),
            gone: Mutex::default(),
        }
    }

    /// Say which agent and project this conversation belongs to. Call it before
    /// [`Habits::open`].
    pub fn with_reach(mut self, reach: Reach) -> Self {
        let Reach { agent, project } = reach;
        self.older = project.as_ref().and_then(|project| {
            let name = format!("project/{project}");
            Owner::new(agent.product(), agent.person(), &name)
        });
        self.shared = project.as_ref().and_then(|project| {
            let stream = Stream::Project { project };
            let owner = stream.owner(agent.product(), agent.person())?;
            Some(Log {
                owner,
                ..self.log.clone()
            })
        });
        self.log.owner = agent;
        self.project = project;
        self
    }

    /// Which stream a correction of this kind goes to, and the only project it
    /// holds in.
    fn belongs(&self, kind: Kind) -> (bool, Option<String>) {
        match kind {
            Kind::Tone | Kind::Greeting | Kind::Personal => (false, None),
            Kind::Method if self.shared.is_some() => (true, self.project.clone()),
            Kind::Method | Kind::Promise | Kind::Ambiguous => (false, self.project.clone()),
        }
    }

    async fn write(
        &self,
        book: &Book,
        shared: bool,
        rows: Vec<Row>,
    ) -> Result<Option<Vec<u64>>, &'static str> {
        match &self.shared {
            Some(log) if shared => log.append(book.shared, rows).await,
            _ => self.log.append(book.latest, rows).await,
        }
    }

    /// Whether the person withdrew the request in this message here. Another
    /// engine that remembers the message must not bring it back. Call it after
    /// [`Habits::open`].
    pub fn withdrew(&self, message: &SourceRef) -> bool {
        lock(&self.gone).contains(&message.id)
    }

    /// Read again what [`Habits::withdrew`] tells, since another process may have
    /// changed it. [`Fresh`] does so before another engine speaks.
    pub async fn refresh(&self) -> Result<(), &'static str> {
        self.load().await.map(drop)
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
        let read = self.log.read().await?;
        let mut book = Book {
            latest: read.latest,
            ..Book::default()
        };
        let mut rows: Vec<_> = read.rows.into_iter().map(|row| (row, false)).collect();
        if let Some(log) = &self.shared {
            let read = match &self.older {
                Some(older) => log.read_with(older).await?,
                None => log.read().await?,
            };
            book.shared = read.latest;
            rows.extend(read.rows.into_iter().map(|row| (row, true)));
            rows.sort_by_key(|(row, _)| row.seq);
        }
        // Another project's rows stay in the log and out of this conversation.
        let here = |project: &Option<String>| project.is_none() || *project == self.project;
        let mut elsewhere = vec![];
        let mut gone = BTreeSet::new();
        for (row, shared) in rows {
            let text = &row.proposal.body.0;
            match row.proposal.kind.as_str() {
                CORRECTION => {
                    let mut saved: SavedCorrection =
                        serde_json::from_str(text).map_err(|_| DAMAGED)?;
                    saved.shared = shared;
                    let [source] = row.proposal.made_from.as_slice() else {
                        return Err(DAMAGED);
                    };
                    let found = (row.seq, saved, source.clone());
                    if here(&found.1.project) {
                        book.corrections.push(found);
                    } else {
                        elsewhere.push(found);
                    }
                }
                RULE => {
                    let saved = serde_json::from_str(text).map_err(|_| DAMAGED)?;
                    book.decide(saved, &row, shared);
                }
                OFFER => {
                    let saved: SavedOffer = serde_json::from_str(text).map_err(|_| DAMAGED)?;
                    let old = book
                        .offers
                        .insert(saved.rule.clone(), (row.seq, saved, shared));
                    book.stale.extend(old.map(|(seq, ..)| seq));
                }
                ADVICE => {
                    let saved: SavedAdvice = serde_json::from_str(text).map_err(|_| DAMAGED)?;
                    if here(&saved.project) {
                        let old = book.advice.insert(saved.rule.clone(), (row.seq, saved));
                        book.stale.extend(old.map(|(seq, _)| seq));
                    }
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
                DROPPED => gone.extend(row.proposal.made_from.into_iter().map(|s| s.id)),
                ASKED => {
                    let saved: SavedAsked = serde_json::from_str(text).map_err(|_| DAMAGED)?;
                    let from = row.proposal.made_from.into_iter();
                    let from = from.map(|s| (s.id.clone(), (saved.rule.clone(), s)));
                    book.asked.extend(from);
                }
                kind => {
                    let person = self.key.owner.person();
                    let saved = match Event::read(kind, &row.proposal.body).transpose() {
                        Ok(Some(Event::Rule(rule))) => SavedRule::of(rule, person)?,
                        Ok(Some(Event::RuleEnded(end))) => SavedRule {
                            rule: end.id,
                            recipient: end.recipient.unwrap_or_else(|| person.into()),
                            standing: Standing::Withdrawn,
                            words: None,
                        },
                        Ok(_) => continue,
                        Err(_) => return Err(DAMAGED),
                    };
                    book.decide(saved, &row, shared);
                }
            }
        }
        let Book {
            corrections,
            standing,
            stale,
            alone,
            ..
        } = &mut book;
        // A correction and its first decision row are saved together.
        let decision = |c: &SavedCorrection| {
            let home = (c.rule.clone(), c.place.recipient.clone());
            standing.get(&home).map(|decided| decided.standing)
        };
        for some in [&mut *corrections, &mut elsewhere] {
            some.retain(|(seq, c, _)| {
                let stands = decision(c).is_some_and(|s| s != Standing::Withdrawn);
                if !stands {
                    stale.push(*seq);
                }
                stands
            });
        }
        let decided = |c: &SavedCorrection| decision(c).is_some_and(|s| s != Standing::Noted);
        let ours = corrections.iter().chain(&elsewhere);
        let ours = ours.filter(|(_, c, _)| c.lasts() || decided(c));
        let mut kept = gone.clone();
        kept.extend(ours.map(|(_, _, from)| from.id.clone()));
        // The person may have asked again for what they once withdrew.
        gone.retain(|id| !corrections.iter().any(|(_, _, from)| from.id == *id));
        *lock(&self.kept) = kept;
        *lock(&self.gone) = gone;
        let backed: BTreeSet<_> = corrections.iter().map(|(_, c, _)| &c.rule).collect();
        for ((rule, to), decided) in standing.iter() {
            if let Some(words) = &decided.words
                && decided.standing != Standing::Withdrawn
                && *to == words.home
                && here(&words.project)
                && !backed.contains(rule)
            {
                alone.push(SavedCorrection {
                    rule: rule.clone(),
                    place: Place {
                        task: words.task.clone(),
                        // It belongs to no single case.
                        case: String::new(),
                        recipient: words.home.clone(),
                    },
                    kind: words.kind,
                    origin: Origin::Direct,
                    change: words.text.clone(),
                    heard: false,
                    noticed: false,
                    lasting: false,
                    project: words.project.clone(),
                    shared: decided.shared,
                });
            }
        }
        let advice = &mut book.advice;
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
        self.keep_approved().await?;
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

    /// Give each approval of an earlier version its own words, so that it
    /// outlives the messages behind it.
    async fn keep_approved(&self) -> Result<(), &'static str> {
        let book = self.load().await?;
        for (at, decided) in &book.standing {
            if decided.standing == Standing::Approved
                && decided.words.is_none()
                && let Some(rule) = book.rule(&at.0)
                && rule.place.recipient == at.1
            {
                let at = (rule.rule.clone(), at.1.clone());
                self.stand(&at, Standing::Approved, Wording::Settled)
                    .await?;
            }
        }
        Ok(())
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

    /// Read the person's message before the model does. Only their words count.
    /// Returns whether the message changed what is kept.
    ///
    /// A plain "From now on, use commas" or a plain yes to the agent's question
    /// holds at once. What else the message means is for [`Habits::after_turn`].
    pub async fn hear(&self, source: SourceRef, message: &str) -> Result<bool, &'static str> {
        self.messages.fetch_add(1, Ordering::Relaxed);
        let answer = self.consent(message).await?;
        let lasts = speech::correction(message);
        if lasts {
            let change = speech::lasting(message);
            self.take(source.clone(), &change, By::Lasting).await?;
        }
        let offered = match answer {
            Answer::Decided => return Ok(true),
            Answer::Unclear(rule) => Some(rule),
            Answer::Unasked => None,
        };
        self.leave(source, message, offered).await?;
        Ok(lasts)
    }

    /// Leave the message for the judge, unless it can hold no correction.
    async fn leave(
        &self,
        source: SourceRef,
        message: &str,
        offered: Option<String>,
    ) -> Result<(), &'static str> {
        let intent = speech::intent(message);
        if speech::once(message) || matches!(intent, speech::Intent::Stop | speech::Intent::Quiet) {
            return Ok(());
        }
        let sentences = own_sentences(message);
        let clean = |text: &String| self.log.host.permitted(text).as_ref() == Some(text);
        if sentences.is_empty() || !sentences.iter().all(clean) {
            return Ok(());
        }
        let Some((_, place)) = self.load().await?.case else {
            return Ok(());
        };
        let mut unread = lock(&self.unread);
        if unread.iter().all(|one| one.source != source) {
            unread.push(Unread {
                source,
                sentences,
                place,
                offered,
            });
        }
        Ok(())
    }

    /// The person corrected what another engine remembered from `message`. A
    /// rule from the same words, such as "always use pnpm", would contradict
    /// the correction, so it ends. `old` is the remembered part.
    pub async fn corrected(&self, message: &str, old: &str) -> Result<(), &'static str> {
        let flat = |text: &str| -> String {
            let text = text.chars().filter(|c| c.is_alphanumeric());
            text.flat_map(char::to_lowercase).collect()
        };
        let old = flat(old);
        if old.is_empty() {
            return Ok(());
        }
        let book = self.load().await?;
        let mut ends = BTreeSet::new();
        for (_, c, from) in &book.corrections {
            let change = flat(&c.change);
            if from.id == message && (change.contains(&old) || old.contains(&change)) {
                ends.insert(c.rule.clone());
            }
        }
        for rule in ends {
            self.decide(&rule, Decision::Withdraw, None).await?;
        }
        Ok(())
    }

    /// Keep these words of the person from their message.
    async fn take(&self, source: SourceRef, words: &str, by: By) -> Result<(), &'static str> {
        let change = self.checked(words, 500)?;
        let kind = if speech::tone(&change) {
            Kind::Tone
        } else {
            Kind::Ambiguous
        };
        self.save(source, change, (kind, Origin::Direct), by).await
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
        self.save(
            source.clone(),
            change,
            (kind, origin),
            By::Command { lasting },
        )
        .await?;
        let book = self.load().await?;
        for (seq, c, from) in &book.corrections {
            if (c.heard || c.noticed) && from.id == source.id {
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
        by: By,
    ) -> Result<(), &'static str> {
        let wording = wording::key(&change);
        let (shared, project) = self.belongs(kind);
        let (heard, noticed) = (by == By::Lasting, by == By::Noticed);
        for _ in 0..ATTEMPTS {
            let book = self.load().await?;
            let (_, place) = book.case.as_ref().ok_or("Set the case first.")?;
            let same = book.corrections.iter().filter(|(_, c, _)| {
                c.place.task == place.task
                    && c.place.recipient == place.recipient
                    && c.kind == kind
                    && c.shared == shared
                    && (c.project.is_none() || c.project == project)
                    && wording::key(&c.change) == wording
            });
            if same.clone().any(|(_, c, from)| {
                c.place.case == place.case
                    && from.id == source.id
                    && (c.heard, c.noticed) == (heard, noticed)
            }) {
                return Ok(());
            }
            let known = same.map(|(_, c, _)| c.rule.clone()).next();
            // An approved rule may have outlived its corrections.
            let known = known.or_else(|| {
                let mut alone = book.alone.iter().filter(|c| {
                    c.place.task == place.task
                        && c.place.recipient == place.recipient
                        && c.kind == kind
                        && c.shared == shared
                        && wording::key(&c.change) == wording
                });
                alone.next().map(|c| c.rule.clone())
            });
            let rule = known.unwrap_or_else(|| {
                // Never derive the name from the text, which can be forgotten.
                let seed = format!("{}/{}", source.id, book.latest.max(book.shared));
                base16ct::lower::encode_string(&Sha256::digest(seed))[..8].into()
            });
            let row = SavedCorrection {
                rule: rule.clone(),
                place: place.clone(),
                kind,
                origin,
                change: change.clone(),
                heard,
                noticed,
                lasting: by == (By::Command { lasting: true }),
                project: project.clone(),
                shared,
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
                        words: None,
                    },
                ));
            }
            if self.write(&book, shared, rows).await?.is_some() {
                return Ok(());
            }
        }
        Err(BUSY)
    }

    /// Learn from the latest corrections. Call it in the background after a
    /// turn, a correction or a decision. It reads what the latest messages meant,
    /// counts paraphrases together, asks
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
            self.read(cancel).await?;
            self.consolidate(cancel).await?;
            self.advise(cancel).await?;
            self.notice(cancel).await?;
            self.learn(cancel).await?;
        }
        Ok(())
    }

    /// Ask what the latest messages meant, oldest first. One without an answer
    /// is asked about again after a later turn.
    async fn read(&self, cancel: &Cancel) -> Result<(), &'static str> {
        let open = lock(&self.unread).clone();
        for one in open {
            let book = self.load().await?;
            let here = book.case.as_ref().is_some_and(|(_, at)| *at == one.place);
            // The person has moved on to another case or withdrawn the message.
            if here && !self.withdrew(&one.source) && !self.understand(&one, &book, cancel).await? {
                return Ok(());
            }
            lock(&self.unread).retain(|other| other.source != one.source);
        }
        Ok(())
    }

    /// Act on what one message meant. False if nobody could tell.
    async fn understand(
        &self,
        one: &Unread,
        book: &Book,
        cancel: &Cancel,
    ) -> Result<bool, &'static str> {
        let mut rules: Vec<_> = (book.rules())
            .filter(|rule| self.before(one, book, rule))
            .filter(|rule| {
                book.evaluate(&self.key, self.repetitions, &one.place, rule)
                    .apply
            })
            .collect();
        // The latest ones, if there are too many for one request.
        rules.drain(..rules.len().saturating_sub(CANDIDATE_LIMIT));
        let texts: Vec<_> = rules.iter().map(|rule| book.wording(rule)).collect();
        let offered = one.offered.as_ref().and_then(|name| book.rule(name));
        let message = Message {
            sentences: &one.sentences,
            rules: &texts,
            offered: offered.map(|rule| book.wording(rule)),
        };
        let cited = rules.iter().copied().chain(offered);
        let cited = cited.filter_map(|rule| Some(book.newest(rule)?.1.clone()));
        let sources: BTreeSet<_> = cited.chain([one.source.clone()]).collect();
        let (scope, outlet) = self.judges.snapshot(
            format!("heard/{}", self.key.name),
            sources.into_iter().collect(),
        );
        let min = self.judges.min_confidence();
        let found = meant(outlet.as_ref(), scope, &message, min, cancel).await;
        let Ok(Some(found)) = found else {
            return Ok(false);
        };
        // Judging took time. The person may have classified or withdrawn it.
        let book = self.load().await?;
        let here = book.case.as_ref().is_some_and(|(_, at)| *at == one.place);
        if !here || self.withdrew(&one.source) {
            return Ok(true);
        }
        if let Some(rule) = offered.filter(|rule| book.undecided(rule)) {
            let decision = match found.agrees {
                Some(true) => Some(Decision::Approve),
                // A taste goes back to being one. A correction holds in its case.
                Some(false) if book.newest(rule).is_none() => Some(Decision::Withdraw),
                _ => None,
            };
            if let Some(decision) = decision
                && let Err(cause) = self.decide(&rule.rule, decision, None).await
            {
                self.log.host.report(cause);
            }
        }
        let mut replaces = false;
        for (rule, _) in rules.iter().zip(&found.ends).filter(|(_, ends)| **ends) {
            // The person may have said it again while the judge was reading.
            if book.rule(&rule.rule).is_some() && self.before(one, &book, rule) {
                let approved = book.words(rule).is_some_and(|words| words.version > 0);
                replaces |= approved || book.lasts(rule);
                self.decide(&rule.rule, Decision::Withdraw, None).await?;
            }
        }
        let mine = |(_, _, from): &&(u64, SavedCorrection, SourceRef)| from.id == one.source.id;
        let plain = book.corrections.iter().find(mine);
        if plain.is_some_and(|(_, c, _)| !c.heard && !c.noticed) {
            // The person has classified it with a command.
            return Ok(true);
        }
        if plain.is_some() && found.sentences.contains(&None) {
            // Doubt takes nothing away from a plain wording.
            return Ok(true);
        }
        let asked = one.sentences.iter().zip(&found.sentences);
        let kept: Vec<_> = asked
            .filter(|(_, reaches)| matches!(reaches, Some(Reaches::Later | Reaches::Here)))
            .map(|(sentence, _)| sentence.as_str())
            .collect();
        let change = kept.join(". ");
        // What takes the place of a lasting rule lasts as well.
        let lasts = replaces || found.sentences.contains(&Some(Reaches::Later));
        if plain.is_some_and(|(_, c, _)| wording::key(&c.change) == wording::key(&change)) {
            return Ok(true);
        }
        if !change.is_empty() {
            let by = if lasts { By::Lasting } else { By::Noticed };
            if let Err(cause) = self.take(one.source.clone(), &change, by).await {
                let line = format!("a correction in the conversation was not kept ({cause})");
                self.log.host.report(&line);
                // The plain wording stays, since nothing took its place.
                return Ok(true);
            }
        }
        if let Some((seq, ..)) = plain {
            self.log.retire(*seq).await?;
        }
        Ok(true)
    }

    /// Whether the person last asked for this rule before the message `one`.
    /// Neither that message nor one that still waits behind it counts.
    fn before(&self, one: &Unread, book: &Book, rule: &SavedCorrection) -> bool {
        let Some((_, from)) = book.newest(rule) else {
            return true;
        };
        let unread = lock(&self.unread);
        let at = unread.iter().position(|other| other.source == one.source);
        let later = &unread[at.map_or(0, |at| at + 1)..];
        from.id != one.source.id && later.iter().all(|other| other.source.id != from.id)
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
                        && old.shared == rule.shared
                        && old.project == rule.project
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
                words: None,
            };
            rows.push(Row::new(RULE, &gone));
            if self.write(&book, new.shared, rows).await?.is_some() {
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
                asked.await.map(|found| {
                    let against = found.conflicts.into_iter().filter_map(|text| {
                        let other = book.rules().find(|c| book.wording(c) == text)?;
                        Some(other.rule.clone())
                    });
                    (found.verdict, against.collect(), found.answered)
                })
            };
            let Ok((advice, against, true)) = found else {
                continue;
            };
            let row = SavedAdvice {
                rule: rule.rule.clone(),
                basis,
                advice,
                against,
                project: self.project.clone(),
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
        let kept = |said: &SourceRef| {
            let mut saved = book.corrections.iter();
            saved.any(|(_, _, from)| from.id == said.id)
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
                    && !kept(&s.after.source)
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

    /// Commit the new decision before erasing the one it replaces. The words
    /// come from the rows it is written against.
    async fn stand(
        &self,
        at: &(String, String),
        standing: Standing,
        wording: Wording,
    ) -> Result<(), &'static str> {
        for _ in 0..ATTEMPTS {
            let book = self.load().await?;
            let Some(rule) = book.rule(&at.0) else {
                return Err("No such rule.");
            };
            let old = book.standing.get(at);
            let kept = old.and_then(|old| old.words.clone());
            // Count the cases alone, whatever was decided before. Words of its
            // own were repeated or approved before.
            if wording == Wording::Approved && kept.is_none() {
                let undecided = BTreeMap::new();
                let found = book.weigh(&undecided, &self.key, self.repetitions, &rule.place, rule);
                if !found.propose {
                    return Err("This correction has not been repeated in enough separate cases.");
                }
            }
            let kept_version = kept.as_ref().map(|words| words.version);
            let ruled = kept_version.is_some_and(|version| version > 0);
            let words = match wording {
                Wording::Kept => kept,
                Wording::Approved | Wording::Settled => Some(book.approved(rule)),
            };
            if old.is_some_and(|old| old.standing == standing && old.words == words) {
                return Ok(());
            }
            // An offered taste still belongs to its messages. An approved rule
            // is an original of its own.
            let from = old.map(|old| old.from.clone()).filter(|_| {
                standing != Standing::Withdrawn && words.as_ref().is_some_and(|w| w.version == 0)
            });
            let row = SavedRule {
                rule: at.0.clone(),
                recipient: at.1.clone(),
                standing,
                words: words.filter(|_| standing != Standing::Withdrawn),
            };
            // A message that is forgotten meanwhile gives no words.
            let newest = book.newest(rule).filter(|_| wording != Wording::Kept);
            let ends = kept_version.filter(|version| *version > 0);
            let row = row.row(ends, rule.shared, newest.map(|(_, source)| source));
            let mut rows = vec![from.into_iter().flatten().fold(row, Row::from)];
            if standing == Standing::Withdrawn {
                // The corrections are erased, but their messages stay.
                let gone = book
                    .corrections
                    .iter()
                    .filter(|(_, c, _)| c.rule == at.0 && c.place.recipient == at.1);
                let gone = gone.map(|(_, _, from)| from);
                // A taste that never became a rule stays a memory.
                let tastes = book
                    .asked
                    .values()
                    .filter(|(name, _)| ruled && *name == at.0);
                let gone = gone.chain(tastes.map(|(_, from)| from));
                rows.extend(gone.map(|from| Row::new(DROPPED, &()).from(from.clone())));
            }
            if self.write(&book, rule.shared, rows).await?.is_some() {
                if let Some(old) = old {
                    self.log.retire(old.seq).await?;
                }
                return Ok(());
            }
        }
        Err(BUSY)
    }

    /// Offer what the person likes and keeps saying as a rule, once. The memory
    /// engine counts, and the person decides. Call it in the background.
    pub async fn offer(&self, tastes: &[Taste]) -> Result<(), &'static str> {
        for taste in tastes {
            let Ok(text) = self.checked(&taste.text, 500) else {
                continue;
            };
            if text.is_empty() || taste.from.is_empty() || speech::once(&text) {
                continue;
            }
            let kind = if speech::tone(&text) {
                Kind::Tone
            } else {
                Kind::Ambiguous
            };
            let (shared, project) = self.belongs(kind);
            for _ in 0..ATTEMPTS {
                let book = self.settled().await?;
                let (_, place) = book.case.as_ref().ok_or("Set the case first.")?;
                let same = wording::key(&text);
                if taste.from.iter().any(|s| book.asked.contains_key(&s.id))
                    || book.rules().any(|c| wording::key(book.wording(c)) == same)
                {
                    break;
                }
                let seed = format!("{}/{}", taste.from[0].id, book.latest);
                let row = SavedRule {
                    rule: base16ct::lower::encode_string(&Sha256::digest(seed))[..8].into(),
                    recipient: place.recipient.clone(),
                    standing: Standing::Noted,
                    words: Some(Words {
                        task: place.task.clone(),
                        home: place.recipient.clone(),
                        kind,
                        text: text.clone(),
                        version: 0,
                        project: project.clone(),
                    }),
                };
                let asked = SavedAsked {
                    rule: row.rule.clone(),
                };
                let row = taste
                    .from
                    .iter()
                    .cloned()
                    .fold(Row::new(RULE, &row), Row::from);
                let from = taste.from.iter().cloned();
                let asked = from.map(|source| Row::new(ASKED, &asked).from(source));
                let rows = [row].into_iter().chain(asked).collect();
                if self.write(&book, shared, rows).await?.is_some() {
                    break;
                }
            }
        }
        Ok(())
    }

    /// Read the person's answer to a question about a rule. It counts only if
    /// the agent's last answer asked about the quoted rule here. Any other reply
    /// is left to the judge, and nobody asks again.
    async fn consent(&self, message: &str) -> Result<Answer, &'static str> {
        let flat = |text: &str| -> String {
            let words: Vec<_> = text.split_whitespace().collect();
            words.join(" ").to_lowercase()
        };
        let book = self.load().await?;
        let here = |offer: &SavedOffer| offer.session.as_ref() == Some(&self.key.name);
        let open = book.offers.values();
        let mut open = open.filter(|(_, offer, _)| !offer.done && here(offer));
        if open.clone().next().is_none() {
            return Ok(Answer::Unasked);
        }
        let asked = self.talk.answered();
        let asked = asked.map_err(|_| "Cannot read this conversation.")?;
        let asked = flat(&asked.unwrap_or_default());
        let quoted = open.find_map(|(_, offer, _)| {
            let rule = book.rule(&offer.rule)?;
            let wording = flat(book.wording(rule));
            let quoted = match book.rival(rule) {
                Some(other) => {
                    asked.contains(['?', '？'])
                        && asked.contains(&wording)
                        && asked.contains(&flat(book.wording(other)))
                }
                None => asks_about(&asked, &wording),
            };
            quoted.then_some((offer, rule))
        });
        let Some((offer, rule)) = quoted else {
            return Ok(Answer::Unasked);
        };
        let done = SavedOffer {
            done: true,
            ..offer.clone()
        };
        self.offered(&done).await?;
        if let Some(other) = book.rival(rule) {
            let Some(first) = speech::first(message) else {
                return Ok(Answer::Unasked);
            };
            let (winner, loser) = if first { (rule, other) } else { (other, rule) };
            // The pick approves it. Until now it may have held in its own case
            // only, and then a new conversation would follow neither.
            let at = (winner.rule.clone(), winner.place.recipient.clone());
            let held = book.standing.get(&at).map(|old| old.standing);
            if held != Some(Standing::Approved) {
                self.stand(&at, Standing::Approved, Wording::Settled)
                    .await?;
            }
            self.decide(&loser.rule, Decision::Suspend, None).await?;
            return Ok(Answer::Decided);
        }
        match speech::yes(message) {
            Some(true) => self.decide(&rule.rule, Decision::Approve, None).await?,
            // A taste goes back to being one. A correction holds in its case.
            Some(false) if book.newest(rule).is_none() => {
                self.decide(&rule.rule, Decision::Withdraw, None).await?
            }
            Some(false) => return Ok(Answer::Decided),
            None => return Ok(Answer::Unclear(rule.rule.clone())),
        };
        Ok(Answer::Decided)
    }

    /// Record how far a question has come, unless the rule is gone or another
    /// session has moved it on.
    async fn offered(&self, offer: &SavedOffer) -> Result<Option<u64>, &'static str> {
        for _ in 0..ATTEMPTS {
            let book = self.load().await?;
            let Some(rule) = book.rule(&offer.rule) else {
                return Ok(None);
            };
            let old = book.offers.get(&offer.rule);
            if old.is_some_and(|(_, old, _)| old.done || old.times > offer.times) {
                return Ok(None);
            }
            let row = vec![Row::new(OFFER, offer)];
            if let Some(seqs) = self.write(&book, rule.shared, row).await? {
                if let Some((seq, ..)) = old {
                    self.log.retire(*seq).await?;
                }
                return Ok(seqs.first().copied());
            }
        }
        Err(BUSY)
    }

    /// The one question the agent may put to the person beside this message.
    async fn question(&self, book: &Book) -> Result<Option<(Note, Kind)>, String> {
        // Never open a conversation with it, or ask where no answer can be read.
        if self.talk.answered()?.is_none() {
            return Ok(None);
        }
        let Some(beside) = self.talk.latest()? else {
            return Ok(None);
        };
        let Some((case, place)) = &book.case else {
            return Ok(None);
        };
        let open = |rule: &&SavedCorrection| {
            let asked = book.offers.get(&rule.rule);
            let offered = book.newest(rule).is_none();
            let left = asked.is_none_or(|(_, offer, _)| {
                !offer.done
                    && offer.session.as_ref() == Some(&self.key.name)
                    && (offer.times < OFFERS || offer.beside == beside.id)
            });
            left && book.undecided(rule)
                && rule.place.recipient == place.recipient
                && (offered
                    || book
                        .evaluate(&self.key, self.repetitions, &rule.place, rule)
                        .propose)
        };
        let Some(rule) = book.rules().find(open) else {
            return Ok(None);
        };
        let row = match book.offers.get(&rule.rule) {
            Some((seq, offer, _)) if offer.beside == beside.id => Some(*seq),
            old => {
                let offer = SavedOffer {
                    rule: rule.rule.clone(),
                    times: old.map_or(0, |(_, offer, _)| offer.times) + 1,
                    beside: beside.id.clone(),
                    session: Some(self.key.name.clone()),
                    done: false,
                };
                self.offered(&offer).await?
            }
        };
        let Some(row) = row else {
            return Ok(None);
        };
        let text = match book.rival(rule) {
            Some(other) => format!(
                "{ASK_WHICH}: 1. {} 2. {}",
                book.wording(rule),
                book.wording(other)
            ),
            None => format!("{ASK}: {}", book.wording(rule)),
        };
        // It quotes the rule, so it leaves with the messages behind it.
        let mut from: Vec<_> = book
            .cited(rule)
            .chain([record(row), record(*case)])
            .collect();
        if let Some(other) = book.rival(rule) {
            from.extend(book.cited(other));
        }
        from.push(beside);
        let note = Note {
            text,
            from,
            seen: Seen::ModelOnly,
        };
        Ok(Some((note, rule.kind)))
    }

    pub async fn decide(
        &self,
        rule: &str,
        decision: Decision,
        recipient: Option<&str>,
    ) -> Result<Listing, &'static str> {
        let book = self.load().await?;
        let first = book.rule(rule).ok_or("No such rule.")?;
        let home = first.place.recipient.clone();
        let at = (
            rule.to_owned(),
            recipient.map_or(home.clone(), |r| r.trim().to_owned()),
        );
        let words = book.standing.get(&at).and_then(|old| old.words.as_ref());
        let (standing, wording) = match decision {
            Decision::Withdraw => {
                // Approvals for others lean on the rule, so they end first.
                let others = book.standing.iter().filter(|((name, to), old)| {
                    at.1 == home
                        && *name == at.0
                        && *to != home
                        && old.standing != Standing::Withdrawn
                });
                for (other, _) in others {
                    self.stand(other, Standing::Withdrawn, Wording::Kept)
                        .await?;
                }
                // Nothing applies from this row on, even if this process
                // stops before the corrections themselves are erased.
                self.stand(&at, Standing::Withdrawn, Wording::Kept).await?;
                self.settled().await?;
                return self.list().await;
            }
            Decision::Suspend => (Standing::Conflict, Wording::Kept),
            // The person approved it before the conflict.
            Decision::Resume if words.is_some_and(|w| w.version > 0) => {
                (Standing::Approved, Wording::Kept)
            }
            Decision::Resume => (Standing::Noted, Wording::Kept),
            Decision::Approve if at.1 == home => (Standing::Approved, Wording::Approved),
            Decision::Approve => {
                if first.kind != Kind::Method {
                    return Err("Only a method can be approved for someone else.");
                }
                let home = book.standing.get(&(at.0.clone(), home));
                if home.map(|home| home.standing) != Some(Standing::Approved) {
                    return Err("Approve the rule for its own recipient first.");
                }
                self.checked(&at.1, 100)?;
                // Its text stays in one place, with the rule itself.
                (Standing::Approved, Wording::Kept)
            }
        };
        self.stand(&at, standing, wording).await?;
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
                        .map(|decided| decided.standing)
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
                    version: book.words(c).map(|w| w.version).filter(|v| *v > 0),
                    advice: book
                        .advice
                        .get(&c.rule)
                        .filter(|_| state == State::Proposed)
                        .map(|(_, saved)| saved.advice),
                }
            })
            .collect();
        let taken = book
            .corrections
            .iter()
            .filter(|(_, c, _)| c.heard || c.noticed);
        let heard = Heeded {
            messages: self.messages.load(Ordering::Relaxed),
            corrections: taken.count() as u64,
            waiting: lock(&self.unread).len() as u64,
        };
        Ok(Listing {
            task: place.task,
            case: place.case,
            recipient: place.recipient,
            rules,
            heard,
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

    /// What work may read beside the latest message.
    pub async fn rules(&self) -> Result<Rules, String> {
        self.notes(false).await.map(Rules::new)
    }

    /// The corrections about the work that hold here, for a worker that does a part
    /// of it. Questions to the person and hints stay with the conversation.
    pub async fn held(&self) -> Result<Rules, String> {
        let book = self.settled().await?;
        let Some(here) = &book.case else {
            return Ok(Rules::default());
        };
        let beside = self.talk.latest()?;
        let mut notes = self.corrections(&book, here, false, beside.as_ref());
        notes.reverse();
        Ok(Rules::new(notes))
    }

    /// The rules that the person approved and that hold here, in their own words,
    /// for whoever looks at an answer that is already out. What was only said,
    /// proposed or noticed is left out. A note cites the approval, so it falls
    /// with it.
    pub async fn approved(&self) -> Result<Vec<Note>, String> {
        let book = self.settled().await?;
        let Some((_, place)) = &book.case else {
            return Ok(vec![]);
        };
        let mut said = BTreeSet::new();
        let mut notes = Vec::new();
        for rule in book.rules() {
            let own = book.words(rule).is_some_and(|words| words.version > 0);
            let holds = || {
                book.evaluate(&self.key, self.repetitions, place, rule)
                    .apply
            };
            let change = book.wording(rule);
            if own && holds() && said.insert(wording::key(change)) {
                notes.push(Note {
                    text: change.into(),
                    from: book.cited(rule).collect(),
                    seen: Seen::ModelOnly,
                });
            }
        }
        Ok(notes)
    }

    /// How the agent was asked to speak. No work reads it.
    pub async fn voice(&self) -> Result<Voice, String> {
        self.notes(true).await.map(Voice::new)
    }

    /// The corrections that hold here, the newest first.
    fn corrections(
        &self,
        book: &Book,
        (case, place): &(u64, Place),
        tone: bool,
        beside: Option<&SourceRef>,
    ) -> Vec<Note> {
        // Offer every correction with every message. One that is said once sinks
        // under later turns, and the model returns to its habit.
        let mut notes = Vec::new();
        let mut said = BTreeSet::new();
        let mut left = NOTE_CHARS;
        // Saying a correction again makes it the latest one.
        let mut rules: Vec<_> = book.rules().filter(|c| c.kind.speaks() == tone).collect();
        rules.sort_by_key(|rule| {
            let said = |(_, c, _): &(u64, SavedCorrection, SourceRef)| {
                c.rule == rule.rule && c.origin == Origin::Direct
            };
            book.corrections.iter().rposition(said)
        });
        // A note is recorded once. Citing the message it stands beside makes it
        // a new one there, without a word of difference for the model.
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
            // An approved rule stands on its own row, whatever is forgotten.
            let own = book.words(rule).is_some_and(|w| w.version > 0);
            let mut from = if own { vec![] } else { found.basis };
            // The note quotes the latest wording, so it falls with it too.
            let newest = book.newest(rule).filter(|_| !own);
            from.extend(newest.map(|(_, source)| source.clone()));
            from.sort();
            from.dedup();
            from.push(record(*case));
            for to in BTreeSet::from([&rule.place.recipient, &place.recipient]) {
                if let Some(decided) = book.standing.get(&(rule.rule.clone(), to.clone())) {
                    from.push(record(decided.seq));
                }
            }
            from.extend(beside.cloned());
            notes.push(Note {
                text,
                from,
                seen: Seen::ModelOnly,
            });
        }
        notes
    }

    async fn notes(&self, tone: bool) -> Result<Vec<Note>, String> {
        let book = self.settled().await?;
        let Some(here) = &book.case else {
            return Ok(vec![]);
        };
        let (case, place) = here;
        let beside = self.talk.latest()?;
        let mut notes = self.corrections(&book, here, tone, beside.as_ref());
        if let Some((note, kind)) = self.question(&book).await?
            && kind.speaks() == tone
        {
            // First in line, so that the rules that hold have the last word.
            notes.push(note);
        }
        if tone {
            notes.reverse();
            return Ok(notes);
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

/// Only the person's own session hears corrections as they are made. A delegated
/// worker gets its task and, if the host adds them, the ones in [`Habits::held`].
pub struct Corrections(pub Arc<Habits>);

/// The person's rules about how the agent speaks, beside each of their messages.
pub struct Tone(pub Arc<Habits>);

impl Plug<Heard> for Tone {
    fn name(&self) -> &str {
        TONE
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
            let voice = self.0.voice().await.map_err(PlugError)?;
            Ok(voice.into_notes())
        })
    }
}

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
            let rules = self.0.rules().await.map_err(PlugError)?;
            Ok(rules.into_notes())
        })
    }
}

impl Book {
    /// The latest decision about a rule replaces the one before.
    fn decide(&mut self, saved: SavedRule, row: &Record, shared: bool) {
        let decided = Decided {
            seq: row.seq,
            standing: saved.standing,
            words: saved.words,
            from: row.proposal.made_from.clone(),
            shared,
        };
        let old = self.standing.insert((saved.rule, saved.recipient), decided);
        self.stale.extend(old.map(|old| old.seq));
    }

    fn noticed(&self, to: &str, after: &SourceRef) -> bool {
        let mut saved = self.switches.iter();
        saved.any(|(_, s, from)| s.to == to && from.contains(after))
    }

    /// The latest words the person used for a rule. Older ones differ only in
    /// ways that do not change what they ask for.
    fn wording<'a>(&'a self, of: &'a SavedCorrection) -> &'a str {
        match self.words(of) {
            Some(words) if words.version > 0 => &words.text,
            _ => self.newest(of).map_or(&of.change, |(c, _)| &c.change),
        }
    }

    /// The rule's own words, if it was offered or approved.
    fn words(&self, of: &SavedCorrection) -> Option<&Words> {
        let home = (of.rule.clone(), of.place.recipient.clone());
        self.standing.get(&home)?.words.as_ref()
    }

    /// The words an approval fixes now, with the next version if they changed.
    fn approved(&self, of: &SavedCorrection) -> Words {
        let newest = self.newest(of).map_or(&of.change, |(c, _)| &c.change);
        let old = self.words(of);
        let version = old.map_or(0, |w| w.version);
        let same = version > 0 && old.is_some_and(|w| w.text == *newest);
        Words {
            task: of.place.task.clone(),
            home: of.place.recipient.clone(),
            kind: of.kind,
            text: newest.clone(),
            version: if same { version } else { version + 1 },
            project: of.project.clone(),
        }
    }

    /// The other rule that a judge found in conflict with this proposal.
    fn rival(&self, of: &SavedCorrection) -> Option<&SavedCorrection> {
        let (_, saved) = self.advice.get(&of.rule)?;
        let mut against = saved.against.iter().filter_map(|name| self.rule(name));
        against.find(|_| saved.advice == Verdict::Conflict)
    }

    /// What a note about this rule leaves with.
    fn cited(&self, of: &SavedCorrection) -> impl Iterator<Item = SourceRef> {
        let home = (of.rule.clone(), of.place.recipient.clone());
        let row = self.standing.get(&home).map(|decided| record(decided.seq));
        let own = self.words(of).is_some_and(|w| w.version > 0);
        let newest = self.newest(of).filter(|_| !own);
        row.into_iter().chain(newest.map(|(_, from)| from.clone()))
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
        decided.all(|(_, decided)| decided.standing == Standing::Noted)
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
                let decided = self.standing.get(&home)?;
                (decided.standing != Standing::Conflict).then_some(decided.seq)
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
            .chain(&self.alone)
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
        standing: &'a Decisions,
        key: &'a SessionKey,
    ) -> Vec<(Rule<'a>, Status)> {
        standing
            .iter()
            .filter_map(|((name, to), decided)| {
                let status = match decided.standing {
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
        standing: &Decisions,
        target: Rule<'_>,
        source: &SourceRef,
    ) -> Option<&str> {
        self.corrections.iter().find_map(|(_, c, from)| {
            let to = target.scope.recipient;
            let visible = c.place.recipient == to
                || standing
                    .get(&(c.rule.clone(), to.to_owned()))
                    .is_some_and(|decided| decided.standing == Standing::Approved);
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
        standing: &Decisions,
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
