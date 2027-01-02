// SPDX-License-Identifier: AGPL-3.0-only
//! Exercise both engine hooks against the same unconfigured Icarus runner.
use psys_behavior::advice::{Proactivity, Reason, speak_first};
use psys_cognition::mind::{
    claim::{Moment, Ref},
    ports::{Batch, Mark, Said, View},
    recall::{MemoryView, Query, TypedJudge, recall},
};
use psys_outlets::{At, Owner, judgment::JudgmentScope};
use psys_runtime::judgment::{JudgmentHost, JudgmentReceipt, JudgmentRunner};
use std::sync::Arc;

struct Local(JudgmentScope);

impl JudgmentHost for Local {
    fn is_current(&self, scope: &JudgmentScope) -> bool {
        scope == &self.0
    }
    fn record(&self, _: &JudgmentScope, _: &JudgmentReceipt) {
        panic!("an absent provider must not incur usage");
    }
    fn alert_and_stop(&self, _: &JudgmentScope) {
        panic!("missing configuration is not an outage");
    }
}

#[tokio::test]
async fn missing_judgment_model_keeps_recall_and_abstains_on_action() {
    let owner = Owner::new("desk", "reader", "agent").unwrap();
    let scope = JudgmentScope {
        owner: owner.clone(),
        visibility_scope: "private".into(),
        reference_timestamp: At(2),
        source_revision: 1,
        model_path: "clef".into(),
        deadline: At(u64::MAX),
    };
    let runner = Arc::new(JudgmentRunner::new(None, Arc::new(Local(scope.clone()))));
    let view = MemoryView::default();
    let line = Said {
        of: None,
        utc_offset_min: None,
        source: Ref {
            id: "line-1".into(),
            revision: 1,
        },
        session: "s".into(),
        place: 1,
        speaker: "reader".into(),
        person: true,
        other: false,
        at: Moment(1),
        text: "The rose is red".into(),
    };
    view.apply(
        &owner,
        &Batch {
            said: vec![(line, vec![0., 1.])],
            upto: Mark {
                record: 1,
                withdrawal: 0,
            },
            ..Batch::default()
        },
    )
    .await
    .unwrap();
    let mut query = Query::new(&owner, "rose", Moment(2));
    let baseline = recall(&view, &query).await.unwrap();
    assert!(baseline.note.is_some());
    let judge = TypedJudge::new(runner.clone(), scope.clone(), query.scope, 0.7);
    query.judge = Some(&judge);
    let fallback = recall(&view, &query).await.unwrap();
    assert_eq!(fallback.ranking.hits, baseline.ranking.hits);
    assert_eq!(fallback.note, baseline.note);
    assert_eq!(
        speak_first(
            runner.as_ref(),
            scope,
            Proactivity::Balanced,
            query.question,
            0.7,
            &query.cancel
        )
        .await
        .unwrap()
        .reason,
        Reason::Unavailable
    );
    assert!(!query.cancel.is_cancelled());
}
