// SPDX-License-Identifier: AGPL-3.0-only
use super::{Batch, Cancel, Engine, HashSet, SourceRef, WorkerError, record, running, unsure};
use crate::mind::{ports::Embed, recall::until};
use std::{sync::Arc, time::Instant};

const GROUP: usize = 64;

struct Input<'a> {
    source: SourceRef,
    support: Vec<SourceRef>,
    text: &'a str,
    vector: &'a mut Vec<f32>,
}

/// Keep a vector of the right shape. Any other slot stays empty for a retry.
fn keep(inputs: &mut [Input<'_>], place: usize, vector: Vec<f32>, dims: usize) {
    if let Some(input) = inputs.get_mut(place)
        && vector.len() == dims
        && vector.iter().all(|n| n.is_finite())
    {
        *input.vector = vector;
    }
}

impl Engine {
    pub(super) async fn index_vectors(
        &self,
        batch: &mut Batch,
        cancel: &Cancel,
        embed_by: Option<Instant>,
        embed: Option<&Arc<dyn Embed>>,
    ) -> Result<(), WorkerError> {
        let mut fallen: HashSet<_> = batch.fallen.iter().map(|r| r.id.clone()).collect();
        let lines = batch.said.iter_mut().map(|(line, vector)| Input {
            source: (&line.source).into(),
            support: Vec::new(),
            text: &line.text,
            vector,
        });
        let claims = batch.claims.iter_mut().map(|(seq, claim, vector)| Input {
            source: record(*seq),
            support: claim.rests_on(),
            text: &claim.text,
            vector,
        });
        let mut inputs = lines.chain(claims);
        loop {
            let mut group: Vec<_> = inputs.by_ref().take(GROUP).collect();
            if group.is_empty() {
                break;
            }
            running(cancel)?;
            let sources: Vec<_> = group
                .iter()
                .flat_map(|input| {
                    std::iter::once(input.source.clone()).chain(input.support.iter().cloned())
                })
                .collect();
            fallen.extend(
                self.seat
                    .fallen(&sources)
                    .await
                    .map_err(unsure)?
                    .into_iter()
                    .map(|r| r.id),
            );
            for input in &group {
                if input.support.iter().any(|r| fallen.contains(&r.id)) {
                    fallen.insert(input.source.id.clone());
                }
            }
            let Some(embed) = embed else {
                continue;
            };
            group.retain(|input| input.vector.is_empty() && !fallen.contains(&input.source.id));
            if group.is_empty() {
                continue;
            }
            running(cancel)?;
            let texts: Vec<_> = group.iter().map(|input| input.text.to_owned()).collect();
            let dims = embed.dims();
            let mut ready = |place, vector| keep(&mut group, place, vector, dims);
            let answer = embed.embed_each(&texts, cancel, &mut ready);
            // A late or unavailable model leaves empty slots for the next
            // follow, and keeps what it gave before.
            let _ = match embed_by {
                Some(by) => until(by, answer).await,
                None => Some(answer.await),
            };
        }
        batch
            .said
            .retain(|(line, _)| !fallen.contains(&line.source.id));
        batch
            .claims
            .retain(|(seq, _, _)| !fallen.contains(&record(*seq).id));
        batch.verdicts.retain(|(seq, verdict)| {
            !fallen.contains(&record(*seq).id)
                && !fallen.contains(&verdict.earlier.id)
                && !fallen.contains(&verdict.later.id)
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mind::ports::{PortError, Use};
    use psys_outlets::{BoxFuture, seat_test::block};

    /// Answers with these vectors, in one part.
    struct Fixed(Vec<Vec<f32>>);
    impl Embed for Fixed {
        fn name(&self) -> &str {
            "fixed"
        }
        fn dims(&self) -> usize {
            2
        }
        fn embed<'a>(
            &'a self,
            _: &'a [String],
            _: Use,
            _: &'a Cancel,
        ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, PortError>> {
            Box::pin(async { Ok(self.0.clone()) })
        }
    }

    fn fill(vectors: Vec<Vec<f32>>) -> [Vec<f32>; 3] {
        let mut slots = [vec![], vec![], vec![]];
        let mut inputs: Vec<_> = slots
            .iter_mut()
            .map(|vector| Input {
                source: record(1),
                support: Vec::new(),
                text: "line",
                vector,
            })
            .collect();
        let texts = vec!["line".to_owned(); 3];
        let mut ready = |place, vector| keep(&mut inputs, place, vector, 2);
        let fixed = Fixed(vectors);
        let _ = block(fixed.embed_each(&texts, &Cancel::default(), &mut ready));
        slots
    }

    #[test]
    fn malformed_vectors_leave_only_their_own_slots_for_retry() {
        let slots = fill(vec![vec![1.0], vec![0.0, f32::NAN], vec![0.0, 1.0]]);
        assert_eq!(slots, [vec![], vec![], vec![0.0, 1.0]]);
    }

    #[test]
    fn truncated_response_cannot_shift_vectors_to_the_wrong_lines() {
        let slots = fill(vec![vec![1.0, 0.0], vec![0.0, 1.0]]);
        assert!(slots.iter().all(Vec::is_empty));
    }
}
