// SPDX-License-Identifier: AGPL-3.0-only
//! Order documents by how well they answer a query. This is not a judgment: a
//! score has no fixed scale, says nothing about truth and is not a probability.
//! Ask a [`JudgmentProvider`](crate::judgment::JudgmentProvider) for those.
use crate::{BoxFuture, Cancel, PortError};

/// One document's place. A score only orders the documents of its own request
/// and cannot be compared with a score from another request or model.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ranked {
    /// The document's position in the request.
    pub index: usize,
    pub score: f32,
}

/// Orders documents. The host chooses the model.
pub trait Rerank: Send + Sync {
    fn name(&self) -> &str;

    /// The most documents one call accepts.
    fn cap(&self) -> usize;

    /// Whether this model can compare these documents with the query. Scores of
    /// a model that does not know their language are worse than none, so the
    /// caller then keeps its own order. There is no default, so that a wrapper
    /// cannot lose the answer of the model inside it.
    fn reads(&self, query: &str, documents: &[String]) -> bool;

    /// The score at or below which a document has nothing to do with the query.
    /// Each model has a scale of its own. `None` if nobody has measured it.
    fn floor(&self) -> Option<f32> {
        None
    }

    /// The best document first. `top` asks for only that many. An answer
    /// always has exactly the number that was asked for.
    fn rerank<'a>(
        &'a self,
        query: &'a str,
        documents: &'a [String],
        top: Option<usize>,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<Ranked>, PortError>>;
}

/// Check a complete ranking and put the best document first. Documents with
/// equal scores keep their order.
///
/// # Errors
/// Fails if a document is missing, repeated or unknown, or a score is not finite.
pub fn ordered(
    mut ranking: Vec<Ranked>,
    documents: usize,
    top: Option<usize>,
) -> Result<Vec<Ranked>, PortError> {
    let mut seen = vec![false; documents];
    let sound = ranking.iter().all(|place| {
        place.score.is_finite()
            && seen
                .get_mut(place.index)
                .is_some_and(|seen| !std::mem::replace(seen, true))
    });
    if !sound || ranking.len() != top.unwrap_or(documents).min(documents) {
        return Err(PortError("The ranking does not match the documents".into()));
    }
    ranking.sort_by(|a, b| b.score.total_cmp(&a.score).then(a.index.cmp(&b.index)));
    Ok(ranking)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ranking_has_every_document_once_and_the_best_first() {
        let rank = |pairs: &[(usize, f32)], top| {
            let places = pairs.iter().map(|&(index, score)| Ranked { index, score });
            ordered(places.collect(), 3, top)
                .map(|places| places.iter().map(|p| p.index).collect::<Vec<_>>())
        };
        assert_eq!(
            rank(&[(0, -4.0), (2, 7.5), (1, -4.0)], None),
            Ok(vec![2, 0, 1])
        );
        assert_eq!(rank(&[(1, 0.5)], Some(1)), Ok(vec![1]));
        // More than there are asks for all of them.
        assert!(rank(&[(0, 0.1), (1, 0.2), (2, 0.3)], Some(9)).is_ok());
        for bad in [
            &[(0, 0.1), (1, 0.2)][..],
            &[(0, 0.1), (0, 0.2), (1, 0.2)],
            &[(0, 0.1), (1, 0.2), (3, 0.2)],
            &[(0, 0.1), (1, 0.2), (2, f32::NAN)],
        ] {
            assert!(rank(bad, None).is_err(), "{bad:?}");
        }
        assert!(rank(&[(0, 0.1), (1, 0.2)], Some(1)).is_err());
    }
}
