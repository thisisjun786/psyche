// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::mind::recall::{Query, recall};
use serde_json::Value;

pub(super) async fn check(view: &dyn View, owner: &Owner) {
    for inline in [false, true] {
        view.clear(owner).await.unwrap();
        let mut batch = Batch::default();
        for (id, word) in [(1, "cobalt"), (2, "amber"), (3, "violet"), (4, "jade")] {
            let mut claim = depot(&line(id, 10, "dispatch"), word, 10);
            if inline {
                claim.kind = Kind::Reading;
                claim.holder = owner.agent().into();
                if id == 3 {
                    claim.learned_at = Moment(30);
                    claim.replaces = Some(Replaces {
                        claim: record(1),
                        why: Why::Reread,
                    });
                }
            }
            batch.claims.push((id, claim, vec![]));
        }
        batch.verdicts = vec![
            (5, replacement([1, 2], Why::Changed, (20, 20))),
            (6, replacement([2, 4], Why::Changed, (40, 40))),
        ];
        if !inline {
            batch
                .verdicts
                .push((7, replacement([1, 3], Why::Corrected, (30, 30))));
        }
        batch.upto.record = 7;
        view.apply(owner, &batch).await.unwrap();
        let mut q = Query::new(owner, "cobalt", Moment(50));
        q.scope.known_by = Some(Moment(29));
        let past = recall(view, &q).await.unwrap().note.unwrap();
        assert!(
            past.text.contains("amber")
                && !past.text.contains("violet")
                && !past.text.contains("jade")
        );
        q.scope.known_by = None;
        let answer = recall(view, &q).await.unwrap();
        assert_eq!(answer.ranking.hits.len(), 1);
        let text = answer.note.unwrap().text;
        let body: Value = serde_json::from_str(&text).unwrap();
        let history = body["memory_data"][0].as_array().unwrap();
        assert_eq!(history.len(), 4, "{text}");
        assert!(
            history[0]["before"]["text"]
                .as_str()
                .unwrap()
                .contains("cobalt")
        );
        assert_eq!(history[1]["before"]["change"], "changed");
        assert_eq!(
            history[2]["now"]["change"],
            if inline { "reread" } else { "corrected" }
        );
        assert!(
            history[2]["now"]["text"]
                .as_str()
                .unwrap()
                .contains("violet")
        );
        assert!(history[3]["now"]["text"].as_str().unwrap().contains("jade"));
        q.chars = text.chars().count();
        assert_eq!(recall(view, &q).await.unwrap().note.unwrap().text, text);
        q.chars -= 1;
        assert!(recall(view, &q).await.unwrap().note.is_none());
        view.apply(
            owner,
            &Batch {
                fallen: vec![record(if inline { 3 } else { 7 })],
                upto: Mark {
                    record: 7,
                    withdrawal: 1,
                },
                ..Batch::default()
            },
        )
        .await
        .unwrap();
        let surviving = recall(view, &q).await.unwrap().note.unwrap();
        assert!(
            surviving.text.contains("amber")
                && surviving.text.contains("jade")
                && !surviving.text.contains("violet")
        );
    }
    view.clear(owner).await.unwrap();
}
