// SPDX-License-Identifier: AGPL-3.0-only
use super::{Batch, Record, Ref, Result, View, full_mark, owner};
use std::time::Instant;

pub(crate) async fn deep(view: &impl View) -> Result<()> {
    let owner = owner(0)?;
    let mut mark = full_mark(view).await?;
    let sizes = [125_u64, 250, 500, 1000];
    let mut samples = sizes.map(|_| Vec::new());
    for round in 0..20 {
        for offset in 0..sizes.len() {
            let i = (round + offset) % sizes.len();
            let first = mark.record + 1;
            let mut batch = Batch {
                upto: mark,
                ..Batch::default()
            };
            Record::new(0, first.try_into()?)?.append(&mut batch)?;
            let root = batch.said[0].0.source.clone();
            let (_, mut claim, vector) = batch.claims[0].clone();
            claim.evidence.clear();
            // Two long branches share the root. Only the root quotes the line.
            for n in 1..sizes[i] {
                let parent = first + n.saturating_sub(2);
                claim.derived_from = vec![Ref {
                    id: format!("record:{parent}"),
                    revision: 1,
                }];
                batch
                    .claims
                    .push((first + n, claim.clone(), vector.clone()));
                batch.upto.record = first + n;
            }
            view.apply(&owner, &batch).await.map_err(|e| e.0)?;
            mark = batch.upto;
            let mut ids: Vec<_> = (first..=mark.record).collect();
            ids.push(1);
            assert_eq!(
                view.claims(&owner, &ids).await.map_err(|e| e.0)?.len(),
                ids.len()
            );
            mark.withdrawal += 1;
            let fall = Batch {
                fallen: vec![root.clone()],
                upto: mark,
                ..Batch::default()
            };
            let start = Instant::now();
            view.apply(&owner, &fall).await.map_err(|e| e.0)?;
            samples[i].push(start.elapsed());
            assert_eq!(view.mark(&owner).await.map_err(|e| e.0)?, mark);
            assert!(
                view.lines(&owner, &[root], 0)
                    .await
                    .map_err(|e| e.0)?
                    .is_empty()
            );
            let kept = view.claims(&owner, &ids).await.map_err(|e| e.0)?;
            assert_eq!(kept.iter().map(|c| c.seq).collect::<Vec<_>>(), [1]);
        }
    }
    for (size, times) in sizes.into_iter().zip(samples) {
        println!("claims={size} {}", crate::latency(times));
    }
    Ok(())
}
