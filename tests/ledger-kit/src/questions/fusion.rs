// SPDX-License-Identifier: AGPL-3.0-only
use std::{cmp::Reverse, collections::BTreeMap};

/// Both interpretations use the same reciprocal ranks and fixture ID tie breaks.
pub(super) fn rank(seeds: &[u64], votes: &mut [(u64, usize)]) -> Vec<u64> {
    votes.sort_unstable_by_key(|&(id, count)| (Reverse(count), id));
    let mut scores = BTreeMap::new();
    let links: Vec<_> = votes.iter().take(20).map(|&(id, _)| id).collect();
    for list in [seeds, &links] {
        for (rank, &id) in (1_u32..).zip(list) {
            *scores.entry(id).or_insert(0.0_f64) += 1.0 / f64::from(60 + rank);
        }
    }
    let mut ranked: Vec<_> = scores.into_iter().collect();
    ranked.sort_by(|(a, x), (b, y)| y.total_cmp(x).then(a.cmp(b)));
    ranked.into_iter().take(10).map(|(id, _)| id).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concept_votes_change_only_the_product_ranking() {
        let seeds = [9, 4];
        // Both claims share a concept, but only 4 shares an entity.
        assert_eq!(rank(&seeds, &mut [(9, 2), (4, 1)]), [9, 4]);
        assert_eq!(rank(&seeds, &mut [(4, 1)]), [4, 9]);
    }

    #[test]
    fn tied_votes_use_fixture_ids_before_the_cutoff() {
        let mut votes: Vec<_> = (1..=21).rev().map(|id| (id, 1)).collect();
        // If 21 received a graph vote it would outrank every single-list hit.
        assert_eq!(rank(&[21], &mut votes), [1, 21, 2, 3, 4, 5, 6, 7, 8, 9]);
    }
}
