// SPDX-License-Identifier: AGPL-3.0-only
//! The rebuildable views of Lachesis and Clotho. One reducer serves every
//! store, so a file seat in memory and PostgreSQL hold the same rows, and
//! dropping them loses nothing. Only the seat's ledger is canonical.
use crate::{
    At, BoxFuture, Owner,
    canon::{
        self, Aspect, Basis, Closeness, Ending, Event, Feeling, Mood, Reality, Register, Terms,
        Withdrawal, older,
    },
    commit::{Record, RecordReader, Unsure},
    stream::{self, EngineId, StreamKind},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet, btree_map::Entry},
    sync::{Mutex, PoisonError},
};

/// How far a view has read, in the seat's two sequences.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mark {
    pub record: u64,
    pub withdrawal: u64,
}

/// What a store applies at once.
#[derive(Clone, Debug)]
pub struct Batch {
    /// Forget every row of the owner first. A withdrawal reached the view.
    pub reset: bool,
    /// Standing records in seat order.
    pub records: Vec<Record>,
    pub mark: Mark,
}

/// The rows of one engine. Two engines never share a store, a transaction or a lock.
pub trait ProjectionStore: Send + Sync {
    fn engine(&self) -> EngineId;
    fn mark<'a>(&'a self, owner: &'a Owner) -> BoxFuture<'a, Result<Mark, Unsure>>;
    /// Apply the [`Changes`] of the records in one step. False without a change if
    /// the owner is no longer at `expected`.
    fn apply<'a>(
        &'a self,
        owner: &'a Owner,
        expected: Mark,
        batch: &'a Batch,
    ) -> BoxFuture<'a, Result<bool, Unsure>>;
    /// The rows of one section in key order.
    fn rows<'a>(
        &'a self,
        owner: &'a Owner,
        section: Section,
    ) -> BoxFuture<'a, Result<Vec<(String, Value)>, Unsure>>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Section {
    Rules,
    Levels,
    Address,
    Contacts,
    Persona,
    Setting,
    Space,
    Events,
}

impl Section {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Rules => "rules",
            Self::Levels => "levels",
            Self::Address => "address",
            Self::Contacts => "contacts",
            Self::Persona => "persona",
            Self::Setting => "setting",
            Self::Space => "space",
            Self::Events => "events",
        }
    }
}

// The fields of every row stand in the order of their names. Cargo may build
// `serde_json` to keep the order of keys, and two builds must still write the
// same row.

/// A rule as it stands.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StandingRule {
    pub approved_at: u64,
    /// It waits for the person, because it conflicts with another one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub held: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terms: Option<Terms>,
    /// `None` once the person ended it.
    pub text: Option<String>,
    pub version: u64,
}

/// How an observer addresses a target now.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Addressed {
    pub name: Option<String>,
    pub register: Option<Register>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub way: Option<Way>,
}

/// How an observer speaks to a target, as the last scene of the two left it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Way {
    pub basis: Vec<Basis>,
    /// The record that says it.
    pub record: u64,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpaceRow {
    /// Set while the space is stopped, and for good once it is forgotten.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended: Option<Ending>,
    pub reality: Reality,
    pub withdrawal: Withdrawal,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventRow {
    pub at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matter: Option<String>,
    pub reality: Reality,
    pub text: String,
}

fn row(value: impl Serialize) -> Value {
    serde_json::to_value(value).expect("a row of plain fields")
}

/// One spelling for a value whose keys an engine chose.
fn sorted(value: Value) -> Value {
    match value {
        Value::Object(fields) => {
            let mut fields: Vec<_> = fields.into_iter().collect();
            fields.sort_by(|a, b| a.0.cmp(&b.0));
            let fields = fields.into_iter().map(|(key, value)| (key, sorted(value)));
            Value::Object(fields.collect())
        }
        Value::Array(items) => Value::Array(items.into_iter().map(sorted).collect()),
        value => value,
    }
}

fn parse<T: DeserializeOwned>(value: &Value) -> Result<T, Unsure> {
    T::deserialize(value).map_err(|_| Unsure("unreadable projection row".into()))
}

fn feeling(which: Feeling) -> &'static str {
    match which {
        Feeling::Mood => "mood",
        Feeling::Closeness => "closeness",
    }
}

/// How the keys of an agent's own preferences and insights begin.
pub const TOPIC: &str = "preference/";
pub const OWN: &str = "own/";
pub const INSIGHT: &str = "insight/";
/// Among the events of a space, the matters that were stopped.
const ENDED: &str = "ended/";

/// The place of a row in a view.
pub type Slot = (Section, String);

/// The one row a record touches.
struct Touch {
    section: Section,
    key: String,
    event: Event,
    seq: u64,
    at: At,
}

/// `None` for a record no view holds.
fn touch(record: &Record) -> Result<Option<Touch>, Unsure> {
    let Some(event) = canon::read(record) else {
        return Ok(None);
    };
    let (_, event) = event.map_err(|_| Unsure(format!("unreadable record {}", record.seq)))?;
    // Every recipient has a decision of its own.
    let rule = |id: &str, recipient: Option<&str>| match recipient {
        Some(recipient) => format!("{id}/{recipient}"),
        None => id.to_owned(),
    };
    // Keys sort as text, and rows without a name keep the order of the seat.
    let order = || format!("{:020}", record.seq);
    let (section, key) = match &event {
        Event::Rule(new) => {
            let recipient = new.terms.as_ref().map(|terms| terms.recipient.as_str());
            (Section::Rules, rule(&new.id, recipient))
        }
        Event::RuleEnded(end) => (Section::Rules, rule(&end.id, end.recipient.as_deref())),
        Event::Shift(shift) => (Section::Levels, feeling(shift.feeling).into()),
        Event::Address(_) => (Section::Address, "address".into()),
        Event::Contact(contact) => (Section::Contacts, contact.id.clone()),
        Event::Growth(growth) => (
            Section::Persona,
            match growth.aspect {
                Aspect::Name => "name".into(),
                Aspect::Personality => "personality".into(),
                Aspect::Tone => "tone".into(),
                Aspect::Preference if growth.topic.is_empty() => {
                    format!("{OWN}{}", order())
                }
                Aspect::Preference => format!("{TOPIC}{}", growth.topic),
                Aspect::Insight => format!("{INSIGHT}{}", order()),
            },
        ),
        Event::LifeSetting(_) => (Section::Setting, "life_setting".into()),
        Event::SpaceOpened(_) => (Section::Space, "space".into()),
        Event::SpaceEvent(_) => (Section::Events, order()),
        Event::SpaceEnded(ended) => match &ended.matter {
            Some(matter) => (Section::Events, format!("{ENDED}{matter}")),
            None => (Section::Space, "space".into()),
        },
    };
    Ok(Some(Touch {
        section,
        key,
        event,
        seq: record.seq,
        at: record.proposal.at,
    }))
}

/// A row between two records of one batch.
enum Row {
    Rule(StandingRule),
    Mood(Mood),
    Closeness(Closeness),
    Address(Addressed),
    Space(SpaceRow),
    /// No later record looks inside.
    Whole(Value),
}

impl Row {
    fn stored(section: Section, key: &str, value: Value) -> Result<Self, Unsure> {
        Ok(match section {
            Section::Rules => Self::Rule(parse(&value)?),
            Section::Levels if key == feeling(Feeling::Mood) => Self::Mood(Mood::stored(&value)?),
            Section::Levels => Self::Closeness(Closeness::stored(&value)?),
            Section::Address => Self::Address(parse(&value)?),
            Section::Space if value.is_object() => Self::Space(parse(&value)?),
            _ => Self::Whole(value),
        })
    }

    fn value(self) -> Value {
        match self {
            Self::Rule(rule) => row(rule),
            Self::Mood(mood) => mood.row(),
            Self::Closeness(closeness) => closeness.row(),
            Self::Address(address) => row(address),
            Self::Space(space) => row(space),
            Self::Whole(value) => value,
        }
    }
}

/// What a batch does to the rows of one owner. It is worked out in memory, so a
/// store reads and writes each touched row once, however many records touch it.
pub struct Changes(Vec<Touch>);

impl Changes {
    /// # Errors
    /// A record of a later version. The view stops there and never guesses.
    pub fn of(records: &[Record]) -> Result<Self, Unsure> {
        let touches = records
            .iter()
            .filter_map(|record| touch(record).transpose());
        touches.collect::<Result<_, _>>().map(Self)
    }

    /// The rows that decide what comes after them. Hand them to [`Self::rows`]
    /// unless the batch resets the view.
    #[must_use]
    pub fn needs(&self) -> BTreeSet<(Section, &str)> {
        let looks_back = self.0.iter().filter(|touch| touch.event.looks_back());
        looks_back
            .map(|touch| (touch.section, touch.key.as_str()))
            .collect()
    }

    /// Every touched row after the batch, in key order. `before` gives the stored
    /// row. Nothing here reads a clock or asks a model.
    ///
    /// # Errors
    /// A stored row this version cannot read.
    pub fn rows(
        self,
        mut before: impl FnMut(Section, &str) -> Result<Option<Value>, Unsure>,
    ) -> Result<Vec<(Slot, Value)>, Unsure> {
        let mut rows = BTreeMap::<_, Option<Row>>::new();
        for touch in self.0 {
            let Touch {
                section,
                key,
                event,
                seq,
                at,
            } = touch;
            match rows.entry((section, key)) {
                Entry::Occupied(mut row) => {
                    let old = row.get_mut().take();
                    row.insert(Some(event.after(old, seq, at)));
                }
                Entry::Vacant(slot) => {
                    let old = if event.looks_back() {
                        before(section, &slot.key().1)?
                            .map(|value| Row::stored(section, &slot.key().1, value))
                            .transpose()?
                    } else {
                        None
                    };
                    slot.insert(Some(event.after(old, seq, at)));
                }
            }
        }
        let rows = rows.into_iter();
        Ok(rows
            .filter_map(|(slot, row)| Some((slot, row?.value())))
            .collect())
    }
}

impl Event {
    /// Whether the row before this record decides the row after it.
    fn looks_back(&self) -> bool {
        match self {
            Self::Rule(_)
            | Self::RuleEnded(_)
            | Self::Shift(_)
            | Self::Address(_)
            | Self::Contact(_)
            | Self::SpaceOpened(_)
            | Self::SpaceEnded(_) => true,
            Self::Growth(_) | Self::LifeSetting(_) | Self::SpaceEvent(_) => false,
        }
    }

    fn after(self, before: Option<Row>, seq: u64, at: At) -> Row {
        match (self, before) {
            (Self::Rule(rule), Some(Row::Rule(old))) if old.version > rule.version => {
                Row::Rule(old)
            }
            // The same version again only holds or releases it, and an ended one
            // stays ended.
            (Self::Rule(rule), Some(Row::Rule(old))) if old.version == rule.version => {
                Row::Rule(StandingRule {
                    held: rule.held && old.text.is_some(),
                    ..old
                })
            }
            (Self::Rule(rule), _) => Row::Rule(StandingRule {
                version: rule.version,
                text: Some(rule.text),
                approved_at: at.0,
                held: rule.held,
                terms: rule.terms,
            }),
            (Self::RuleEnded(end), Some(Row::Rule(old))) if old.version > end.version => {
                Row::Rule(old)
            }
            (Self::RuleEnded(end), _) => Row::Rule(StandingRule {
                version: end.version,
                text: None,
                approved_at: at.0,
                held: false,
                terms: None,
            }),
            (Self::Shift(shift), before) => match (shift.feeling, shift.shade, before) {
                (Feeling::Mood, shade, before) => {
                    let mut mood = match before {
                        Some(Row::Mood(mood)) => mood,
                        _ => Mood::default(),
                    };
                    // No seat admits a mood without a shade.
                    if let Some(shade) = shade {
                        mood.shift(shade, shift.steps, at, shift.decay);
                    }
                    Row::Mood(mood)
                }
                (Feeling::Closeness, _, before) => {
                    let mut closeness = match before {
                        Some(Row::Closeness(closeness)) => closeness,
                        _ => Closeness::default(),
                    };
                    closeness.shift(shift.steps, at, shift.decay);
                    Row::Closeness(closeness)
                }
            },
            (Self::Address(change), before) => {
                let mut address = match before {
                    Some(Row::Address(old)) => old,
                    _ => Addressed::default(),
                };
                if change.nameless || change.name.is_some() {
                    address.name = change.name;
                }
                address.register = change.register.or(address.register);
                if let Some(text) = change.way {
                    address.way = Some(Way {
                        basis: change.basis,
                        record: seq,
                        text,
                    });
                }
                Row::Address(address)
            }
            (Self::Growth(growth), _) => Row::Whole(Value::String(growth.text)),
            (Self::Contact(_), Some(first)) => first,
            (Self::Contact(_), None) => Row::Whole(Value::from(at.0)),
            (Self::LifeSetting(life), _) => Row::Whole(sorted(life.setting)),
            // The first opening fixes what the space is. A later one may only
            // change the policy.
            (Self::SpaceOpened(space), before) => {
                let before = match before {
                    Some(Row::Space(old)) => Some(old),
                    _ => None,
                };
                let ended = before.as_ref().and_then(|old| old.ended);
                Row::Space(SpaceRow {
                    ended: ended.filter(|how| *how == Ending::Forgotten),
                    reality: before.map_or(space.reality, |old| old.reality),
                    withdrawal: space.withdrawal,
                })
            }
            (Self::SpaceEnded(end), Some(Row::Space(old))) => Row::Space(SpaceRow {
                ended: match old.ended {
                    Some(Ending::Forgotten) => old.ended,
                    _ => Some(end.how),
                },
                ..old
            }),
            // Of a matter, or of a space whose opening is gone. Nothing reads what it was.
            (Self::SpaceEnded(_), _) => Row::Whole(Value::from(at.0)),
            (Self::SpaceEvent(event), _) => Row::Whole(row(EventRow {
                reality: event.reality,
                text: event.text,
                matter: event.matter,
                at: at.0,
            })),
        }
    }
}

/// A stream of the ledger that a view reads.
type Feed = (String, Owner);

/// Where the records of a view stand: in its own stream, and where an earlier
/// version or an engine with records of its own keeps them.
fn feeds(engine: EngineId, owner: &Owner) -> Vec<Feed> {
    let agent = owner.agent();
    let mut feeds = vec![(engine.name().to_owned(), owner.clone())];
    let mut add = |engine: &str, agent: &str| {
        let owner = Owner::new(owner.product(), owner.person(), agent);
        feeds.extend(owner.map(|owner| (engine.to_owned(), owner)));
    };
    match engine {
        EngineId::Atropos => {}
        EngineId::Lachesis => {
            let name = stream::LACHESIS;
            add(name, agent);
            match StreamKind::of(owner) {
                Some(StreamKind::Conversation) => {
                    add(name, &format!("{}{agent}", older::PERSONA));
                }
                Some(StreamKind::Relation) => {
                    if let Some((observer, _)) = stream::relation(agent) {
                        add(name, &format!("{}{observer}", older::PERSONA));
                    }
                }
                Some(StreamKind::Project) => {
                    if let Some(project) = agent.strip_prefix("@project:") {
                        add(name, &format!("{}{project}", older::PROJECT));
                    }
                }
                Some(StreamKind::Contact) => add(name, older::ROOM),
                Some(StreamKind::Space) | None => {}
            }
        }
        EngineId::Clotho => {
            if let Some(space) = agent.strip_prefix("@space:") {
                add(&format!("{}{space}", stream::SPACE), agent);
                if space == VILLAGE {
                    add(stream::WORLD, older::VILLAGE);
                }
            }
        }
    }
    feeds
}

/// The ID of the space in which World runs.
pub const VILLAGE: &str = "village";

/// Whether the view of `owner` holds this record. An older stream mixed what now
/// has streams of its own.
fn belongs(owner: &Owner, record: &Record) -> bool {
    match canon::read(record) {
        // Let the view stop at it.
        Some(Err(_)) => true,
        Some(Ok((toward, event))) => {
            let kind = StreamKind::of(owner);
            let target = stream::relation(owner.agent()).map(|(_, target)| target);
            kind.is_some_and(|kind| event.fits(kind))
                && toward.is_none_or(|toward| target == Some(toward.as_str()))
        }
        None => false,
    }
}

/// Everything that stands after `from`, in seat order, and the last number
/// read. Numbers are given out in the order of commits. So once no stream has
/// more after its own end, nothing below the highest one can still appear.
async fn gather(
    seat: &dyn RecordReader,
    engine: EngineId,
    owner: &Owner,
    from: u64,
) -> Result<(Vec<Record>, u64), Unsure> {
    let mut feeds: Vec<_> = feeds(engine, owner)
        .into_iter()
        .map(|feed| (feed, from))
        .collect();
    let mut records = Vec::new();
    loop {
        let mut quiet = true;
        for ((engine, stream), after) in &mut feeds {
            loop {
                let page = seat.read(engine, stream, *after, PAGE).await?;
                let count = page.len();
                let Some(last) = page.last() else { break };
                *after = last.seq;
                quiet = false;
                records.extend(page.into_iter().filter(|record| belongs(owner, record)));
                if count < PAGE {
                    break;
                }
            }
        }
        if quiet {
            break;
        }
    }
    records.sort_by_key(|record| record.seq);
    let last = feeds.iter().map(|(_, after)| *after).max();
    Ok((records, last.unwrap_or(from)))
}

const PAGE: usize = 256;
/// Another process can move the view while this one reads the seat.
const TRIES: usize = 8;

/// Bring one owner's view up to the seat. A dropped view is rebuilt whole.
///
/// # Errors
/// The seat or the store could not confirm, or a record cannot be read.
pub async fn sync(
    seat: &dyn RecordReader,
    store: &dyn ProjectionStore,
    owner: &Owner,
) -> Result<Mark, Unsure> {
    for _ in 0..TRIES {
        let from = store.mark(owner).await?;
        let mut to = from;
        let mut reset = false;
        // Withdrawals first. One that commits after this read is above the mark
        // and the next synchronization finds it.
        loop {
            let page = seat.fallen_since(to.withdrawal, PAGE).await?;
            for (cursor, source) in &page {
                to.withdrawal = *cursor;
                let seq = source.id.strip_prefix("record:");
                reset |= seq
                    .and_then(|seq| seq.parse::<u64>().ok())
                    .is_some_and(|seq| seq <= from.record);
            }
            if page.len() < PAGE {
                break;
            }
        }
        let after = if reset { 0 } else { from.record };
        let (records, after) = gather(seat, store.engine(), owner, after).await?;
        to.record = to.record.max(after);
        if to == from {
            return Ok(to);
        }
        // Pages come one by one. A source that fell in between may still stand in
        // an earlier page or in the view, so nothing newer may join it.
        if !seat.fallen_since(to.withdrawal, 1).await?.is_empty() {
            continue;
        }
        let batch = Batch {
            reset,
            records,
            mark: to,
        };
        if store.apply(owner, from, &batch).await? {
            return Ok(to);
        }
    }
    Err(Unsure("the projection kept changing".into()))
}

#[derive(Default)]
struct View {
    mark: Mark,
    rows: BTreeMap<Slot, Value>,
}

/// The view of a file seat. It lives as long as the process and is rebuilt from
/// the seat after that. Make one for each seat, because record numbers mean
/// nothing in another one.
pub struct MemoryProjection {
    engine: EngineId,
    views: Mutex<BTreeMap<Owner, View>>,
}

impl MemoryProjection {
    #[must_use]
    pub fn new(engine: EngineId) -> Self {
        Self {
            engine,
            views: Mutex::default(),
        }
    }

    fn views(&self) -> std::sync::MutexGuard<'_, BTreeMap<Owner, View>> {
        // `change` touches a view only after nothing can fail any more.
        self.views.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn change(&self, owner: &Owner, expected: Mark, batch: &Batch) -> Result<bool, Unsure> {
        let mut views = self.views();
        let old = views.get(owner);
        if old.map_or_else(Mark::default, |view| view.mark) != expected {
            return Ok(false);
        }
        let old = old.filter(|_| !batch.reset);
        let changed = Changes::of(&batch.records)?.rows(|section, key| {
            // A tuple key has no borrowed form.
            Ok(old.and_then(|view| view.rows.get(&(section, key.to_owned())).cloned()))
        })?;
        let view = views.entry(owner.clone()).or_default();
        if batch.reset {
            view.rows.clear();
        }
        view.rows.extend(changed);
        view.mark = batch.mark;
        Ok(true)
    }
}

impl ProjectionStore for MemoryProjection {
    fn engine(&self) -> EngineId {
        self.engine
    }

    fn mark<'a>(&'a self, owner: &'a Owner) -> BoxFuture<'a, Result<Mark, Unsure>> {
        let mark = self.views().get(owner).map(|view| view.mark);
        Box::pin(async move { Ok(mark.unwrap_or_default()) })
    }

    fn apply<'a>(
        &'a self,
        owner: &'a Owner,
        expected: Mark,
        batch: &'a Batch,
    ) -> BoxFuture<'a, Result<bool, Unsure>> {
        Box::pin(async move { self.change(owner, expected, batch) })
    }

    fn rows<'a>(
        &'a self,
        owner: &'a Owner,
        section: Section,
    ) -> BoxFuture<'a, Result<Vec<(String, Value)>, Unsure>> {
        let rows = self.views().get(owner).map(|view| {
            let from = view.rows.range((section, String::new())..);
            let mine = from.take_while(|((kind, _), _)| *kind == section);
            mine.map(|((_, key), value)| (key.clone(), value.clone()))
                .collect()
        });
        Box::pin(async move { Ok(rows.unwrap_or_default()) })
    }
}

/// The rules of one stream that hold now, by ID.
///
/// # Errors
/// The store could not answer.
pub async fn rules(
    store: &dyn ProjectionStore,
    owner: &Owner,
) -> Result<Vec<(String, StandingRule)>, Unsure> {
    let mut found = Vec::new();
    for (id, value) in store.rows(owner, Section::Rules).await? {
        let rule: StandingRule = parse(&value)?;
        if rule.text.is_some() && !rule.held {
            found.push((id, rule));
        }
    }
    Ok(found)
}

async fn level(
    store: &dyn ProjectionStore,
    owner: &Owner,
    which: Feeling,
) -> Result<Option<Value>, Unsure> {
    let rows = store.rows(owner, Section::Levels).await?;
    let mut rows = rows.into_iter();
    Ok(rows
        .find(|(key, _)| key == feeling(which))
        .map(|(_, value)| value))
}

/// The mood of an agent at `now`.
///
/// # Errors
/// The store could not answer.
pub async fn mood(store: &dyn ProjectionStore, owner: &Owner, now: At) -> Result<Mood, Unsure> {
    let row = level(store, owner, Feeling::Mood).await?;
    let mood = row.as_ref().map(Mood::stored).transpose()?;
    Ok(mood.unwrap_or_default().at(now))
}

/// How close the observer of a relation is to its target at `now`.
///
/// # Errors
/// The store could not answer.
pub async fn closeness(
    store: &dyn ProjectionStore,
    owner: &Owner,
    now: At,
) -> Result<Closeness, Unsure> {
    let row = level(store, owner, Feeling::Closeness).await?;
    let closeness = row.as_ref().map(Closeness::stored).transpose()?;
    Ok(closeness.unwrap_or_default().at(now))
}

/// # Errors
/// The store could not answer.
pub async fn address(store: &dyn ProjectionStore, owner: &Owner) -> Result<Addressed, Unsure> {
    let rows = store.rows(owner, Section::Address).await?;
    let found = rows.first().map(|(_, value)| parse(value)).transpose()?;
    Ok(found.unwrap_or_default())
}

/// How often anyone reached out first at or after `since`.
///
/// # Errors
/// The store could not answer.
pub async fn contacts(
    store: &dyn ProjectionStore,
    owner: &Owner,
    since: At,
) -> Result<usize, Unsure> {
    let mut count = 0;
    for (_, value) in store.rows(owner, Section::Contacts).await? {
        count += usize::from(parse::<u64>(&value)? >= since.0);
    }
    Ok(count)
}

/// What an agent became, by aspect. See [`TOPIC`], [`OWN`] and [`INSIGHT`].
///
/// # Errors
/// The store could not answer.
pub async fn persona(
    store: &dyn ProjectionStore,
    owner: &Owner,
) -> Result<BTreeMap<String, String>, Unsure> {
    let rows = store.rows(owner, Section::Persona).await?;
    rows.into_iter()
        .map(|(key, value)| Ok((key, parse(&value)?)))
        .collect()
}

/// # Errors
/// The store could not answer.
pub async fn life_setting(
    store: &dyn ProjectionStore,
    owner: &Owner,
) -> Result<Option<Value>, Unsure> {
    let mut rows = store.rows(owner, Section::Setting).await?;
    Ok(rows.pop().map(|(_, value)| value))
}

/// # Errors
/// The store could not answer.
pub async fn space(store: &dyn ProjectionStore, owner: &Owner) -> Result<Option<SpaceRow>, Unsure> {
    let rows = store.rows(owner, Section::Space).await?;
    rows.first()
        .filter(|(_, value)| value.is_object())
        .map(|(_, value)| parse(value))
        .transpose()
}

/// The events of one space in order, without those of a matter that was stopped.
///
/// # Errors
/// The store could not answer.
pub async fn events(store: &dyn ProjectionStore, owner: &Owner) -> Result<Vec<EventRow>, Unsure> {
    let rows = store.rows(owner, Section::Events).await?;
    let (ended, rows): (Vec<_>, Vec<_>) =
        (rows.iter()).partition(|(key, _)| key.starts_with(ENDED));
    let ended: BTreeSet<_> = ended.iter().map(|(key, _)| &key[ENDED.len()..]).collect();
    let rows = rows.into_iter().map(|(_, value)| parse::<EventRow>(value));
    let stands = |row: &EventRow| {
        let matter = row.matter.as_deref();
        matter.is_none_or(|matter| !ended.contains(matter))
    };
    rows.filter(|row| row.as_ref().map_or(true, stands))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_row_names_its_fields_in_order() {
        let rule = StandingRule {
            approved_at: 1,
            held: true,
            terms: None,
            text: None,
            version: 1,
        };
        let address = Addressed::default();
        let space = SpaceRow {
            ended: Some(Ending::Stopped),
            reality: Reality::Real,
            withdrawal: Withdrawal::Keep,
        };
        let event = EventRow {
            at: 1,
            matter: Some("move".into()),
            reality: Reality::Real,
            text: String::new(),
        };
        // Straight to text, as no map can sort the fields on the way.
        for (text, value) in [
            (serde_json::to_string(&rule), row(&rule)),
            (serde_json::to_string(&address), row(&address)),
            (serde_json::to_string(&space), row(&space)),
            (serde_json::to_string(&event), row(&event)),
        ] {
            assert_eq!(text.unwrap(), sorted(value).to_string());
        }
    }
}
