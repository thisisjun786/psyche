// SPDX-License-Identifier: AGPL-3.0-only
//! A view written for clarity alone, and random ledgers to compare it with.
//! It copies the whole view for each batch and writes every step of a row as
//! JSON. A faster store has to end at the same rows.
use super::shift;
use crate::{
    At, BoxFuture, Json, Owner,
    canon::{
        Address, Aspect, Basis, Contact, Event, FULL, Feeling, Growth, LifeSetting, Reality, Rule,
        RuleEnded, RuleScope, SpaceEvent, SpaceOpened, Withdrawal,
    },
    commit::{Proposal, Record, StepKey, Unsure},
    projection::{Batch, Level, Mark, ProjectionStore, Section, Slot},
    stream::EngineId,
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Mutex};

type Rows = BTreeMap<Slot, Value>;

/// The same value with its keys in order, however `serde_json` was built.
fn ordered(value: &Value) -> Value {
    match value {
        Value::Object(fields) => {
            let fields: BTreeMap<_, _> = fields.iter().collect();
            let fields = fields
                .into_iter()
                .map(|(key, value)| (key.clone(), ordered(value)));
            Value::Object(fields.collect())
        }
        Value::Array(items) => Value::Array(items.iter().map(ordered).collect()),
        value => value.clone(),
    }
}

/// The rows after one more record.
fn step(rows: &mut Rows, record: &Record) {
    let at = record.proposal.at.0;
    let Some(event) = Event::read(&record.proposal.kind, &record.proposal.body) else {
        return;
    };
    let mut put = |section, key: &str, change: &dyn Fn(Option<&Value>) -> Value| {
        let slot = (section, key.to_owned());
        let next = change(rows.get(&slot));
        rows.insert(slot, next);
    };
    let version = |row: &Value| row["version"].as_u64().unwrap();
    match event.expect("a readable record") {
        Event::Rule(rule) => put(Section::Rules, &rule.id, &|old| match old {
            Some(old) if version(old) >= rule.version => old.clone(),
            _ => json!({"approved_at": at, "text": rule.text, "version": rule.version}),
        }),
        Event::RuleEnded(end) => put(Section::Rules, &end.id, &|old| match old {
            Some(old) if version(old) > end.version => old.clone(),
            _ => json!({"approved_at": at, "text": null, "version": end.version}),
        }),
        Event::Shift(shift) => {
            let key = match shift.feeling {
                Feeling::Mood => "mood",
                Feeling::Closeness => "closeness",
            };
            put(Section::Levels, key, &|old| {
                let old: Option<Level> =
                    old.map(|row| serde_json::from_value(row.clone()).unwrap());
                let level = old.map_or(0, |old| old.read(shift.feeling, At(at)));
                let since = old.map_or(at, |old| old.at.max(at));
                let level = (level + shift.delta).clamp(-FULL, FULL);
                json!({"at": since, "decay": u32::from(shift.decay), "level": level})
            });
        }
        Event::Address(address) => put(Section::Address, "address", &|_| json!(address.text)),
        Event::Contact(contact) => put(Section::Contacts, &contact.id, &|old| {
            old.cloned().unwrap_or(json!(at))
        }),
        Event::Growth(growth) => {
            let key = match growth.aspect {
                Aspect::Name => "name".into(),
                Aspect::Personality => "personality".into(),
                Aspect::Tone => "tone".into(),
                Aspect::Preference => format!("preference/{}", growth.topic),
            };
            put(Section::Persona, &key, &|_| json!(growth.text));
        }
        Event::LifeSetting(life) => {
            put(Section::Setting, "life_setting", &|_| {
                ordered(&life.setting)
            });
        }
        Event::SpaceOpened(space) => put(Section::Space, "space", &|old| {
            let first = old.map(|old| old["reality"].clone());
            json!({"reality": first.unwrap_or(json!(space.reality)), "withdrawal": space.withdrawal})
        }),
        Event::SpaceEvent(event) => {
            let key = format!("{:020}", record.seq);
            put(
                Section::Events,
                &key,
                &|_| json!({"at": at, "reality": event.reality, "text": event.text}),
            );
        }
    }
}

/// The slow and plain store.
pub struct Naive {
    engine: EngineId,
    views: Mutex<BTreeMap<Owner, (Mark, Rows)>>,
}

impl Naive {
    #[must_use]
    pub fn new(engine: EngineId) -> Self {
        Self {
            engine,
            views: Mutex::default(),
        }
    }
}

impl ProjectionStore for Naive {
    fn engine(&self) -> EngineId {
        self.engine
    }

    fn mark<'a>(&'a self, owner: &'a Owner) -> BoxFuture<'a, Result<Mark, Unsure>> {
        let views = self.views.lock().unwrap();
        let mark = views.get(owner).map(|view| view.0).unwrap_or_default();
        Box::pin(async move { Ok(mark) })
    }

    fn apply<'a>(
        &'a self,
        owner: &'a Owner,
        expected: Mark,
        batch: &'a Batch,
    ) -> BoxFuture<'a, Result<bool, Unsure>> {
        Box::pin(async move {
            let mut views = self.views.lock().unwrap();
            let (mark, mut rows) = views.get(owner).cloned().unwrap_or_default();
            if mark != expected {
                return Ok(false);
            }
            if batch.reset {
                rows.clear();
            }
            for record in &batch.records {
                step(&mut rows, record);
            }
            views.insert(owner.clone(), (batch.mark, rows));
            Ok(true)
        })
    }

    fn rows<'a>(
        &'a self,
        owner: &'a Owner,
        section: Section,
    ) -> BoxFuture<'a, Result<Vec<(String, Value)>, Unsure>> {
        let views = self.views.lock().unwrap();
        let rows = views.get(owner).map(|(_, rows)| {
            let mine = rows.iter().filter(|((kind, _), _)| *kind == section);
            mine.map(|((_, key), value)| (key.clone(), value.clone()))
                .collect()
        });
        Box::pin(async move { Ok(rows.unwrap_or_default()) })
    }
}

/// The same numbers for the same seed on every machine (SplitMix64).
pub struct Random(pub u64);

impl Random {
    pub fn number(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut n = self.0;
        n = (n ^ (n >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        n = (n ^ (n >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        n ^ (n >> 31)
    }

    /// Below `end`.
    pub fn below(&mut self, end: u64) -> u64 {
        self.number() % end
    }

    pub fn pick<T: Copy>(&mut self, of: &[T]) -> T {
        of[usize::try_from(self.below(of.len() as u64)).unwrap_or_default()]
    }

    /// Ordinary times in any order, the start of time and its far end.
    pub fn time(&mut self) -> At {
        const HOUR: u64 = 3_600_000;
        At(match self.below(8) {
            0 => 0,
            1 => u64::MAX,
            2 => u64::MAX - self.below(HOUR),
            3 => self.number(),
            _ => 1_800_000_000_000 + self.below(24 * 400) * HOUR + self.below(3),
        })
    }

    /// One valid record of `engine` for any of its streams.
    pub fn event(&mut self, engine: EngineId) -> Event {
        let id = self.pick(&["tone", "commits", "검토", "a/b", "\"quoted\""]);
        let text = self.pick(&[
            "Answer briefly",
            "커밋은 영어로",
            "quay \u{0}",
            "🦢 \\ \n",
            "x",
        ]);
        let basis = vec![Basis {
            id: "talk".into(),
            revision: self.below(3),
        }];
        let text = format!("{text} {}", self.below(9));
        if engine == EngineId::Clotho {
            let fiction = self.below(2) == 0;
            let (reality, withdrawal) = if fiction {
                (Reality::Fiction, Withdrawal::Keep)
            } else {
                (Reality::Real, Withdrawal::RemoveDerived)
            };
            return match self.below(6) {
                0 => Event::LifeSetting(LifeSetting {
                    setting: json!({"z": self.below(5), "a": {"y": 5.004_840_702_404_788e-8, "b": text}}),
                }),
                1 => Event::SpaceOpened(SpaceOpened {
                    reality,
                    withdrawal,
                }),
                _ => Event::SpaceEvent(SpaceEvent {
                    reality,
                    withdrawal,
                    text,
                    basis,
                }),
            };
        }
        let version = 1 + self.below(6);
        match self.below(8) {
            0 | 1 => Event::Rule(Rule {
                id: id.into(),
                version,
                scope: RuleScope::Conversation,
                text,
                basis,
            }),
            2 => Event::RuleEnded(RuleEnded {
                id: id.into(),
                version,
            }),
            3 | 4 => {
                let size = self.pick(&[1, 7, 500, 999, FULL]);
                let delta = self.pick(&[size, -size]);
                shift(self.pick(&[Feeling::Mood, Feeling::Closeness]), delta)
            }
            5 => Event::Address(Address { text }),
            6 => Event::Contact(Contact { id: id.into() }),
            _ => {
                let aspect = self.pick(&[Aspect::Name, Aspect::Tone, Aspect::Preference]);
                let topic = if aspect == Aspect::Preference { id } else { "" };
                Event::Growth(Growth {
                    aspect,
                    topic: topic.into(),
                    text,
                    basis,
                })
            }
        }
    }
}

/// `proposal` as the seat keeps it under `seq`.
#[must_use]
pub fn record(engine: EngineId, owner: &Owner, seq: u64, proposal: Proposal) -> Record {
    Record {
        seq,
        key: StepKey(seq.to_string()),
        engine: engine.name().into(),
        owner: owner.clone(),
        proposal,
    }
}

/// A record that no view holds.
#[must_use]
pub fn foreign() -> Proposal {
    Proposal {
        kind: "note".into(),
        at: At(1),
        body: Json("not even JSON".into()),
        made_from: vec![],
    }
}
