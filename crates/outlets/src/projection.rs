// SPDX-License-Identifier: AGPL-3.0-only
//! The rebuildable views of Lachesis and Clotho. One reducer serves every
//! store, so a file seat in memory and PostgreSQL hold the same rows, and
//! dropping them loses nothing. Only the seat's ledger is canonical.
use crate::{
    At, BoxFuture, Owner,
    canon::{Address, Aspect, Decay, Event, FULL, Feeling, Growth, Reality, Withdrawal},
    commit::{Record, RecordReader, Unsure},
    stream::EngineId,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::{
    collections::BTreeMap,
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
    /// Apply [`reduce`] to each record in one step. False without a change if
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

/// A rule as it stands.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StandingRule {
    pub version: u64,
    /// `None` once the person ended it.
    pub text: Option<String>,
    pub approved_at: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Level {
    pub level: i32,
    pub at: u64,
    pub decay: Decay,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpaceRow {
    pub reality: Reality,
    pub withdrawal: Withdrawal,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventRow {
    pub reality: Reality,
    pub text: String,
    pub at: u64,
}

fn row(value: impl Serialize) -> Value {
    serde_json::to_value(value).expect("a row of plain fields")
}

/// One spelling for one value. Cargo may build `serde_json` to keep the order of
/// keys, and two builds must still write the same row.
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

/// The one row a record touches.
pub struct Touch {
    pub section: Section,
    pub key: String,
    event: Event,
    at: At,
}

/// `None` for a record no view holds.
///
/// # Errors
/// A record of a later version. The view stops there and never guesses.
pub fn reduce(record: &Record) -> Result<Option<Touch>, Unsure> {
    let Some(event) = Event::read(&record.proposal.kind, &record.proposal.body) else {
        return Ok(None);
    };
    let event = event.map_err(|_| Unsure(format!("unreadable record {}", record.seq)))?;
    let (section, key) = match &event {
        Event::Rule(rule) => (Section::Rules, rule.id.clone()),
        Event::RuleEnded(end) => (Section::Rules, end.id.clone()),
        Event::Shift(shift) => (Section::Levels, feeling(shift.feeling).into()),
        Event::Address(_) => (Section::Address, "address".into()),
        Event::Contact(contact) => (Section::Contacts, contact.id.clone()),
        Event::Growth(growth) => (
            Section::Persona,
            match growth.aspect {
                Aspect::Name => "name".into(),
                Aspect::Personality => "personality".into(),
                Aspect::Tone => "tone".into(),
                Aspect::Preference => format!("preference/{}", growth.topic),
            },
        ),
        Event::LifeSetting(_) => (Section::Setting, "life_setting".into()),
        Event::SpaceOpened(_) => (Section::Space, "space".into()),
        // Keys sort as text, and events keep the order of the seat.
        Event::SpaceEvent(_) => (Section::Events, format!("{:020}", record.seq)),
    };
    Ok(Some(Touch {
        section,
        key,
        event,
        at: record.proposal.at,
    }))
}

impl Touch {
    /// The row after this record. Nothing here reads a clock or asks a model.
    ///
    /// # Errors
    /// A stored row this version cannot read.
    pub fn after(self, before: Option<&Value>) -> Result<Value, Unsure> {
        let at = self.at.0;
        Ok(sorted(match self.event {
            Event::Rule(rule) => {
                let newer = StandingRule {
                    version: rule.version,
                    text: Some(rule.text),
                    approved_at: at,
                };
                match before {
                    Some(old) if parse::<StandingRule>(old)?.version >= newer.version => {
                        old.clone()
                    }
                    _ => row(newer),
                }
            }
            Event::RuleEnded(end) => match before {
                Some(old) if parse::<StandingRule>(old)?.version > end.version => old.clone(),
                _ => row(StandingRule {
                    version: end.version,
                    text: None,
                    approved_at: at,
                }),
            },
            Event::Shift(shift) => {
                let level = match before {
                    Some(old) => parse::<Level>(old)?.read(shift.feeling, self.at),
                    None => 0,
                };
                let previous = before.map(parse::<Level>).transpose()?;
                row(Level {
                    level: (level + shift.delta).clamp(-FULL, FULL),
                    // A late record never makes time run backwards.
                    at: previous.map_or(at, |old| old.at.max(at)),
                    decay: shift.decay,
                })
            }
            Event::Address(Address { text }) | Event::Growth(Growth { text, .. }) => {
                Value::String(text)
            }
            Event::Contact(_) => before.cloned().unwrap_or_else(|| Value::from(at)),
            Event::LifeSetting(life) => life.setting,
            // The first opening fixes what the space is. A later one may only
            // change the policy.
            Event::SpaceOpened(space) => row(SpaceRow {
                reality: match before {
                    Some(old) => parse::<SpaceRow>(old)?.reality,
                    None => space.reality,
                },
                withdrawal: space.withdrawal,
            }),
            Event::SpaceEvent(event) => row(EventRow {
                reality: event.reality,
                text: event.text,
                at,
            }),
        }))
    }
}

impl Level {
    #[must_use]
    pub fn read(self, which: Feeling, now: At) -> i32 {
        self.decay
            .after(which, self.level, now.0.saturating_sub(self.at))
    }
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
        let mut records = Vec::new();
        let mut after = if reset { 0 } else { from.record };
        loop {
            let page = seat.read(store.engine().name(), owner, after, PAGE).await?;
            let count = page.len();
            after = page.last().map_or(after, |record| record.seq);
            records.extend(page);
            if count < PAGE {
                break;
            }
        }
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

#[derive(Clone, Default)]
struct View {
    mark: Mark,
    rows: BTreeMap<(Section, String), Value>,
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
        // `apply` replaces a view only when it is whole.
        self.views.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn change(&self, owner: &Owner, expected: Mark, batch: &Batch) -> Result<bool, Unsure> {
        let mut views = self.views();
        let old = views.get(owner).cloned().unwrap_or_default();
        if old.mark != expected {
            return Ok(false);
        }
        let mut view = if batch.reset { View::default() } else { old };
        for record in &batch.records {
            if let Some(touch) = reduce(record)? {
                let slot = (touch.section, touch.key.clone());
                let next = touch.after(view.rows.get(&slot))?;
                view.rows.insert(slot, next);
            }
        }
        view.mark = batch.mark;
        views.insert(owner.clone(), view);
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
            let mine = view.rows.iter().filter(|((kind, _), _)| *kind == section);
            mine.map(|((_, key), value)| (key.clone(), value.clone()))
                .collect()
        });
        Box::pin(async move { Ok(rows.unwrap_or_default()) })
    }
}

/// The standing rules of one stream, by ID.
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
        if rule.text.is_some() {
            found.push((id, rule));
        }
    }
    Ok(found)
}

/// A feeling at `now`, from -1000 to 1000. For the engine only: no screen shows it.
///
/// # Errors
/// The store could not answer.
pub async fn level(
    store: &dyn ProjectionStore,
    owner: &Owner,
    which: Feeling,
    now: At,
) -> Result<i32, Unsure> {
    let rows = store.rows(owner, Section::Levels).await?;
    let own = rows.iter().find(|(key, _)| key == feeling(which));
    own.map_or(Ok(0), |(_, value)| {
        Ok(parse::<Level>(value)?.read(which, now))
    })
}

/// # Errors
/// The store could not answer.
pub async fn address(store: &dyn ProjectionStore, owner: &Owner) -> Result<Option<String>, Unsure> {
    let rows = store.rows(owner, Section::Address).await?;
    rows.first().map(|(_, value)| parse(value)).transpose()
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

/// What an agent became, by aspect. A preference is `preference/<topic>`.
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
    rows.first().map(|(_, value)| parse(value)).transpose()
}

/// The events of one space in order.
///
/// # Errors
/// The store could not answer.
pub async fn events(store: &dyn ProjectionStore, owner: &Owner) -> Result<Vec<EventRow>, Unsure> {
    let rows = store.rows(owner, Section::Events).await?;
    rows.iter().map(|(_, value)| parse(value)).collect()
}
