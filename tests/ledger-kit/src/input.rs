// SPDX-License-Identifier: AGPL-3.0-only
use crate::{Result, owner};
use psys_cognition::mind::{
    claim::*,
    engine::{NAME, kind},
};
use psys_outlets::{
    At, Json,
    commit::{Proposal, Step, StepKey},
    past::Of,
};
use serde::Deserialize;
use std::{collections::BTreeMap, fs, path::Path};

pub const LINE: &str = "original";
pub const DAY: i64 = 86_400_000;
pub fn moment(d: i64) -> Moment {
    Moment(d * DAY)
}
pub fn reference(id: String) -> Ref {
    Ref { id, revision: 1 }
}
pub fn record(seq: u64) -> Ref {
    reference(format!("record:{seq}"))
}
pub fn source(id: u64) -> Ref {
    reference(format!("source:{id}"))
}
pub fn seq(r: &Ref) -> Result<u64> {
    Ok(r.id
        .strip_prefix("record:")
        .ok_or("invalid record")?
        .parse()?)
}

#[derive(Deserialize)]
pub struct Line {
    pub id: u64,
    copy_of: Option<u64>,
    relay_of: Option<u64>,
    pub speaker: String,
    pub said_at: i64,
    pub text: String,
}

impl Line {
    pub fn said(self, person: &str) -> Result<psys_cognition::mind::ports::Said> {
        let of = match (self.copy_of, self.relay_of) {
            (Some(n), None) => Some(Of::Copy((&source(n)).into())),
            (None, Some(n)) => Some(Of::Relay((&source(n)).into())),
            (None, None) => None,
            (Some(_), Some(_)) => return Err("ambiguous line origin".into()),
        };
        Ok(psys_cognition::mind::ports::Said {
            of,
            source: source(self.id),
            session: format!("fixture:{person}"),
            place: self.id,
            speaker: self.speaker,
            person: false,
            other: false,
            at: moment(self.said_at),
            utc_offset_min: None,
            text: self.text,
        })
    }
}

#[derive(Deserialize)]
struct Input {
    id: u64,
    kind: Kind,
    holder: String,
    text: String,
    subj: Option<u64>,
    pred: Option<String>,
    obj: Option<u64>,
    concept: Option<u64>,
    from: Option<i64>,
    to: Option<i64>,
    said_at: Option<i64>,
    learned_at: i64,
    evidence: Vec<u64>,
    derived_from: Vec<u64>,
    supersedes: Option<u64>,
    why: Option<Why>,
}

pub struct Group {
    pub step: Step,
    pub first: u64,
    pub records: Vec<Proposal>,
}
impl Group {
    pub fn last(&self) -> u64 {
        self.first + u64::try_from(self.records.len()).unwrap() - 1
    }
}

#[derive(Default)]
pub struct Fixture {
    pub groups: Vec<Group>,
    pub ids: BTreeMap<u64, u64>,
    pub withdraw: Vec<String>,
    pub vectors: Vec<Vec<f32>>,
    pub probes: Vec<Vec<f32>>,
    next: u64,
    by_id: BTreeMap<u64, u64>,
    lengths: BTreeMap<u64, u32>,
    pub source_owners: BTreeMap<u64, String>,
}

fn vectors(path: &Path) -> Result<Vec<Vec<f32>>> {
    let bytes = fs::read(path)?;
    assert_eq!(bytes.len() % 1536, 0);
    Ok(bytes
        .as_chunks::<1536>()
        .0
        .iter()
        .map(|row| {
            row.as_chunks::<4>()
                .0
                .iter()
                .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                .collect()
        })
        .collect())
}

impl Fixture {
    // A redraw appends a new sequence for the same fixture ID.
    pub fn target(&self, id: u64) -> Result<(&psys_outlets::Owner, u64)> {
        let (&n, _) = self
            .ids
            .iter()
            .rev()
            .find(|(_, v)| **v == id)
            .ok_or("unknown claim")?;
        let group = self
            .groups
            .iter()
            .find(|g| (g.first..=g.last()).contains(&n))
            .ok_or("missing claim group")?;
        Ok((&group.step.owner, n))
    }
    pub fn owners(&self) -> Vec<psys_outlets::Owner> {
        let mut owners = vec![];
        for group in &self.groups {
            if !owners.contains(&group.step.owner) {
                owners.push(group.step.owner.clone());
            }
        }
        owners
    }
    fn add(&mut self, name: &str, p: Proposal) -> Result<u64> {
        let who = owner(name)?;
        // Commit only accepts record references that already exist.
        if self.groups.last().is_none_or(|g| {
            g.step.owner != who
                || g.records.len() >= 96
                || p.made_from.iter().any(|s| {
                    s.id.strip_prefix("record:")
                        .and_then(|id| id.parse::<u64>().ok())
                        .is_some_and(|n| n >= g.first)
                })
        }) {
            self.groups.push(Group {
                first: self.next + 1,
                records: vec![],
                step: Step {
                    engine: NAME.into(),
                    owner: who,
                    key: StepKey(format!("import/{}", self.next + 1)),
                    basis: vec![],
                    seen: None,
                },
            });
        }
        self.next += 1;
        self.groups
            .last_mut()
            .ok_or("missing group")?
            .records
            .push(p);
        Ok(self.next)
    }

    fn original(&mut self, name: &str, body: &str) -> Result<()> {
        let l: Line = serde_json::from_str(body)?;
        assert!(self.source_owners.insert(l.id, name.to_owned()).is_none());
        self.lengths.insert(l.id, u32::try_from(l.text.len())?);
        self.add(
            name,
            Proposal {
                kind: LINE.into(),
                at: At(moment(l.said_at).0.try_into()?),
                body: Json(body.into()),
                made_from: vec![(&source(l.id)).into()],
            },
        )?;
        Ok(())
    }

    fn claim(&mut self, name: &str, c: Input) -> Result<Option<Verdict>> {
        let mut about: Vec<_> = c.subj.iter().map(ToString::to_string).collect();
        if let Some(k) = c.concept {
            about.push(format!("concept:{k}"));
        }
        let link = c.supersedes.zip(c.why).map(|(id, why)| Replaces {
            claim: record(self.by_id[&id]),
            why,
        });
        let claim = Claim {
            confidence: None,
            other: false,
            visibility: Default::default(),
            layer: Default::default(),
            revision_state: None,
            kind: c.kind,
            holder: c.holder,
            origin: None,
            text: c.text,
            about,
            relation: c.subj.zip(c.pred).zip(c.obj).map(|((s, p), o)| Relation {
                subject: s.to_string(),
                predicate: p,
                object: o.to_string(),
            }),
            held: Span {
                from: c.from.map(moment),
                to: c.to.map(moment),
            },
            said_at: c.said_at.map(moment),
            utc_offset_min: None,
            held_utc_offset_min: None,
            learned_at: moment(c.learned_at),
            fiction: false,
            evidence: c
                .evidence
                .iter()
                .map(|id| Quote {
                    line: source(*id),
                    start: 0,
                    end: self.lengths[id],
                })
                .collect(),
            derived_from: c
                .derived_from
                .iter()
                .map(|id| record(self.by_id[id]))
                .collect(),
            replaces: link.clone().filter(|r| r.why == Why::Reread),
        };
        let n = self.add(
            name,
            Proposal {
                kind: kind::CLAIM.into(),
                body: Json(serde_json::to_string(&claim)?),
                at: At(claim.learned_at.0.try_into()?),
                made_from: claim.rests_on(),
            },
        )?;
        self.ids.insert(n, c.id);
        assert!(self.by_id.insert(c.id, n).is_none());
        Ok(link.filter(|r| r.why != Why::Reread).map(|r| Verdict {
            earlier: r.claim,
            later: record(n),
            standing: Standing::Replaces(r.why),
            boundary: if r.why == Why::Changed {
                claim.held.from
            } else {
                None
            },
            learned_at: claim.learned_at,
        }))
    }

    fn hierarchy(&mut self, name: &str, v: &serde_json::Value) -> Result<()> {
        if let Some(parent) = v["parent"].as_u64() {
            let child = format!("concept:{}", v["id"]);
            let holder = v["holder"].as_str().unwrap_or_default();
            let claim = Claim {
                confidence: None,
                other: false,
                visibility: Default::default(),
                layer: Default::default(),
                revision_state: None,
                kind: if holder.is_empty() {
                    Kind::Fact
                } else {
                    Kind::Reading
                },
                holder: holder.into(),
                origin: None,
                text: v["name"].as_str().ok_or("name")?.into(),
                relation: Some(Relation {
                    subject: child.clone(),
                    predicate: "kind_of".into(),
                    object: format!("concept:{parent}"),
                }),
                about: vec![],
                held: Span::default(),
                said_at: None,
                utc_offset_min: None,
                held_utc_offset_min: None,
                learned_at: moment(0),
                fiction: false,
                evidence: vec![],
                derived_from: vec![],
                replaces: None,
            };
            self.add(
                name,
                Proposal {
                    kind: kind::CLAIM.into(),
                    body: Json(serde_json::to_string(&claim)?),
                    at: At(0),
                    made_from: vec![(&reference(child)).into()],
                },
            )?;
        }
        Ok(())
    }

    pub fn load(path: &Path) -> Result<Self> {
        let mut fixture = Self {
            vectors: vectors(&path.join("vec.f32"))?,
            probes: vectors(&path.join("qvec.f32"))?,
            ..Self::default()
        };
        let data = fs::read_to_string(path.join("data.jsonl"))?;
        let mut owners = BTreeMap::<String, Vec<_>>::new();
        for line in data.lines() {
            let v: serde_json::Value = serde_json::from_str(line)?;
            if v["t"] == "withdraw" {
                fixture
                    .withdraw
                    .push(source(v["source"].as_u64().ok_or("source")?).id);
            } else {
                owners
                    .entry(v["owner"].as_str().ok_or("owner")?.into())
                    .or_default()
                    .push((line, v));
            }
        }
        for (name, rows) in owners {
            let mut decisions = Vec::new();
            for (line, v) in rows {
                match v["t"].as_str() {
                    Some("source") => fixture.original(&name, line)?,
                    Some("claim") => {
                        decisions.extend(fixture.claim(&name, serde_json::from_str(line)?)?)
                    }
                    Some("concept") => fixture.hierarchy(&name, &v)?,
                    Some("entity") => {}
                    _ => return Err("unexpected input".into()),
                }
            }
            for verdict in decisions {
                fixture.add(
                    &name,
                    Proposal {
                        kind: kind::VERDICT.into(),
                        at: At(verdict.learned_at.0.try_into()?),
                        made_from: verdict.rests_on(),
                        body: Json(serde_json::to_string(&verdict)?),
                    },
                )?;
            }
        }
        assert_eq!(fixture.vectors.len(), fixture.ids.len());
        Ok(fixture)
    }
}
