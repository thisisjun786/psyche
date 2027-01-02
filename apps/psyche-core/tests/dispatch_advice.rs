// SPDX-License-Identifier: AGPL-3.0-only
use psys::{
    completion::{Goal, Outcome, Status, Step, advice::*},
    live::App,
};
use psys_outlets::{At, BoxFuture, Owner, judgment::*};
use psys_runtime::judgment::{JudgmentHost, JudgmentReceipt, JudgmentRunner};
use psys_types::Cancel;
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
    },
    time::Duration,
};

const POOL: &[Worker] = &[
    Worker {
        id: "staff",
        role: "editor",
        model: "base",
        tier: Tier::Standard,
        cost: 2,
        external: false,
    },
    Worker {
        id: "peer",
        role: "reviewer",
        model: "expert",
        tier: Tier::Complex,
        cost: 5,
        external: true,
    },
    Worker {
        id: "quick",
        role: "reader",
        model: "small",
        tier: Tier::Lightweight,
        cost: 1,
        external: false,
    },
];

fn reviews() -> Goal {
    Goal::report("report", vec![Step::value("a", "A"), Step::value("b", "B")])
}

fn policy(budget: u64) -> Policy<'static> {
    Policy {
        pool: POOL,
        budget: Some(budget),
        timeout: Duration::from_millis(100),
    }
}

fn scope() -> JudgmentScope {
    JudgmentScope {
        owner: Owner::new("desk", "reader", "agent").unwrap(),
        visibility_scope: "dispatch".into(),
        reference_timestamp: At(42),
        source_revision: 1,
        model_path: "judge".into(),
        deadline: At(u64::MAX),
    }
}

#[derive(Default)]
struct Host {
    stale: AtomicBool,
    receipts: AtomicUsize,
    stopped: AtomicBool,
}

impl JudgmentHost for Host {
    fn is_current(&self, bound: &JudgmentScope) -> bool {
        bound == &scope() && !self.stale.load(SeqCst)
    }
    fn record(&self, _: &JudgmentScope, _: &JudgmentReceipt) {
        self.receipts.fetch_add(1, SeqCst);
    }
    fn alert_and_stop(&self, _: &JudgmentScope) {
        self.stopped.store(true, SeqCst);
    }
}

#[tokio::test(start_paused = true)]
async fn stale_scope_cannot_fall_back_to_a_standard_worker() {
    let runner = JudgmentRunner::new(None, Arc::new(Host::default()));
    let stale = JudgmentScope {
        source_revision: 2,
        ..scope()
    };
    assert!(
        reviews()
            .advise(policy(8), Some((&runner, stale)), &Cancel::default())
            .await
            .unwrap()
            .is_none()
    );
}

struct Script(&'static str, Arc<Host>);

impl JudgmentProvider for Script {
    fn model_path(&self) -> &str {
        "judge"
    }
    fn batch_cap(&self) -> std::num::NonZeroUsize {
        16.try_into().unwrap()
    }

    fn send<'a>(
        &'a self,
        questions: &'a [JudgmentQuestion],
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, JudgmentResponse> {
        Box::pin(async move {
            assert!(
                questions
                    .iter()
                    .all(|q| q.scope == scope() && q.depends_on.is_none())
            );
            assert_eq!(questions[0].primitive, Primitive::Noul);
            if self.0 == "inspect" {
                assert_eq!(questions.len(), 5);
                let sent = format!("{questions:?}");
                for visible in ["report", "reviewer", "Complex", "external", "budget", "8"] {
                    assert!(sent.contains(visible), "missing {visible}");
                }
                assert!(!sent.contains("secret"));
            }
            match self.0 {
                "pending" => std::future::pending().await,
                "stale" => self.1.stale.store(true, SeqCst),
                "cancel" => cancel.cancel(),
                _ => (),
            }
            let mut answers = vec![(
                questions[0].id,
                Judgment::Noul {
                    yes: if self.0 == "decline" { 0.01 } else { 0.99 },
                },
            )];
            for (i, q) in questions.iter().enumerate().skip(1) {
                let Primitive::Choice { options } = &q.primitive else {
                    panic!("expected choice")
                };
                let index = match (i, self.0) {
                    (1, "solo") => 0,
                    (1, "chain") => 2,
                    (1, _) => 1,
                    (_, "overflow") => 1,
                    (_, "filtered") => {
                        assert!(options.iter().all(|o| !o.contains("peer")));
                        3 // first effort of the remaining lightweight worker
                    }
                    (2, _) => 5, // external reviewer, high
                    (3, _) => 6, // lightweight reader, low
                    _ => 1,      // standard editor, medium
                };
                let mut probabilities = vec![0.; options.len()];
                probabilities[index] = 1.;
                if i == 2 {
                    match self.0 {
                        "alien" => {
                            probabilities.fill(0.);
                            probabilities.push(1.);
                        }
                        "unsure" => {
                            probabilities[index] = 0.6;
                            probabilities[0] = 0.4;
                        }
                        "nan" => probabilities[index] = f32::NAN,
                        _ => (),
                    }
                }
                answers.push((q.id, Judgment::Choice { probabilities }));
            }
            answers.reverse();
            match self.0 {
                "missing" => {
                    answers.pop();
                }
                "unknown" => answers[0].0 = u64::MAX,
                "wrong" => answers[0].1 = Judgment::Noul { yes: 1. },
                _ => (),
            }
            JudgmentResponse {
                provenance: Default::default(),
                answers: if self.0 == "outage" {
                    Err(ProviderError::GatewayOutage)
                } else {
                    Ok(answers)
                },
                usage: None,
            }
        })
    }
}

fn runner(mode: &'static str) -> (JudgmentRunner, Arc<Host>) {
    let host = Arc::new(Host::default());
    let script = Arc::new(Script(mode, host.clone()));
    (JudgmentRunner::new(Some(script), host.clone()), host)
}

async fn advise(goal: &Goal, budget: u64, mode: &'static str) -> Option<Advice<'static>> {
    let (judge, host) = runner(mode);
    let result = goal
        .advise(policy(budget), Some((&judge, scope())), &Cancel::default())
        .await
        .unwrap();
    assert_eq!(host.receipts.load(SeqCst), 1);
    assert_eq!(host.stopped.load(SeqCst), mode == "outage");
    result
}

#[tokio::test(start_paused = true)]
async fn one_batch_preserves_host_routes_edges_and_prices_without_file_or_delivery_data() {
    let mut goal = reviews();
    goal.steps[0] = Step::value("a", "secret file contents");
    goal.steps[2].send_to = Some("secret destination".into());
    goal.steps.rotate_right(1);
    let advice = advise(&goal, 8, "inspect").await.unwrap();
    assert_eq!(advice.shape, Shape::Parallel);
    assert_eq!(advice.cost, 8);
    assert!(advice.judged);
    assert_eq!(advice.steps["a"].worker.model, "expert");
    assert_eq!(advice.steps["a"].worker.tier, Tier::Complex);
    assert!(advice.steps["a"].worker.external);
    assert_eq!(advice.steps["a"].effort, Effort::High);
    assert_eq!(advice.steps["b"].worker.id, "quick");
    assert_eq!(advice.steps["b"].effort, Effort::Low);
    assert_eq!(advice.steps["report"].requires, ["a", "b"]);
    assert_eq!(advice.steps["report"].worker.role, "editor");
}

fn standard(advice: Advice<'_>) {
    assert!(!advice.judged);
    assert_eq!(advice.shape, Shape::Sequential);
    assert!(
        advice
            .steps
            .values()
            .all(|s| s.effort == Effort::Medium && s.worker.tier == Tier::Standard)
    );
    assert_eq!(advice.cost, 2 * advice.steps.len() as u64);
}

#[tokio::test(start_paused = true)]
async fn malformed_uncertain_or_over_budget_advice_falls_back_as_a_unit_or_holds() {
    for mode in [
        "alien", "unsure", "nan", "missing", "unknown", "wrong", "solo",
    ] {
        standard(advise(&reviews(), 8, mode).await.unwrap());
    }
    standard(advise(&reviews(), 7, "parallel").await.unwrap());
    standard(
        reviews()
            .advise(policy(6), None, &Cancel::default())
            .await
            .unwrap()
            .unwrap(),
    );
    assert!(advise(&reviews(), 5, "parallel").await.is_none());
    assert_eq!(advise(&reviews(), 4, "filtered").await.unwrap().cost, 3);
    for mode in ["decline", "stale", "cancel", "outage"] {
        assert!(advise(&reviews(), 8, mode).await.is_none(), "{mode}");
    }
}

#[tokio::test(start_paused = true)]
async fn timeout_falls_back_and_pre_cancelled_work_never_sends() {
    let start = tokio::time::Instant::now();
    standard(advise(&reviews(), 8, "pending").await.unwrap());
    assert_eq!(start.elapsed(), policy(8).timeout);
    let (judge, host) = runner("parallel");
    let cancel = Cancel::default();
    let expired = Policy {
        timeout: Duration::ZERO,
        ..policy(8)
    };
    standard(
        reviews()
            .advise(expired, Some((&judge, scope())), &cancel)
            .await
            .unwrap()
            .unwrap(),
    );
    let task = psys::completion::Task {
        id: "a".into(),
        inputs: Default::default(),
        output: Default::default(),
        cancel: cancel.clone(),
    };
    let advice = advise(&reviews(), 8, "parallel").await.unwrap();
    assert!(advice.for_task(&task).is_some());
    cancel.cancel();
    assert!(advice.for_task(&task).is_none());
    assert!(
        reviews()
            .advise(policy(8), Some((&judge, scope())), &cancel)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(host.receipts.load(SeqCst), 0);
}

#[tokio::test(start_paused = true)]
async fn solo_and_sequential_plans_must_match_the_graph() {
    let solo = Goal {
        steps: vec![Step::value("a", "a")],
    };
    assert_eq!(advise(&solo, 5, "solo").await.unwrap().shape, Shape::Solo);
    let chain = Goal::report("b", solo.steps);
    let advice = advise(&chain, 6, "chain").await.unwrap();
    assert_eq!(advice.shape, Shape::Sequential);
    assert_eq!(advice.steps["b"].requires, ["a"]);
    assert_eq!(advice.cost, 6);
    standard(advise(&chain, 6, "parallel").await.unwrap());
}

#[tokio::test(start_paused = true)]
async fn a_host_without_a_limit_gets_the_plan_whatever_it_costs() {
    let pool = POOL.iter().map(|w| Worker {
        cost: w.cost * 1_000_000_000,
        ..*w
    });
    let pool: Vec<_> = pool.collect();
    let open = || Policy {
        pool: &pool,
        budget: None,
        ..policy(0)
    };
    let (judge, _) = runner("parallel");
    let (reviews, cancel) = (reviews(), Cancel::default());
    let judged = reviews.advise(open(), Some((&judge, scope())), &cancel);
    assert_eq!(judged.await.unwrap().unwrap().shape, Shape::Parallel);
    let usual = reviews.advise(open(), None, &cancel);
    assert!(usual.await.unwrap().is_some());
}

#[tokio::test(start_paused = true)]
async fn total_cost_overflow_holds_even_the_fallback() {
    let pool = [Worker {
        cost: u64::MAX,
        ..POOL[0]
    }];
    let (judge, host) = runner("overflow");
    let policy = Policy {
        pool: &pool,
        ..policy(u64::MAX)
    };
    assert!(
        reviews()
            .advise(policy, Some((&judge, scope())), &Cancel::default())
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(host.receipts.load(SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn a_recommended_report_waits_for_both_verified_reviews() {
    let dir = tempfile::tempdir().unwrap();
    let records = App::default()
        .work_records(&dir.path().join("sessions"))
        .await
        .unwrap();
    let advice = advise(&reviews(), 8, "parallel").await.unwrap();
    let mut started = Vec::new();
    for fail in [true, false] {
        let progress = records
            .orchestrate(
                "reviews",
                dir.path(),
                reviews(),
                Cancel::default(),
                |mut task| {
                    let assignment = advice.for_task(&task).unwrap();
                    started.push(assignment.worker.id);
                    if task.id == "report" {
                        let saved = task.inputs.remove("a").unwrap();
                        assert!(advice.for_task(&task).is_none());
                        task.inputs.insert("a".into(), saved);
                    }

                    async move {
                        let bytes = match task.id.as_str() {
                            "a" if fail => return Outcome::Failed,
                            "a" => b"A".to_vec(),
                            "b" => b"B".to_vec(),
                            "report" => [
                                task.inputs.remove("a").unwrap(),
                                task.inputs.remove("b").unwrap(),
                            ]
                            .concat(),
                            _ => unreachable!(),
                        };
                        std::fs::write(task.output, bytes).unwrap();
                        Outcome::Done
                    }
                },
                |_| None,
            )
            .await
            .unwrap();
        if fail {
            assert_eq!(progress.states["report"], Status::Blocked);
            assert_eq!(started, ["peer", "quick"]);
        } else {
            assert!(progress.complete());
            assert_eq!(started, ["peer", "quick", "peer", "staff"]);
        }
    }
}
