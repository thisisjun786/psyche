// SPDX-License-Identifier: AGPL-3.0-only
use psyche_outlets::{
    At, BoxFuture, Cancel, Owner,
    budget::{Allowance, Charge, Completion, Deferred, Settle, Task},
    judgment::*,
};
use psyche_runtime::judgment::*;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering::SeqCst},
};

fn question(id: u64) -> JudgmentQuestion {
    JudgmentQuestion {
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
    }
}

#[test]
fn rejects_mixed_or_dependent_work_before_sending() {
    for change in 0..8 {
        let mut q = question(2);
        match change {
            0 => q.scope.owner = Owner::new("desk", "other", "agent").unwrap(),
            1 => q.scope.visibility_scope = "public".into(),
            2 => q.scope.reference_timestamp = At(43),
            3 => q.scope.source_revision += 1,
            4 => q.scope.model_path = "jev".into(),
            5 => q.scope.deadline = At(1234),
            6 => q.depends_on = Some(1),
            _ => q.id = 1,
        }
        assert_eq!(
            JudgmentBatchRequest {
                questions: vec![question(1), q]
            }
            .validate(),
            Err(JudgmentError::InvalidRequest)
        );
    }
}

#[derive(Default)]
struct Host {
    sends: std::sync::atomic::AtomicUsize,
    stale: AtomicBool,
    alerts: std::sync::atomic::AtomicUsize,
    receipts: Mutex<Vec<JudgmentReceipt>>,
    sent: Mutex<Vec<JudgmentQuestion>>,
}
impl JudgmentHost for Host {
    fn is_current(&self, scope: &JudgmentScope) -> bool {
        scope.source_revision == 1 && !self.stale.load(SeqCst)
    }
    fn record(&self, _: &JudgmentScope, receipt: &JudgmentReceipt) {
        self.receipts.lock().unwrap().push(receipt.clone());
    }
    fn alert_and_stop(&self, _: &JudgmentScope) {
        self.alerts.fetch_add(1, SeqCst);
    }
}

struct Script(&'static str, Arc<Host>);
impl JudgmentProvider for Script {
    fn model_path(&self) -> &str {
        "clef"
    }
    fn batch_cap(&self) -> std::num::NonZeroUsize {
        2.try_into().unwrap()
    }
    fn time_limit_ms(&self) -> u64 {
        if self.0 == "expired" { 0 } else { 500 }
    }
    fn supports_box(&self) -> bool {
        self.0 == "vision"
    }
    fn send<'a>(
        &'a self,
        questions: &'a [JudgmentQuestion],
        _: &'a Cancel,
    ) -> BoxFuture<'a, JudgmentResponse> {
        self.1.sent.lock().unwrap().extend_from_slice(questions);
        self.1.sends.fetch_add(1, SeqCst);
        Box::pin(async move {
            match self.0 {
                "pending" => std::future::pending().await,
                "late" => std::thread::sleep(std::time::Duration::from_millis(70)),
                "racing" | "racing-outage" => tokio::task::yield_now().await,
                "concurrent" if questions[0].id == 1 => std::future::pending().await,
                "stale" => self.1.stale.store(true, SeqCst),
                "partial" if questions[0].id == 3 => {
                    return JudgmentResponse {
                        answers: Err(ProviderError::Transient),
                        usage: None,
                    };
                }
                _ => (),
            }
            let mut answers = questions
                .iter()
                .rev()
                .map(|q| {
                    (
                        q.id,
                        match q.primitive {
                            Primitive::Noul => Judgment::Noul {
                                yes: if self.0 == "unsure" { 0.51 } else { 0.9 },
                            },
                            Primitive::Choice { .. } => Judgment::Choice {
                                probabilities: vec![0.8, 0.2],
                            },
                            Primitive::Score { .. } => Judgment::Score {
                                probabilities: vec![0.2, 0.8],
                            },
                            Primitive::Box { .. } => Judgment::Box {
                                image_index: 0,
                                bounds: [0.1, 0.1, 0.5, 0.6],
                                confidence: 0.95,
                            },
                        },
                    )
                })
                .collect::<Vec<_>>();
            match self.0 {
                "missing" => {
                    answers.pop();
                }
                "duplicate" => answers[0].0 = answers[1].0,
                "alien" => answers[0].0 = 999,
                "refused" => answers.iter_mut().for_each(|a| a.1 = Judgment::Refused),
                _ => (),
            }
            JudgmentResponse {
                answers: match self.0 {
                    "down" | "concurrent" | "racing-outage" => Err(ProviderError::GatewayOutage),
                    "billed" => Err(ProviderError::Transient),
                    "unsupported" => Err(ProviderError::Unsupported),
                    _ => Ok(answers),
                },
                usage: Some(JudgmentUsage {
                    tokens: psyche_types::Usage {
                        input: Some(questions.len() as u64),
                        ..Default::default()
                    },
                    cost_micros: Some(10),
                }),
            }
        })
    }
}

fn runner(mode: &'static str) -> (JudgmentRunner, Arc<Host>) {
    let host = Arc::<Host>::default();
    let provider =
        (mode != "none").then(|| Arc::new(Script(mode, host.clone())) as Arc<dyn JudgmentProvider>);
    (JudgmentRunner::new(provider, host.clone()), host)
}
fn batch(n: u64) -> JudgmentBatchRequest {
    JudgmentBatchRequest {
        questions: (1..=n).map(question).collect(),
    }
}

/// The rules a host's ledger applies to one session, kept in memory. The
/// durable ledger is tested where it is implemented.
struct Ledger {
    calls: u64,
    state: Mutex<LedgerState>,
}

#[derive(Default)]
struct LedgerState {
    reserved: bool,
    calls: u64,
    pending: Vec<Task>,
    settled: Vec<(Task, Charge, Completion)>,
}

#[derive(Default)]
struct Totals {
    calls: usize,
    tokens: u64,
    cost_micros: u64,
    incomplete: bool,
}

impl Ledger {
    fn totals(&self, task: Task) -> Totals {
        let state = self.state.lock().unwrap();
        let settled = state.settled.iter().filter(|row| row.0 == task);
        settled.fold(Totals::default(), |sum, (_, charge, _)| Totals {
            calls: sum.calls + 1,
            tokens: sum.tokens + charge.tokens,
            cost_micros: sum.cost_micros + charge.cost_micros.unwrap_or(0),
            incomplete: sum.incomplete | charge.incomplete,
        })
    }

    fn completions(&self) -> Vec<Completion> {
        let state = self.state.lock().unwrap();
        state.settled.iter().map(|row| row.2).collect()
    }
}

impl Allowance for Ledger {
    fn reserve_judgments(&self) {
        self.state.lock().unwrap().reserved = true;
    }

    fn admit(self: Arc<Self>, task: Task) -> Result<Box<dyn Settle>, Deferred> {
        let mut state = self.state.lock().unwrap();
        // One judgment and one other send may be outstanding together.
        let judged = |t: Task| t == Task::Judgment;
        if state.pending.iter().any(|&t| judged(t) == judged(task)) {
            return Err(Deferred::Busy);
        }
        if state.calls >= self.calls {
            return Err(Deferred::Calls);
        }
        state.calls += 1;
        state.pending.push(task);
        drop(state);
        Ok(Box::new(Permit(self, task)))
    }
}

struct Permit(Arc<Ledger>, Task);

impl Settle for Permit {
    fn settle(self: Box<Self>, charge: Charge, completion: Completion) {
        let mut state = self.0.state.lock().unwrap();
        state.pending.retain(|&task| task != self.1);
        state.settled.push((self.1, charge, completion));
    }
}

fn call_budget(calls: u64) -> Arc<Ledger> {
    Arc::new(Ledger {
        calls,
        state: Mutex::default(),
    })
}

#[tokio::test]
async fn cancelling_a_judgment_frees_only_its_slot_while_memory_is_running() {
    let budget = call_budget(3);
    let memory = budget.clone().admit(Task::Memory).unwrap();
    let (waiting, host) = runner("pending");
    let waiting = waiting.with_budget(budget.clone());
    let (ready, next_host) = runner("vision");
    let ready = ready.with_budget(budget.clone());
    let cancel = Cancel::default();
    let mut call = waiting.judge(batch(1), &cancel);
    tokio::select! {
        biased;
        result = &mut call => panic!("expected an in-flight judgment, got {result:?}"),
        _ = std::future::ready(()) => (),
    }
    assert_eq!(host.sends.load(SeqCst), 1);
    assert_eq!(
        ready.judge(batch(1), &Cancel::default()).await.unwrap(),
        vec![Err(FallbackReason::BudgetDeferred(Deferred::Busy))]
    );
    assert!(next_host.receipts.lock().unwrap().is_empty());
    cancel.cancel();
    assert_eq!(call.await, Err(JudgmentError::Cancelled));
    assert_eq!(host.receipts.lock().unwrap().len(), 1);
    assert_eq!(
        budget.clone().admit(Task::World).err(),
        Some(Deferred::Busy)
    );

    let results = ready.judge(batch(3), &Cancel::default()).await.unwrap();
    assert!(budget.state.lock().unwrap().reserved);
    assert_eq!(
        budget.completions(),
        [Completion::Interrupted, Completion::Completed]
    );
    assert!(results[0].is_ok() && results[1].is_ok());
    assert_eq!(
        results[2],
        Err(FallbackReason::BudgetDeferred(Deferred::Calls))
    );
    assert_eq!(next_host.sends.load(SeqCst), 1);
    assert_eq!(next_host.receipts.lock().unwrap().len(), 1);
    let totals = budget.totals(Task::Judgment);
    assert_eq!(
        (totals.calls, totals.tokens, totals.incomplete),
        (2, 2, true)
    );
    memory.settle(Charge::default(), Completion::Completed);
    assert_eq!(
        budget.clone().admit(Task::Summary).err(),
        Some(Deferred::Calls)
    );
}

#[tokio::test]
async fn budget_defers_before_the_second_chunk_and_preserves_the_first_charge() {
    let budget = call_budget(1);
    let (runner, host) = runner("vision");
    let runner = runner.with_budget(budget.clone());
    let outcomes = runner.judge(batch(3), &Cancel::default()).await.unwrap();
    assert!(outcomes[0].is_ok() && outcomes[1].is_ok());
    assert_eq!(
        outcomes[2],
        Err(FallbackReason::BudgetDeferred(
            psyche_types::BudgetStop::Calls
        ))
    );
    let cancelled = Cancel::default();
    cancelled.cancel();
    assert_eq!(
        runner.judge(batch(1), &cancelled).await,
        Err(JudgmentError::Cancelled)
    );
    let mut expired = batch(1);
    expired.questions[0].scope.deadline = At(0);
    assert_eq!(
        runner.judge(expired, &Cancel::default()).await.unwrap(),
        vec![Err(FallbackReason::TimedOut)]
    );
    assert_eq!(host.sends.load(SeqCst), 1);
    assert_eq!(host.receipts.lock().unwrap().len(), 1);
    let totals = budget.totals(Task::Judgment);
    assert_eq!((totals.tokens, totals.cost_micros), (2, 10));
}

#[tokio::test]
async fn transient_failure_charges_reported_usage_once() {
    let budget = call_budget(1);
    let (runner, _) = runner("billed");
    let runner = runner.with_budget(budget.clone());
    assert_eq!(
        runner.judge(batch(1), &Cancel::default()).await.unwrap(),
        vec![Err(FallbackReason::Transient)]
    );
    let totals = budget.totals(Task::Judgment);
    assert_eq!((totals.tokens, totals.cost_micros), (1, 10));
    assert_eq!(budget.completions(), [Completion::Failed]);
}

#[tokio::test(start_paused = true)]
async fn a_slow_provider_gets_the_time_it_asks_for_and_its_own_budget_reason() {
    struct Slow(Result<(), Deferred>);
    impl JudgmentProvider for Slow {
        fn model_path(&self) -> &str {
            "clef"
        }
        fn batch_cap(&self) -> std::num::NonZeroUsize {
            1.try_into().unwrap()
        }
        fn time_limit_ms(&self) -> u64 {
            60_000
        }
        fn send<'a>(
            &'a self,
            questions: &'a [JudgmentQuestion],
            _: &'a Cancel,
        ) -> BoxFuture<'a, JudgmentResponse> {
            Box::pin(async move {
                tokio::time::sleep(std::time::Duration::from_secs(20)).await;
                JudgmentResponse {
                    answers: self
                        .0
                        .map(|()| vec![(questions[0].id, Judgment::Noul { yes: 0.9 })])
                        .map_err(ProviderError::BudgetDeferred),
                    usage: None,
                }
            })
        }
    }
    for (reply, expected) in [
        (Ok(()), Ok(Judgment::Noul { yes: 0.9 })),
        (
            Err(Deferred::Tokens),
            Err(FallbackReason::BudgetDeferred(Deferred::Tokens)),
        ),
    ] {
        let host = Arc::<Host>::default();
        let runner = JudgmentRunner::new(Some(Arc::new(Slow(reply))), host.clone());
        let outcomes = runner.judge(batch(2), &Cancel::default()).await.unwrap();
        assert_eq!(outcomes, [expected.clone(), expected]);
        // A closed budget is not asked again for the next chunk.
        let sends = host.receipts.lock().unwrap().len();
        assert_eq!(sends, if reply.is_ok() { 2 } else { 1 });
    }
}

#[tokio::test]
async fn judgment_prompts_are_masked_before_the_provider_sees_them() {
    let (runner, host) = runner("vision");
    let budget = call_budget(1);
    let runner = runner
        .with_hidden(vec!["restricted term".into()])
        .with_budget(budget.clone());
    let mut request = batch(2);
    request.questions[0].prompt = [
        "Compare restricted term\npassword: spring882\n4111 1111 ",
        "1111 1111\naccount number: 98237",
        "065432\n900101-",
        "1234567",
    ]
    .concat();
    runner.judge(request, &Cancel::default()).await.unwrap();
    assert_eq!(budget.totals(Task::Judgment).tokens, 2);
    let sent = host.sent.lock().unwrap();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[1], question(2));
    assert!(sent[0].prompt.starts_with("Compare"));
    assert!(!sent[0].prompt.contains("restricted term"));
    for fragment in [
        "spring882",
        "4111 1111",
        "98237",
        "065432",
        "900101",
        "1234567",
    ] {
        assert!(
            !sent[0].prompt.contains(fragment),
            "sensitive judgment prompt"
        );
    }
}

#[tokio::test]
async fn a_protected_judgment_field_blocks_even_the_first_chunk() {
    for case in 0..5 {
        let (runner, host) = runner("vision");
        let mut request = batch(3);
        match case {
            0 => {
                request.questions[2].primitive = Primitive::Choice {
                    options: vec!["password: spring882".into(), "other".into()],
                }
            }
            1 => {
                request.questions[2].primitive = Primitive::Box {
                    images: vec!["https://user:pass@example.com/frame".into()],
                }
            }
            2 => {
                for q in &mut request.questions {
                    q.scope.visibility_scope = "account number: 98237065432".into();
                }
            }
            3 => {
                request.questions[1].prompt = "4111 1111 ".into();
                request.questions[2].prompt = "1111 1111".into();
            }
            _ => {
                request.questions[2].prompt = "4111 1111 ".into();
                request.questions[2].primitive = Primitive::Choice {
                    options: vec!["1111 1111".into(), "other".into()],
                };
            }
        }
        assert_eq!(
            runner.judge(request, &Cancel::default()).await,
            Err(JudgmentError::InvalidRequest)
        );
        assert!(host.sent.lock().unwrap().is_empty());
        assert!(host.receipts.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn chunks_reconcile_and_restore_question_order() {
    let (runner, host) = runner("vision");
    let mut request = batch(5);
    request.questions[1].primitive = Primitive::Choice {
        options: vec!["one".into(), "two".into()],
    };
    request.questions[2].primitive = Primitive::Score { grades: vec![1, 6] };
    request.questions[3].primitive = Primitive::Box {
        images: vec!["frame".into()],
    };
    let out = runner.judge(request, &Cancel::default()).await.unwrap();
    assert!(matches!(out[0], Ok(Judgment::Noul { .. })));
    assert!(matches!(out[1], Ok(Judgment::Choice { .. })));
    assert!((out[2].as_ref().unwrap().expected_value(&[1, 6]).unwrap() - 5.0).abs() < 1e-6);
    assert!(matches!(out[3], Ok(Judgment::Box { .. })));
    let receipts = host.receipts.lock().unwrap();
    assert_eq!(
        receipts
            .iter()
            .map(|r| r.question_ids.clone())
            .collect::<Vec<_>>(),
        [vec![1, 2], vec![3, 4], vec![5]]
    );
    assert_eq!(
        receipts
            .iter()
            .map(|r| r.usage.as_ref().unwrap().cost_micros.unwrap())
            .sum::<u64>(),
        30
    );
    assert_eq!(
        receipts
            .iter()
            .map(|r| r.usage.as_ref().unwrap().tokens.input.unwrap())
            .sum::<u64>(),
        5
    );
}

#[tokio::test]
async fn fallback_is_explicit_and_scoped() {
    for (mode, reason) in [
        ("none", FallbackReason::Unconfigured),
        ("pending", FallbackReason::TimedOut),
        ("billed", FallbackReason::Transient),
        ("unsure", FallbackReason::LowConfidence),
        ("missing", FallbackReason::InvalidResponse),
        ("duplicate", FallbackReason::InvalidResponse),
        ("alien", FallbackReason::InvalidResponse),
        ("refused", FallbackReason::Refused),
        ("unsupported", FallbackReason::UnsupportedPrimitive),
    ] {
        let (runner, host) = runner(mode);
        assert_eq!(
            runner.judge(batch(2), &Cancel::default()).await.unwrap(),
            vec![Err(reason); 2]
        );
        if mode == "billed" {
            assert_eq!(
                host.receipts.lock().unwrap()[0]
                    .usage
                    .as_ref()
                    .unwrap()
                    .cost_micros,
                Some(10)
            );
        }
        assert_eq!(
            host.receipts.lock().unwrap().len(),
            usize::from(mode != "none")
        );
    }
    let (runner, host) = runner("partial");
    let mut request = batch(5);
    request.questions[3].primitive = Primitive::Box {
        images: vec!["frame".into()],
    };
    let out = runner.judge(request, &Cancel::default()).await.unwrap();
    assert!(out[0].is_ok());
    assert_eq!(out[2], Err(FallbackReason::Transient));
    assert_eq!(out[3], Err(FallbackReason::UnsupportedPrimitive));
    let receipts = host.receipts.lock().unwrap();
    assert_eq!(receipts.len(), 2);
    assert!(receipts[0].usage.is_some() && receipts[1].usage.is_none());
    assert_eq!(receipts[1].question_ids, vec![3, 5]);
}

#[tokio::test]
async fn stale_cancelled_or_outage_never_delivers_answers() {
    for (mode, err) in [
        ("stale", JudgmentError::StaleRevision),
        ("down", JudgmentError::GatewayOutage),
        ("pending", JudgmentError::Cancelled),
    ] {
        let (runner, host) = runner(mode);
        let cancel = Cancel::default();
        if mode == "pending" {
            let token = cancel.clone();
            tokio::spawn(async move { token.cancel() });
        }
        assert_eq!(runner.judge(batch(3), &cancel).await, Err(err));
        assert_eq!(host.alerts.load(SeqCst), usize::from(mode == "down"));
        assert_eq!(cancel.is_cancelled(), mode != "stale");
        let receipts = host.receipts.lock().unwrap();
        assert_eq!(receipts.len(), 1);
        assert_eq!(receipts[0].usage.is_some(), mode != "pending");
    }
}

#[tokio::test]
async fn outage_latches_even_with_a_fresh_token() {
    let (runner, host) = runner("down");
    let runner = runner.with_budget(call_budget(1));
    for _ in 0..2 {
        assert_eq!(
            runner.judge(batch(1), &Cancel::default()).await,
            Err(JudgmentError::GatewayOutage)
        );
    }
    assert_eq!(host.receipts.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn invalid_expired_or_wrong_path_never_sends() {
    let (runner, host) = runner("vision");
    let mut mixed = batch(2);
    mixed.questions[1].scope.visibility_scope = "other".into();
    assert_eq!(
        runner.judge(mixed, &Cancel::default()).await,
        Err(JudgmentError::InvalidRequest)
    );
    let mut expired = batch(1);
    expired.questions[0].scope.deadline = At(0);
    assert_eq!(
        runner.judge(expired, &Cancel::default()).await.unwrap(),
        [Err(FallbackReason::TimedOut)]
    );
    let mut other = batch(1);
    other.questions[0].scope.model_path = "writing-model".into();
    assert_eq!(
        runner.judge(other, &Cancel::default()).await.unwrap(),
        [Err(FallbackReason::Unconfigured)]
    );
    assert!(host.receipts.lock().unwrap().is_empty());
}

#[tokio::test]
async fn dropped_call_still_has_one_private_receipt() {
    let (runner, host) = runner("pending");
    let cancel = Cancel::default();
    let mut call = runner.judge(batch(3), &cancel);
    tokio::select! {
        biased;
        _ = &mut call => panic!("provider should be pending"),
        _ = std::future::ready(()) => (),
    }
    drop(call);
    let receipts = host.receipts.lock().unwrap();
    assert_eq!(receipts.len(), 1);
    assert_eq!(receipts[0].outcomes, Err(JudgmentError::Cancelled));
    assert!(receipts[0].usage.is_none());
}

#[tokio::test]
async fn outage_wakes_another_in_flight_call_and_alerts_once() {
    let (runner, host) = runner("concurrent");
    let first = Cancel::default();
    let second = Cancel::default();
    let (a, b) = tokio::join!(biased;
        runner.judge(batch(1),&first),
        runner.judge(JudgmentBatchRequest{questions:vec![question(2)]},&second)
    );
    assert_eq!(a, Err(JudgmentError::GatewayOutage));
    assert_eq!(b, Err(JudgmentError::GatewayOutage));
    assert!(first.is_cancelled() && second.is_cancelled());
    assert_eq!(host.alerts.load(SeqCst), 1);
    assert_eq!(host.receipts.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn simultaneous_cancellation_discards_advice_but_keeps_billing_and_health() {
    for (mode, expected) in [
        ("racing", JudgmentError::Cancelled),
        ("racing-outage", JudgmentError::GatewayOutage),
    ] {
        let (runner, host) = runner(mode);
        let budget = call_budget(1);
        let runner = runner.with_budget(budget.clone());
        let token = Cancel::default();
        let mut call = runner.judge(batch(1), &token);
        tokio::select! {
            biased;
            _ = &mut call => panic!("provider should yield before replying"),
            _ = std::future::ready(()) => (),
        }
        token.cancel();
        assert_eq!(call.await, Err(expected));
        let totals = budget.totals(Task::Judgment);
        assert_eq!((totals.tokens, totals.cost_micros), (1, 10));
        let receipts = host.receipts.lock().unwrap();
        assert_eq!(receipts[0].outcomes, Err(expected));
        assert_eq!(receipts[0].usage.as_ref().unwrap().cost_micros, Some(10));
        assert_eq!(
            host.alerts.load(SeqCst),
            usize::from(mode == "racing-outage")
        );
    }
}

#[tokio::test]
async fn independent_questions_split_on_each_snapshot_field_before_chunking() {
    for change in 0..6 {
        let (runner, host) = runner("vision");
        let mut q = question(2);
        match change {
            0 => q.scope.owner = Owner::new("desk", "other", "agent").unwrap(),
            1 => q.scope.visibility_scope = "shared".into(),
            2 => q.scope.reference_timestamp = At(43),
            3 => q.scope.source_revision += 1,
            4 => q.scope.model_path = "jev".into(),
            _ => q.scope.deadline = At(u64::MAX - 1),
        }
        let out = runner
            .judge_independent(vec![question(1), q, question(3)], &Cancel::default())
            .await;
        let receipts = host.receipts.lock().unwrap();
        assert_eq!(receipts[0].question_ids, [1, 3]);
        if change == 3 {
            assert_eq!(out, Err(JudgmentError::StaleRevision));
            assert_eq!(receipts.len(), 1);
        } else if change == 4 {
            assert_eq!(out.unwrap()[1], Err(FallbackReason::Unconfigured));
            assert_eq!(receipts.len(), 1);
        } else {
            assert!(out.unwrap().iter().all(Result::is_ok));
            assert_eq!(receipts[1].question_ids, [2]);
        }
    }
    let (runner, host) = runner("vision");
    let mut dependent = question(4);
    dependent.depends_on = Some(1);
    assert_eq!(
        runner
            .judge_independent(vec![question(1), dependent], &Cancel::default())
            .await,
        Err(JudgmentError::InvalidRequest)
    );
    assert!(host.receipts.lock().unwrap().is_empty());
}

#[tokio::test]
async fn an_already_billed_reply_after_the_deadline_cannot_be_used() {
    let (runner, host) = runner("late");
    let mut request = batch(1);
    use std::time::{SystemTime, UNIX_EPOCH};
    request.questions[0].scope.deadline = At(SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
        + 50);
    let answers = runner.judge(request, &Cancel::default()).await.unwrap();
    assert_eq!(answers, [Err(FallbackReason::TimedOut)]);
    let receipts = host.receipts.lock().unwrap();
    assert_eq!(receipts[0].usage.as_ref().unwrap().tokens.input, Some(1));
    assert_eq!(
        receipts[0].outcomes,
        Ok(vec![Err(FallbackReason::TimedOut)])
    );
}

#[tokio::test]
async fn one_failed_call_spends_no_more_of_the_same_batch() {
    for (mode, reason) in [
        ("billed", FallbackReason::Transient),
        ("pending", FallbackReason::TimedOut),
    ] {
        let (runner, host) = runner(mode);
        let out = runner.judge(batch(5), &Cancel::default()).await.unwrap();
        assert_eq!(out, vec![Err(reason); 5]);
        assert_eq!(host.sends.load(SeqCst), 1);
    }
}

#[tokio::test]
async fn a_protected_value_in_any_group_stops_before_the_first_charge() {
    let (runner, host) = runner("vision");
    let mut later = question(2);
    later.scope.visibility_scope = "shared".into();
    later.primitive = Primitive::Choice {
        options: vec!["password: spring882".into(), "other".into()],
    };
    assert_eq!(
        runner
            .judge_independent(vec![question(1), later], &Cancel::default())
            .await,
        Err(JudgmentError::InvalidRequest)
    );
    assert!(host.receipts.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_withdrawal_is_checked_before_every_send_and_before_release() {
    struct Seat(Arc<Host>, usize);
    impl JudgmentHost for Seat {
        fn is_current(&self, _: &JudgmentScope) -> bool {
            true
        }
        fn is_standing<'a>(&'a self, _: &'a JudgmentScope) -> BoxFuture<'a, bool> {
            Box::pin(async { self.0.sends.load(SeqCst) < self.1 })
        }
        fn record(&self, _: &JudgmentScope, _: &JudgmentReceipt) {}
        fn alert_and_stop(&self, _: &JudgmentScope) {}
    }
    for sends in 0..=4 {
        let host = Arc::<Host>::default();
        let provider = Arc::new(Script("vision", host.clone()));
        let runner = JudgmentRunner::new(Some(provider), Arc::new(Seat(host.clone(), sends)));
        let result = runner.judge(batch(5), &Cancel::default()).await;
        assert_eq!(host.sends.load(SeqCst), sends.min(3));
        assert_eq!(result.is_ok(), sends == 4);
        if sends < 4 {
            assert_eq!(result, Err(JudgmentError::StaleRevision));
        }

        // The caller's own originals get the same checks.
        let (runner, host) = self::runner("vision");
        let standing =
            || -> BoxFuture<'_, bool> { Box::pin(async { host.sends.load(SeqCst) < sends }) };
        let result = runner
            .judge_while(batch(5), &standing, &Cancel::default())
            .await;
        assert_eq!(host.sends.load(SeqCst), sends.min(3));
        assert_eq!(result.is_ok(), sends == 4);
    }
}

#[tokio::test]
async fn a_provider_that_sends_again_sees_a_withdrawal_first() {
    struct Again(Arc<Host>);
    impl JudgmentProvider for Again {
        fn model_path(&self) -> &str {
            "clef"
        }
        fn batch_cap(&self) -> std::num::NonZeroUsize {
            2.try_into().unwrap()
        }
        fn send<'a>(
            &'a self,
            _: &'a [JudgmentQuestion],
            _: &'a Cancel,
        ) -> BoxFuture<'a, JudgmentResponse> {
            unreachable!("the runner has to pass its check")
        }
        fn send_while<'a>(
            &'a self,
            _: &'a [JudgmentQuestion],
            standing: &'a SourceCheck<'a>,
            _: &'a Cancel,
        ) -> BoxFuture<'a, JudgmentResponse> {
            Box::pin(async move {
                self.0.sends.fetch_add(1, SeqCst);
                while standing().await {
                    self.0.sends.fetch_add(1, SeqCst);
                }
                JudgmentResponse {
                    answers: Err(ProviderError::Transient),
                    usage: None,
                }
            })
        }
    }
    let host = Arc::<Host>::default();
    let runner = JudgmentRunner::new(Some(Arc::new(Again(host.clone()))), host.clone());
    let standing = || -> BoxFuture<'_, bool> { Box::pin(async { host.sends.load(SeqCst) < 3 }) };
    let result = runner
        .judge_while(batch(1), &standing, &Cancel::default())
        .await;
    assert_eq!(result, Err(JudgmentError::StaleRevision));
    assert_eq!(host.sends.load(SeqCst), 3);
}

#[tokio::test]
async fn admission_without_time_to_send_does_not_contact_the_provider() {
    let budget = call_budget(2);
    let memory = budget.clone().admit(Task::Memory).unwrap();
    let (runner, host) = runner("expired");
    let runner = runner.with_budget(budget.clone());
    let result = runner.judge(batch(1), &Cancel::default()).await.unwrap();
    assert_eq!(result, [Err(FallbackReason::TimedOut)]);
    assert_eq!(host.sends.load(SeqCst), 0);
    assert_eq!(budget.completions(), [Completion::Interrupted]);
    let totals = budget.totals(Task::Judgment);
    assert_eq!(
        (totals.calls, totals.tokens, totals.incomplete),
        (1, 0, false)
    );
    assert_eq!(host.receipts.lock().unwrap().len(), 1);
    memory.settle(Charge::default(), Completion::Completed);
}
