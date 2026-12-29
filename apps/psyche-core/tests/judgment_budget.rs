// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use psyche_model::budget::{Budget, Limits};
use psyche_outlets::{
    At, BoxFuture, Cancel, Owner,
    budget::{Charge, Completion, Deferred, Task},
    judgment::*,
};
use psyche_runtime::judgment::{JudgmentHost, JudgmentReceipt, JudgmentRunner};
use std::{
    num::NonZeroUsize,
    sync::{Arc, Mutex},
};

#[derive(Default)]
struct Host {
    sends: Mutex<Vec<u64>>,
    receipts: Mutex<Vec<JudgmentReceipt>>,
}

impl JudgmentHost for Host {
    fn is_current(&self, _: &JudgmentScope) -> bool {
        true
    }
    fn record(&self, _: &JudgmentScope, receipt: &JudgmentReceipt) {
        self.receipts.lock().unwrap().push(receipt.clone());
    }
    fn alert_and_stop(&self, _: &JudgmentScope) {
        panic!("a single timeout should not stop the session");
    }
}

struct Script {
    host: Arc<Host>,
    limit_ms: u64,
}

impl JudgmentProvider for Script {
    fn model_path(&self) -> &str {
        "clef"
    }
    fn batch_cap(&self) -> NonZeroUsize {
        NonZeroUsize::MIN
    }
    fn time_limit_ms(&self) -> u64 {
        self.limit_ms
    }
    fn send<'a>(
        &'a self,
        questions: &'a [JudgmentQuestion],
        _: &'a Cancel,
    ) -> BoxFuture<'a, JudgmentResponse> {
        let id = questions[0].id;
        self.host.sends.lock().unwrap().push(id);
        Box::pin(async move {
            if id != 3 {
                return std::future::pending().await;
            }
            JudgmentResponse {
                answers: Ok(vec![(id, Judgment::Noul { yes: 0.9 })]),
                usage: Some(JudgmentUsage {
                    tokens: psyche_types::Usage {
                        input: Some(7),
                        output: Some(1),
                        ..Default::default()
                    },
                    cost_micros: Some(12),
                }),
            }
        })
    }
}

fn batch(id: u64) -> JudgmentBatchRequest {
    JudgmentBatchRequest {
        questions: vec![JudgmentQuestion {
            id,
            scope: JudgmentScope {
                owner: Owner::new("desk", "reader", "agent").unwrap(),
                visibility_scope: "private".into(),
                reference_timestamp: At(42),
                source_revision: 1,
                model_path: "clef".into(),
                deadline: At(u64::MAX),
            },
            prompt: "Is this relevant?".into(),
            primitive: Primitive::Noul,
            min_confidence: 0.7,
            depends_on: None,
        }],
    }
}

#[tokio::test(start_paused = true)]
async fn interrupted_judgments_spend_one_call_each_and_leave_the_worker_alone() {
    let dir = tempfile::tempdir().unwrap();
    let budget = Arc::new(
        Budget::open(
            &dir.path().join("ledger"),
            Limits {
                window_seconds: None,
                tokens: 100,
                cost_micros: None,
                calls: 5,
                retries: 0,
            },
        )
        .unwrap(),
    );
    let host = Arc::<Host>::default();
    let runner = |limit_ms| {
        JudgmentRunner::new(
            Some(Arc::new(Script {
                host: host.clone(),
                limit_ms,
            })),
            host.clone(),
        )
        .with_budget(budget.clone())
    };
    let normal = runner(60_000);
    let short = runner(25);
    let worker = budget.begin(Task::Memory).unwrap();
    let cancel = Cancel::default();
    let mut call = normal.judge(batch(1), &cancel);
    tokio::select! {
        biased;
        result = &mut call => panic!("expected pending send, got {result:?}"),
        _ = std::future::ready(()) => (),
    }
    let active = Cancel::default();
    assert_eq!(
        short.judge(batch(2), &active).await.unwrap(),
        [Err(FallbackReason::BudgetDeferred(Deferred::Busy))]
    );
    assert_eq!(*host.sends.lock().unwrap(), [1]);
    assert!(host.receipts.lock().unwrap().is_empty());
    cancel.cancel();
    assert_eq!(call.await, Err(JudgmentError::Cancelled));
    assert_eq!(budget.totals(Task::Judgment).calls, 1);
    let before = tokio::time::Instant::now();
    assert_eq!(
        short.judge(batch(2), &active).await.unwrap(),
        [Err(FallbackReason::TimedOut)]
    );
    assert_eq!(before.elapsed(), std::time::Duration::from_millis(25));
    assert_eq!(budget.totals(Task::Judgment).calls, 2);
    assert_eq!(budget.begin(Task::World).err(), Some(Deferred::Busy));
    assert!(normal.judge(batch(3), &active).await.unwrap()[0].is_ok());
    assert_eq!(
        normal.judge(batch(4), &active).await.unwrap(),
        [Err(FallbackReason::BudgetDeferred(Deferred::Calls))]
    );

    assert_eq!(*host.sends.lock().unwrap(), [1, 2, 3]);
    let receipts = host.receipts.lock().unwrap();
    assert_eq!(receipts.len(), 3);
    assert_eq!(receipts[0].outcomes, Err(JudgmentError::Cancelled));
    assert_eq!(
        receipts[1].outcomes,
        Ok(vec![Err(FallbackReason::TimedOut)])
    );
    assert!(receipts[0].usage.is_none() && receipts[1].usage.is_none());
    assert_eq!(receipts[2].outcomes, Ok(vec![Ok(())]));
    let totals = budget.totals(Task::Judgment);
    assert_eq!(
        (totals.calls, totals.tokens, totals.cost_micros),
        (3, 8, 12)
    );
    assert!(totals.incomplete && totals.unknown_cost);

    worker.finish(Charge::default(), Completion::Completed);
    for task in [Task::World, Task::Foreground] {
        budget
            .begin(task)
            .unwrap()
            .finish(Charge::default(), Completion::Completed);
        assert_eq!(budget.totals(task).calls, 1);
    }
}
