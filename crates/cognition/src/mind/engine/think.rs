// SPDX-License-Identifier: AGPL-3.0-only
use super::{
    Engine, VERSION, Work, error,
    ledger::{Ledger, basis, parts, proposals},
    order::Numbers,
};
use crate::mind::{
    claim::{Moment, Ref, Standing, Verdict},
    ports::Kept,
    thought::{Material, Question, Thought},
};
use psys_outlets::{
    At, Json, Owner,
    commit::Proposal,
    run::{CallKind, CallProfile, Lane, Limits, Private, Shape, Urgency, WorkerError},
};
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, sync::Arc};

#[derive(Serialize, Deserialize)]
struct Links {
    seq: u64,
    replaced_by: Option<u64>,
    undecided: Vec<u64>,
    repeats: Vec<u64>,
}

impl From<&Kept> for Links {
    fn from(k: &Kept) -> Self {
        Self {
            seq: k.seq,
            replaced_by: k.replaced_by,
            undecided: k.undecided.clone(),
            repeats: k.repeats.clone(),
        }
    }
}

// Seat withdrawals and journal edits advance independently. Keep the old
// numeric receipt suffix and saved-input field for pre-journal turns.
#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Epoch {
    #[serde(rename = "epoch")]
    withdrawal: u64,
    #[serde(default)]
    retired: u64,
}

impl Epoch {
    fn tag(self) -> String {
        if self.retired == 0 {
            self.withdrawal.to_string()
        } else {
            format!("{}.{}", self.withdrawal, self.retired)
        }
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct Frozen {
    after: u64,
    #[serde(flatten)]
    epoch: Epoch,
    cutoff: u64,
    fresh: Vec<Links>,
    near: Vec<Links>,
}

impl Frozen {
    fn find(
        ledger: &Ledger,
        name: &str,
        after: u64,
        epoch: Epoch,
    ) -> Result<Option<Self>, WorkerError> {
        for row in ledger.rows.iter().rev() {
            if row.proposal.kind == super::kind::TURN_INPUT
                && matches!(parts(&row.key),Some(("think",key)) if key.split_once('/').is_some_and(|(n,_)|n==name))
            {
                let mut frozen: Self = serde_json::from_str(&row.proposal.body.0)
                    .map_err(|_| error("invalid turn input"))?;
                // A saved question batch deliberately ignores peer decisions.
                // A direct correction of its inputs must break that snapshot.
                let changed = crate::mind::edit::invalidated(&ledger.rows, frozen.cutoff);
                if row.proposal.made_from.iter().any(|r| changed.contains(r)) {
                    return Ok(None);
                }
                // A saved turn can predate enforcement of holder visibility.
                frozen.fresh.retain(|r| !ledger.hidden.contains(&r.seq));
                frozen.near.retain(|r| !ledger.hidden.contains(&r.seq));
                return Ok((frozen.after == after
                    && frozen.epoch == epoch
                    && !frozen.fresh.is_empty())
                .then_some(frozen));
            }
        }
        Ok(None)
    }

    async fn restore(self, engine: &Engine, owner: &Owner) -> Result<Material, WorkerError> {
        let ids: Vec<_> = self.fresh.iter().chain(&self.near).map(|k| k.seq).collect();
        let mut live = engine.standing_claims(owner, &ids).await?;
        let mut restore = |links: Links| {
            let mut row = live
                .remove(&links.seq)
                .ok_or_else(|| error("turn source withdrawn"))?;
            row.replaced_by = links.replaced_by;
            row.undecided = links.undecided;
            row.repeats = links.repeats;
            Ok(row)
        };
        let mut material = Material {
            fresh: self
                .fresh
                .into_iter()
                .map(&mut restore)
                .collect::<Result<_, WorkerError>>()?,
            near: self
                .near
                .into_iter()
                .map(restore)
                .collect::<Result<_, WorkerError>>()?,
            holder: owner.agent().to_owned(),
            ..Material::default()
        };
        material.verdicts = engine
            .view
            .verdicts(owner, &ids)
            .await
            .map_err(|_| error("turn verdicts unavailable"))?;
        material.verdicts.retain(|(seq, _)| *seq <= self.cutoff);
        let refs = super::material::evidence(&material);
        material.said = engine
            .view
            .lines(owner, &refs, 0)
            .await
            .map_err(|_| error("turn evidence unavailable"))?;
        Ok(material)
    }
}

pub(super) const FRESH: usize = 16;

fn turn(ledger: &Ledger, name: &str) -> (usize, u64, Epoch) {
    let withdrawal = ledger
        .lost
        .iter()
        .rev()
        .find(|(_, owner)| owner == name)
        .map_or(0, |(n, _)| *n);
    let current = Epoch {
        withdrawal,
        retired: ledger
            .retired_thoughts
            .get(name)
            .map_or(0, |lost| lost.count),
    };
    let tag = current.tag();
    let mut turns = ledger.done.iter().rev().filter_map(|key| {
        let ("turn", subject) = parts(key)? else {
            return None;
        };
        let (thought, seq) = subject.split_once('/')?;
        let seq = seq.split('+').next()?;
        let (seq, epoch) = seq.split_once('@').unwrap_or((seq, "0"));
        (thought == name).then_some((seq.parse().ok()?, epoch == tag))
    });
    let latest = turns.next();
    let n = usize::from(latest.is_some()) + turns.count();
    let (after, same) = latest.unwrap_or_default();
    (n, if same { after } else { 0 }, current)
}

// A receipt covers a parent until another result using that parent is lost.
// Old receipts have plain sequence numbers and predate journal retirements.
fn losses(ledger: &Ledger, name: &str, seq: u64) -> u64 {
    ledger
        .retired_thoughts
        .get(name)
        .and_then(|lost| lost.parents.get(&seq))
        .copied()
        .unwrap_or_default()
}

fn fresh(
    ledger: &Ledger,
    name: &str,
    epoch: Epoch,
    numbers: &Numbers,
    deferred: &HashSet<u64>,
) -> Vec<u64> {
    let mut seen = HashSet::new();
    let mut through = 0;
    for key in &ledger.done {
        let Some(("turn", subject)) = parts(key) else {
            continue;
        };
        let Some((thought, cursor)) = subject.split_once('/') else {
            continue;
        };
        if thought != name {
            continue;
        }
        let mut fields = cursor.split('+');
        let head = fields.next().unwrap_or_default();
        let (last, when) = head.split_once('@').unwrap_or((head, "0"));
        if when.split('.').next().and_then(|s| s.parse().ok()) != Some(epoch.withdrawal) {
            continue;
        }
        if let Some(batch) = fields.next() {
            seen.extend(batch.split(',').filter_map(|s| {
                let (seq, count) = s.split_once('.').unwrap_or((s, "0"));
                Some((seq.parse::<u64>().ok()?, count.parse::<u64>().ok()?))
            }));
        } else if let Ok(n) = last.parse::<u64>() {
            through = through.max(n);
        }
    }
    let mut ids = Vec::new();
    for row in &ledger.rows {
        let lost = losses(ledger, name, row.seq);
        if (row.seq <= through && lost == 0)
            || seen.contains(&(row.seq, lost))
            || deferred.contains(&row.seq)
            || ledger.hidden.contains(&row.seq)
            || row.proposal.kind != super::kind::CLAIM
        {
            continue;
        }
        if let Some(("think", subject)) = parts(&row.key)
            && subject.split_once('/').is_some_and(|(n, _)| n == name)
        {
            continue;
        }
        ids.push(row.seq);
    }
    ids.sort_by_key(|&id| numbers.id(id));
    ids.truncate(FRESH);
    ids
}

impl Engine {
    /// A reflection or comparison.
    pub(super) fn private(&self, owner: &Owner, name: &str, q: &Question) -> Private {
        self.private_as(CallKind::Organize, &self.profiles.organize, owner, name, q)
    }

    pub(super) fn private_as(
        &self,
        call: CallKind,
        profile: &CallProfile,
        owner: &Owner,
        name: &str,
        q: &Question,
    ) -> Private {
        let label = format!("moirai_{name}");
        Private {
            attempt_ms: None,
            owner: owner.clone(),
            lane: Lane(label.clone()),
            label: label.clone(),
            looks: vec![],
            files: vec![],
            call: Some(call),
            model: profile.model.clone(),
            effort: profile.effort.clone(),
            thinking: profile.thinking.clone(),
            max_output: profile.max_output,
            instructions: q.instructions.clone(),
            input: q.input.clone(),
            shape: Shape {
                name: label,
                schema: q.schema.clone(),
                tries: 1,
            },
            limits: Limits {
                turns: 1,
                retries: 0,
                deaths: 1,
                all_deaths: 1,
                ms: 300_000,
            },
            urgency: Urgency::Idle,
        }
    }

    pub(super) async fn think(
        &self,
        owner: &Owner,
        ledger: &mut Ledger,
        width: usize,
        required: &super::link::Pairs,
        deferred: &HashSet<u64>,
    ) -> Result<Vec<Work>, WorkerError> {
        let mut work = vec![];
        if self.thoughts.is_empty() {
            return Ok(work);
        }
        let latest = ledger.rows.last().map_or(0, |r| r.seq);
        let numbers = Numbers::from_ledger(ledger, latest)?;
        let mut order: Vec<_> = self
            .thoughts
            .iter()
            .map(|t| (turn(ledger, t.name()), t))
            .collect();
        order.sort_by_key(|((n, _, _), _)| *n);
        for ((_, after, epoch), thought) in order {
            let name = thought.name();
            if !required.0.is_empty() && name != "period" {
                continue;
            }
            let (material, mut input, cutoff) = if let Some(saved) =
                Frozen::find(ledger, name, after, epoch)?
            {
                let cutoff = saved.cutoff;
                (saved.restore(self, owner).await?, None, cutoff)
            } else {
                let ids = fresh(ledger, name, epoch, &numbers, deferred);
                if ids.is_empty() {
                    continue;
                }
                let mut material = match name {
                    "page" => self.page_material(owner, &ids, ledger, &numbers).await?,
                    "duplicate" => self.alike_material(owner, &ids).await?,
                    _ => self.material(owner, &ids, &numbers).await?,
                };
                if material.fresh.len() != ids.len() {
                    return Err(error("fresh claims changed during follow"));
                }
                // A repeat rests on nothing unsettled, so it can join any.
                if !deferred.is_empty() && name != "duplicate" {
                    material.near.retain(|k| !deferred.contains(&k.seq));
                    let sources = super::material::evidence(&material);
                    material.said.retain(|s| sources.contains(&s.source));
                }
                let frozen = Frozen {
                    after,
                    epoch,
                    cutoff: latest,
                    fresh: material.fresh.iter().map(Links::from).collect(),
                    near: material.near.iter().map(Links::from).collect(),
                };
                let input = Proposal {
                    kind: super::kind::TURN_INPUT.into(),
                    body: Json(serde_json::to_string(&frozen).map_err(|_| error("turn encoding"))?),
                    made_from: basis(&material),
                    at: At(0),
                };
                (material, Some(input), latest)
            };
            let upto = material
                .fresh
                .last()
                .ok_or_else(|| error("empty turn"))?
                .seq;
            let now = material
                .fresh
                .iter()
                .chain(&material.near)
                .map(|k| k.claim.learned_at)
                .chain(material.verdicts.iter().map(|(_, v)| v.learned_at))
                .max()
                .unwrap_or(Moment(0));
            let cursor = if epoch == Epoch::default() {
                upto.to_string()
            } else {
                format!("{upto}@{}", epoch.tag())
            };
            let batch = material
                .fresh
                .iter()
                .map(|k| match losses(ledger, name, k.seq) {
                    0 => k.seq.to_string(),
                    n => format!("{}.{n}", k.seq),
                })
                .collect::<Vec<_>>()
                .join(",");
            let mut support = basis(&material);
            // These two link existing records, including host corrections
            // whose originals may not be in the closed conversation journal.
            if !matches!(name, "period" | "duplicate") {
                support.extend(self.recheck(owner, ledger, &material).await?);
            }
            let positions = Arc::new(super::link::Positions::for_turn(
                ledger,
                material
                    .fresh
                    .iter()
                    .chain(&material.near)
                    .filter(|k| k.claim.evidence.len() > 1)
                    .map(|k| k.seq),
            )?);
            let mut projected = material.clone();
            let physical = Arc::new(if cutoff == latest {
                numbers.project(&mut projected)
            } else {
                Numbers::from_ledger(ledger, cutoff)?.project(&mut projected)
            });
            // Rebuilding a corrected window can leave the last claim unchanged.
            // Keep the turn cursor stable, but never reuse its old answers.
            let revision = ledger.rows.iter().rev().find(|r| {
                r.seq <= cutoff
                    && r.key.0.starts_with("correct/")
                    && r.proposal.kind == super::kind::VERDICT
            });
            let question_cursor =
                revision.map_or_else(|| cursor.clone(), |r| format!("{cursor}~{}", r.seq));
            let settled = format!("{name}/settled/{question_cursor}");
            let notices = if name == "page" {
                super::pages::continuations(&mut projected)
            } else {
                vec![]
            };
            if required.0.is_empty() && !ledger.finished("think", &settled) {
                let mut offer = thought.settled(&projected, now);
                offer.left_out.extend(notices);
                let offer = physical.restore(offer);
                let mut records = proposals(&material, offer, now, &positions);
                if !records.is_empty() {
                    if !work.is_empty() {
                        return Ok(work);
                    }
                    records.extend(input);
                    work.push(Work::Ready(
                        ledger.step(owner, format!("think/{VERSION}/{settled}"), support),
                        records,
                    ));
                    return Ok(work);
                }
            }
            let material = Arc::new(material);
            let projected = Arc::new(projected);
            let start = work.len();
            for (index, q) in thought.ask(&projected, now).into_iter().enumerate() {
                let included = required.included(&q, &physical);
                if !required.0.is_empty() && included.is_empty() {
                    continue;
                }
                // A question key can contain subject names. Receipts outlive
                // withdrawals, so address questions by their frozen turn.
                let subject = format!("{name}/question/{question_cursor}/{index}");
                if ledger.finished("think", &subject)
                    || ledger.finished("think", &format!("{name}/{}", q.key))
                {
                    continue;
                }
                if start > 0 {
                    return Ok(work);
                }
                let step =
                    ledger.step(owner, format!("think/{VERSION}/{subject}"), support.clone());
                let run = self.private(owner, name, &q);
                let reader: Arc<dyn Thought> = Arc::clone(thought);
                let material = material.clone();
                let projected = projected.clone();
                let physical = physical.clone();
                let positions = positions.clone();
                let mut item = Work::ask(
                    step,
                    run,
                    Box::new(move |asked| {
                        let offer = reader
                            .read(&projected, &q, asked[0].answer, now)
                            .map_err(|_| error("unreadable thought"))?;
                        let mut offer = physical.restore(offer);
                        // Period omits compatible pairs on a complete answer.
                        // A malformed or missing item is reported in left_out.
                        if offer.left_out.is_empty() {
                            for &(a, b) in &included {
                                let earlier = Ref::from(&super::record(a));
                                let later = Ref::from(&super::record(b));
                                if !offer
                                    .verdicts
                                    .iter()
                                    .any(|v| v.earlier == earlier && v.later == later)
                                {
                                    offer.verdicts.push(Verdict {
                                        earlier,
                                        later,
                                        standing: Standing::Together,
                                        boundary: None,
                                        learned_at: now,
                                    });
                                }
                            }
                        }
                        Ok(proposals(&material, offer, now, &positions))
                    }),
                );
                let first = input.is_some();
                if let Work::Ask(pending) = &mut item {
                    pending.turn_input = input.take();
                }
                work.push(item);
                if first || work.len() == width {
                    return Ok(work);
                }
            }
            if work.len() != start {
                return Ok(work);
            }
            if !required.0.is_empty() {
                continue;
            }
            let key = format!("turn/2/{name}/{cursor}+{batch}");
            work.push(Work::Ready(ledger.step(owner, key, support), vec![]));
            if work.len() == width {
                break;
            }
        }
        Ok(work)
    }
}
