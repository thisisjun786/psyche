// SPDX-License-Identifier: AGPL-3.0-only
//! A view written for clarity alone, and random ledgers to compare it with.
//! It copies the whole view for each batch and writes every step of a row as
//! JSON. A faster store has to end at the same rows.
use super::shift;
use crate::{
    At, BoxFuture, Json, Owner,
    canon::{
        Address, Aspect, Basis, Contact, Ending, Event, Feeling, Growth, LifeSetting, Reality,
        Register, Rule, RuleEnded, RuleScope, Shade, SpaceEnded, SpaceEvent, SpaceOpened, Terms,
    },
    commit::{Proposal, Record, StepKey, Unsure},
    projection::{Batch, Mark, ProjectionStore, Section, Slot},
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
        Event::Rule(rule) => {
            let key = match &rule.terms {
                Some(terms) => format!("{}/{}", rule.id, terms.recipient),
                None => rule.id.clone(),
            };
            put(Section::Rules, &key, &|old| {
                let mut new = match old {
                    Some(old) if version(old) > rule.version => return old.clone(),
                    Some(old) if version(old) == rule.version => old.clone(),
                    _ => {
                        let mut new =
                            json!({"approved_at": at, "text": rule.text, "version": rule.version});
                        if let Some(terms) = &rule.terms {
                            new["terms"] = json!(terms);
                        }
                        new
                    }
                };
                let row = new.as_object_mut().unwrap();
                row.remove("held");
                if rule.held && !row["text"].is_null() {
                    row.insert("held".into(), json!(true));
                }
                ordered(&new)
            });
        }
        Event::RuleEnded(end) => {
            let key = match &end.recipient {
                Some(recipient) => format!("{}/{recipient}", end.id),
                None => end.id.clone(),
            };
            put(Section::Rules, &key, &|old| match old {
                Some(old) if version(old) > end.version => old.clone(),
                _ => json!({"approved_at": at, "text": null, "version": end.version}),
            });
        }
        Event::Shift(shift) => {
            const HOUR: i128 = 3_600_000;
            let (key, step, range) = match shift.feeling {
                Feeling::Mood => ("mood", 16 * HOUR, (0, 48 * HOUR)),
                Feeling::Closeness => ("closeness", 240 * HOUR, (-8640 * HOUR, 8640 * HOUR)),
            };
            let steps = i128::from(shift.steps);
            // Glad, low, tense, concerned.
            let by: Vec<i128> = match shift.shade {
                None => vec![steps * step],
                Some(Shade::Glad) if steps > 0 => {
                    let down = -steps * step / 2;
                    vec![steps * step, down, down, down]
                }
                Some(shade) => {
                    let lift = if shade == Shade::Glad {
                        0
                    } else {
                        -steps.max(0) * step / 2
                    };
                    let own = |one| if one == shade { steps * step } else { 0 };
                    let glad = if shade == Shade::Glad {
                        own(shade)
                    } else {
                        lift
                    };
                    vec![
                        glad,
                        own(Shade::Low),
                        own(Shade::Tense),
                        own(Shade::Concerned),
                    ]
                }
            };
            put(Section::Levels, key, &|old| {
                let since = old.map_or(0, |old| old["at"].as_u64().unwrap());
                let passed = i128::from(at.saturating_sub(since));
                let amounts = by.iter().enumerate().map(|(i, by)| {
                    let old = old.map_or(0, |old| i128::from(old["amounts"][i].as_i64().unwrap()));
                    let left = (old.abs() - passed).max(0) * old.signum();
                    i64::try_from((left + by).clamp(range.0, range.1)).unwrap()
                });
                let amounts: Vec<_> = amounts.collect();
                json!({"amounts": amounts, "at": since.max(at), "decay": u32::from(shift.decay)})
            });
        }
        Event::Address(address) => put(Section::Address, "address", &|old| {
            let old = old
                .cloned()
                .unwrap_or(json!({"name": null, "register": null}));
            let name = match (&address.name, address.nameless) {
                (None, false) => old["name"].clone(),
                (name, _) => json!(name),
            };
            let register = match address.register {
                Some(register) => json!(register),
                None => old["register"].clone(),
            };
            json!({"name": name, "register": register})
        }),
        Event::Contact(contact) => put(Section::Contacts, &contact.id, &|old| {
            old.cloned().unwrap_or(json!(at))
        }),
        Event::Growth(growth) => {
            let key = match growth.aspect {
                Aspect::Name => "name".into(),
                Aspect::Personality => "personality".into(),
                Aspect::Tone => "tone".into(),
                Aspect::Preference if growth.topic.is_empty() => format!("own/{:020}", record.seq),
                Aspect::Preference => format!("preference/{}", growth.topic),
                Aspect::Insight => format!("insight/{:020}", record.seq),
            };
            put(Section::Persona, &key, &|_| json!(growth.text));
        }
        Event::LifeSetting(life) => {
            put(Section::Setting, "life_setting", &|_| {
                ordered(&life.setting)
            });
        }
        Event::SpaceOpened(space) => put(Section::Space, "space", &|old| {
            let old = old.filter(|old| old.is_object());
            let first = old.map(|old| old["reality"].clone());
            let mut row = json!({"reality": first.unwrap_or(json!(space.reality)),
                "withdrawal": space.withdrawal});
            if old.is_some_and(|old| old["ended"] == "forgotten") {
                row["ended"] = json!("forgotten");
            }
            ordered(&row)
        }),
        Event::SpaceEnded(SpaceEnded {
            matter: Some(id), ..
        }) => {
            put(Section::Events, &format!("ended/{id}"), &|_| json!(at));
        }
        Event::SpaceEnded(end) => put(Section::Space, "space", &|old| match old {
            Some(old) if old.is_object() => {
                let mut row = old.clone();
                if row["ended"] != "forgotten" {
                    row["ended"] = json!(end.how);
                }
                ordered(&row)
            }
            _ => json!(at),
        }),
        Event::SpaceEvent(event) => {
            let key = format!("{:020}", record.seq);
            put(Section::Events, &key, &|_| {
                let mut row = json!({"at": at, "reality": event.reality, "text": event.text});
                if let Some(matter) = &event.matter {
                    row["matter"] = json!(matter);
                }
                ordered(&row)
            });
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
            let realities = [Reality::Fiction, Reality::Real, Reality::Hypothetical];
            let reality = self.pick(&realities);
            let withdrawal = reality.usual();
            let matter = (self.below(2) == 0).then(|| self.pick(&["move", "plan"]).to_owned());
            return match self.below(8) {
                0 => Event::LifeSetting(LifeSetting {
                    setting: json!({"z": self.below(5), "a": {"y": 5.004_840_702_404_788e-8, "b": text}}),
                }),
                1 => Event::SpaceOpened(SpaceOpened {
                    reality,
                    withdrawal,
                }),
                2 if matter.is_some() => Event::SpaceEnded(SpaceEnded {
                    how: Ending::Stopped,
                    matter,
                }),
                2 => Event::SpaceEnded(SpaceEnded {
                    how: self.pick(&[Ending::Stopped, Ending::Forgotten]),
                    matter,
                }),
                _ => Event::SpaceEvent(SpaceEvent {
                    reality,
                    withdrawal,
                    text,
                    matter,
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
                held: self.below(4) == 0,
                terms: (self.below(3) == 0).then(|| Terms {
                    recipient: self.pick(&["rin", "team"]).into(),
                    home: "rin".into(),
                    task: "report".into(),
                    kind: "method".into(),
                    project: None,
                }),
            }),
            2 => Event::RuleEnded(RuleEnded {
                id: id.into(),
                version,
                recipient: self.pick(&[None, Some("rin")]).map(Into::into),
            }),
            3 | 4 => {
                let steps = self.pick(&[1, 2, 3, -1, -2, -3]);
                shift(
                    self.pick(&[
                        None,
                        Some(Shade::Glad),
                        Some(Shade::Low),
                        Some(Shade::Tense),
                        Some(Shade::Concerned),
                    ]),
                    steps,
                )
            }
            5 => {
                let (name, register) = self.pick(&[
                    (Some(()), None),
                    (None, Some(Register::Casual)),
                    (Some(()), Some(Register::Polite)),
                ]);
                Event::Address(Address {
                    name: name.map(|()| text),
                    nameless: name.is_none() && self.below(2) == 0,
                    register,
                    asked: self.below(2) == 0,
                    ..Address::default()
                })
            }
            6 => Event::Contact(Contact { id: id.into() }),
            _ => {
                let aspect = self.pick(&[
                    Aspect::Name,
                    Aspect::Tone,
                    Aspect::Preference,
                    Aspect::Insight,
                ]);
                let topic = if aspect == Aspect::Preference {
                    self.pick(&[id, ""])
                } else {
                    ""
                };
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
