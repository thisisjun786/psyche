// SPDX-License-Identifier: AGPL-3.0-only
//! A thought gets an independent chance to see the best match on each path.
use super::{follow::in_shadow, order::Numbers, record};
use crate::mind::{
    claim::Ref,
    period::SAME,
    ports::{Embed, Hit, Item, Kept, Scope, Use, View},
    thought::Material,
};
use psys_outlets::{Cancel, Owner, commit::Unsure, outlets::SourceRef, run::WorkerError};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

// Leave room for the seed, original lines and hits already supplied by another path.
const PATH_LIMIT: usize = 32;
const NEAR_LIMIT: usize = 48;

fn unsure(error: Unsure) -> WorkerError {
    WorkerError(error.0)
}

async fn ranked<F: Future<Output = Result<Vec<Hit>, Unsure>>>(
    numbers: &Numbers,
    search: impl Fn(usize) -> F,
) -> Result<Vec<Hit>, WorkerError> {
    let mut limit = PATH_LIMIT + 1;
    let mut path = loop {
        let hits = search(limit).await.map_err(unsure)?;
        if hits.len() < limit || hits[PATH_LIMIT - 1].score != hits[limit - 1].score {
            break hits;
        }
        limit = limit
            .checked_mul(2)
            .ok_or_else(|| WorkerError("search overflow".into()))?;
    };
    for tied in path.chunk_by_mut(|a, b| a.score == b.score) {
        tied.sort_by_key(|h| match h.item {
            Item::Claim(seq) => numbers.id(seq),
            Item::Said(_) => u64::MAX,
        });
    }
    path.truncate(PATH_LIMIT);
    Ok(path)
}

/// Claims at least `SAME` close to a vector. Original lines rank among them,
/// so widen the search until enough claims appear or the hits grow distant.
async fn same_claims(
    view: &dyn View,
    owner: &Owner,
    vector: &[f32],
) -> Result<Vec<u64>, WorkerError> {
    let mut limit = PATH_LIMIT * 2;
    loop {
        let hits = view
            .by_meaning(owner, vector, Scope::default(), limit)
            .await
            .map_err(unsure)?;
        let close = hits.iter().filter(|hit| hit.score >= SAME);
        let ended = close.clone().count() < limit;
        let claims: Vec<_> = close
            .filter_map(|hit| match hit.item {
                Item::Claim(seq) => Some(seq),
                Item::Said(_) => None,
            })
            .take(PATH_LIMIT)
            .collect();
        if ended || claims.len() == PATH_LIMIT {
            return Ok(claims);
        }
        limit = limit
            .checked_mul(2)
            .ok_or_else(|| WorkerError("search overflow".into()))?;
    }
}

fn visible(row: &Kept, owner: &Owner, fallen: &BTreeSet<SourceRef>) -> bool {
    row.claim.visible_to(owner.agent())
        && !fallen.contains(&record(row.seq))
        && !row.claim.rests_on().iter().any(|r| fallen.contains(r))
}

fn first_per_path(paths: Vec<Vec<Hit>>, mut candidates: BTreeMap<u64, Kept>) -> Vec<Kept> {
    let mut paths: Vec<_> = paths.into_iter().map(Vec::into_iter).collect();
    let mut result = vec![];
    for _ in 0..3 {
        for hits in &mut paths {
            if let Some(row) = hits.find_map(|hit| match hit.item {
                Item::Claim(seq) => candidates.remove(&seq),
                Item::Said(_) => None,
            }) {
                result.push(row);
                if result.len() == NEAR_LIMIT {
                    return result;
                }
            }
        }
    }
    result
}

pub(super) fn evidence(material: &Material) -> Vec<Ref> {
    let mut lines: Vec<_> = material
        .fresh
        .iter()
        .chain(&material.near)
        .flat_map(|row| &row.claim.evidence)
        .map(|quote| quote.line.clone())
        .collect();
    lines.sort();
    lines.dedup();
    lines
}

/// Whether this can be a vector of the model.
pub(super) fn fits(embed: &Arc<dyn Embed>, vector: &[f32]) -> bool {
    !vector.is_empty() && vector.len() == embed.dims() && vector.iter().all(|x| x.is_finite())
}

/// One vector for each text, or none at all. A misshapen one is left empty.
async fn vectors(embed: &Arc<dyn Embed>, texts: &[String], purpose: Use) -> Option<Vec<Vec<f32>>> {
    let answer = embed.embed(texts, purpose, &Cancel::default()).await.ok()?;
    let keep = |vector: Vec<f32>| if fits(embed, &vector) { vector } else { vec![] };
    (answer.len() == texts.len()).then(|| answer.into_iter().map(keep).collect())
}

impl super::Engine {
    /// The vectors of these texts with the view whose index they belong to.
    /// The shadow stands in for a main model that gives no answer.
    async fn compared(
        &self,
        owner: &Owner,
        texts: &[String],
        purpose: Use,
    ) -> Result<(Vec<Vec<f32>>, Arc<dyn View>), WorkerError> {
        let view = self.read_view(owner)?;
        if let Some(embed) = &self.embed
            && let Some(vectors) = vectors(embed, texts, purpose).await
        {
            return Ok((vectors, view));
        }
        if let Some(shadow) = &self.shadow
            && self.shadow_ready(owner).await.map_err(unsure)?
            && let Some(vectors) = vectors(shadow, texts, purpose).await
        {
            return Ok((vectors, in_shadow(view)));
        }
        Ok((vec![], view))
    }

    pub(super) async fn standing_claims(
        &self,
        owner: &Owner,
        seqs: &[u64],
    ) -> Result<BTreeMap<u64, Kept>, WorkerError> {
        if seqs.is_empty() {
            return Ok(BTreeMap::new());
        }
        let rows = self
            .view
            .recallable_at(owner, seqs, None)
            .await
            .map_err(unsure)?;
        // The view can lag a withdrawal. Check the seat after reading the text,
        // before any of it can go to the embedding port.
        let mut sources: Vec<_> = seqs.iter().copied().map(record).collect();
        sources.extend(rows.iter().flat_map(|row| row.claim.rests_on()));
        let fallen: BTreeSet<_> = self
            .seat
            .fallen(&sources)
            .await
            .map_err(unsure)?
            .into_iter()
            .collect();
        Ok(rows
            .into_iter()
            .filter(|row| seqs.contains(&row.seq) && visible(row, owner, &fallen))
            .map(|mut row| {
                self.relabel(owner, &mut row.claim);
                (row.seq, row)
            })
            .collect())
    }

    /// Fresh claims with the standing claims that say almost the same. The
    /// scores compare stored texts, so both sides use the stored embedding.
    pub(super) async fn alike_material(
        &self,
        owner: &Owner,
        fresh: &[u64],
    ) -> Result<Material, WorkerError> {
        let mut live = self.standing_claims(owner, fresh).await?;
        let mut material = Material {
            holder: owner.agent().to_owned(),
            fresh: fresh.iter().filter_map(|id| live.remove(id)).collect(),
            ..Material::default()
        };
        if material.fresh.is_empty() {
            return Ok(material);
        }
        let texts: Vec<_> = material
            .fresh
            .iter()
            .map(|k| k.claim.text.clone())
            .collect();
        let (vectors, view) = self.compared(owner, &texts, Use::Stored).await?;
        let mut near = BTreeSet::new();
        for (index, seed) in material.fresh.iter().enumerate() {
            // Identical wording needs no model.
            // On equal scores a claim comes before an original line.
            let ids: Vec<_> = view
                .by_words(owner, &seed.claim.text, Scope::default(), PATH_LIMIT)
                .await
                .map_err(unsure)?
                .into_iter()
                .filter_map(|hit| match hit.item {
                    Item::Claim(seq) => Some(seq),
                    Item::Said(_) => None,
                })
                .collect();
            if let Some(vector) = vectors.get(index).filter(|v| !v.is_empty()) {
                let same = same_claims(view.as_ref(), owner, vector).await?;
                for seq in same.into_iter().filter(|seq| *seq != seed.seq) {
                    material.alike.push((seed.seq, seq));
                    near.insert(seq);
                }
            }
            let rows = view
                .recallable_at(owner, &ids, None)
                .await
                .map_err(unsure)?;
            near.extend(
                rows.iter()
                    .filter(|k| k.claim.text.trim() == seed.claim.text.trim())
                    .map(|k| k.seq),
            );
        }
        let near: Vec<_> = near.into_iter().filter(|id| !fresh.contains(id)).collect();
        material.near = self
            .standing_claims(owner, &near)
            .await?
            .into_values()
            .collect();
        let ids: Vec<_> = material
            .fresh
            .iter()
            .chain(&material.near)
            .map(|k| k.seq)
            .collect();
        material.verdicts = self.view.verdicts(owner, &ids).await.map_err(unsure)?;
        Ok(material)
    }

    pub(super) async fn material(
        &self,
        owner: &Owner,
        fresh: &[u64],
        numbers: &Numbers,
    ) -> Result<Material, WorkerError> {
        let mut live = self.standing_claims(owner, fresh).await?;
        let mut material = Material {
            holder: owner.agent().to_owned(),
            fresh: fresh.iter().filter_map(|id| live.remove(id)).collect(),
            ..Material::default()
        };
        if material.fresh.is_empty() {
            return Ok(material);
        }

        let texts: Vec<_> = material
            .fresh
            .iter()
            .map(|k| k.claim.text.clone())
            .collect();
        let (vectors, view) = self.compared(owner, &texts, Use::Asked).await?;

        let scope = Scope {
            replaced: true,
            ..Scope::default()
        };
        let mut paths = Vec::new();
        for (index, seed) in material.fresh.iter().enumerate() {
            if let Some(vector) = vectors.get(index).filter(|v| !v.is_empty()) {
                paths.push(ranked(numbers, |n| view.by_meaning(owner, vector, scope, n)).await?);
            }
            paths.push(
                ranked(numbers, |n| {
                    self.view.by_words(owner, &seed.claim.text, scope, n)
                })
                .await?,
            );
            let seeds = [Item::Claim(seed.seq)];
            paths.push(
                ranked(numbers, |n| {
                    self.view
                        .by_links(owner, &seeds, &seed.claim.about, scope, n)
                })
                .await?,
            );
        }
        let mut seqs: Vec<_> = paths
            .iter()
            .flatten()
            .filter_map(|hit| match &hit.item {
                Item::Claim(seq) if !fresh.contains(seq) => Some(*seq),
                Item::Claim(_) | Item::Said(_) => None,
            })
            .collect();
        seqs.sort_unstable();
        seqs.dedup();
        material.near = first_per_path(paths, self.standing_claims(owner, &seqs).await?);
        let ids: Vec<_> = material
            .fresh
            .iter()
            .chain(&material.near)
            .map(|k| k.seq)
            .collect();
        material.verdicts = self.view.verdicts(owner, &ids).await.map_err(unsure)?;

        let lines = evidence(&material);
        if !lines.is_empty() {
            material.said = self.view.lines(owner, &lines, 0).await.map_err(unsure)?;
        }
        Ok(material)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mind::claim::{Claim, Kind, Moment, Quote};

    fn row(seq: u64) -> Kept {
        Kept {
            seq,
            claim: Claim {
                confidence: None,
                other: false,
                visibility: Default::default(),
                layer: Default::default(),
                revision_state: None,
                kind: Kind::Fact,
                holder: "Nia".into(),
                origin: None,
                text: "Nia lives in Oslo.".into(),
                relation: None,
                about: vec![],
                held: Default::default(),
                said_at: None,
                utc_offset_min: None,
                held_utc_offset_min: None,
                learned_at: Moment(1),
                fiction: false,
                evidence: vec![Quote {
                    line: Ref {
                        id: "line".into(),
                        revision: 1,
                    },
                    start: 0,
                    end: 3,
                }],
                derived_from: vec![],
                replaces: None,
            },
            replaced_by: None,
            undecided: vec![],
            repeats: vec![],
        }
    }

    fn hit(seq: u64, score: f32) -> Hit {
        Hit {
            item: Item::Claim(seq),
            score,
        }
    }

    #[test]
    fn a_tie_crossing_the_path_limit_does_not_hide_the_first_claim() {
        let hits = psys_outlets::seat_test::block(ranked(&Numbers::default(), |n| {
            std::future::ready(Ok((1..=70).rev().take(n).map(|id| hit(id, 1.)).collect()))
        }))
        .unwrap();
        assert_eq!(hits.len(), PATH_LIMIT);
        assert_eq!(hits[0].item, Item::Claim(1));
        assert_eq!(hits[PATH_LIMIT - 1].item, Item::Claim(32));
    }

    #[test]
    fn path_winners_survive_a_shared_runner_up_and_incomparable_scores() {
        let paths = vec![
            vec![hit(9, 0.02), hit(1, 0.01)],
            vec![hit(4, 500.), hit(1, 499.)],
            vec![hit(7, 1.), hit(1, 0.9)],
        ];
        let candidates = [1, 4, 7, 9].map(|seq| (seq, row(seq))).into();
        assert_eq!(
            first_per_path(paths, candidates),
            [row(9), row(4), row(7), row(1)]
        );
    }

    #[test]
    fn three_distinct_per_path_with_first_choice_for_every_path_before_the_cap() {
        let path = |n: u64| (0..4u64).map(|i| hit(n + i * 100, 1.)).collect::<Vec<_>>();
        let candidates = || (1..400).map(|n| (n, row(n))).collect();
        assert_eq!(
            first_per_path(vec![path(1), path(2)], candidates()),
            [1, 2, 101, 102, 201, 202].map(row)
        );
        assert_eq!(
            first_per_path((1..=48).map(path).collect(), candidates()),
            (1..=48).map(row).collect::<Vec<_>>()
        );
    }

    #[test]
    fn lines_missing_hits_and_previous_winners_do_not_consume_a_path() {
        let paths = vec![
            vec![hit(4, 1.)],
            vec![
                Hit {
                    item: Item::Said(Ref {
                        id: "other".into(),
                        revision: 1,
                    }),
                    score: 4.,
                },
                hit(8, 3.),
                hit(4, 2.),
                hit(2, 1.),
            ],
        ];
        let candidates = [(2, row(2)), (4, row(4))].into();
        assert_eq!(first_per_path(paths, candidates), [row(4), row(2)]);
    }

    #[test]
    fn only_own_readings_with_standing_records_and_support_can_reach_embedding() {
        let owner = Owner::new("product", "person", "agent").unwrap();
        let mut seed = row(7);
        let standing = BTreeSet::new();
        assert!(visible(&seed, &owner, &standing));
        seed.claim.kind = Kind::Reading;
        assert!(!visible(&seed, &owner, &standing));
        seed.claim.holder = owner.agent().into();
        seed.claim.derived_from.push(Ref::from(&record(3)));
        assert!(visible(&seed, &owner, &standing));
        for source in [
            record(7),
            record(3),
            SourceRef::from(&seed.claim.evidence[0].line),
        ] {
            assert!(!visible(&seed, &owner, &BTreeSet::from([source])));
        }
    }

    #[test]
    fn shared_evidence_is_requested_once_and_distinct_revisions_survive() {
        let mut fresh = row(3);
        fresh.claim.evidence.push(Quote {
            line: Ref {
                id: "line".into(),
                revision: 3,
            },
            start: 0,
            end: 3,
        });
        let mut other = row(2);
        other.claim.evidence[0].line.revision = 2;
        let material = Material {
            fresh: vec![fresh],
            near: vec![row(1), other],
            ..Material::default()
        };
        assert_eq!(
            evidence(&material),
            [1, 2, 3].map(|revision| Ref {
                id: "line".into(),
                revision
            })
        );
    }
}
