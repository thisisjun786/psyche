// SPDX-License-Identifier: AGPL-3.0-only
use super::*;

// A small range deliberately produces equal distances and repeated timestamps.
fn draw(state: &mut u64) -> i16 {
    *state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
    i16::from(state.to_be_bytes()[0] % 17) - 8
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database with vector"]
async fn historical_cosine_matches_full_document_search() {
    let view = PgView::new(pool(), 2).await.unwrap();
    let mut state = 42;
    let owners = ["a", "b"].map(|a| Owner::new("p", "historical", a).unwrap());
    for owner in &owners {
        view.clear(owner).await.unwrap();
        let mut batch = Batch::default();
        for n in 1..=128 {
            let id = format!("line-{n}");
            let mut original = line(&id, n);
            original.at = Moment(draw(&mut state).into());
            let mut claim = fact("place", &id);
            claim.learned_at = Moment(draw(&mut state).into());
            claim.held.to = match n % 7 {
                0 => Some(Moment(i64::MIN)),
                1 => Some(Moment(1)),
                _ => None,
            };
            let v = vec![f32::from(draw(&mut state)), f32::from(draw(&mut state))];
            batch.said.push((original, v.clone()));
            batch
                .claims
                .push((n, claim, if n % 5 == 0 { vec![] } else { v }));
            if n % 2 == 0 {
                batch.verdicts.push((
                    128 + n,
                    Verdict {
                        earlier: reference(&format!("record:{}", n - 1)),
                        later: reference(&format!("record:{n}")),
                        standing: Standing::Replaces(Why::Changed),
                        boundary: Some(Moment(5)),
                        learned_at: Moment(draw(&mut state).into()),
                    },
                ));
            }
        }
        batch.upto.record = 256;
        view.apply(owner, &batch).await.unwrap();
        let fills: Vec<_> = (5..=128)
            .step_by(10)
            .map(|n| (Item::Claim(n), vec![1., 0.]))
            .collect();
        assert!(
            view.supplement(owner, batch.upto, &[], &fills)
                .await
                .unwrap()
        );
        let fallen = (4..=128)
            .step_by(8)
            .map(|n| reference(&format!("line-{n}")))
            .collect();
        view.apply(
            owner,
            &Batch {
                fallen,
                upto: Mark {
                    record: 256,
                    withdrawal: 16,
                },
                ..Batch::default()
            },
        )
        .await
        .unwrap();
    }
    for owner in &owners {
        for t in -9..=9 {
            let scope = Scope {
                known_by: Some(Moment(t)),
                ..Scope::default()
            };
            // An unbounded interval selects the general path with identical visibility.
            let full = Scope {
                within: Some(Span::default()),
                ..scope
            };
            for limit in [1, 10, 256] {
                let q = [1., f32::from(draw(&mut state))];
                let expected = view.by_meaning(owner, &q, full, limit).await.unwrap();
                let actual = view.by_meaning(owner, &q, scope, limit).await.unwrap();
                assert_eq!(actual, expected, "cutoff={t}, limit={limit}");
            }
        }
    }
    for owner in &owners {
        view.clear(owner).await.unwrap();
    }
}
