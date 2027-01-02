// SPDX-License-Identifier: AGPL-3.0-only
mod common;

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Duration,
};

use psys_outlets::{
    At, BoxFuture, Cancel, Json, Owner,
    commit::*,
    model::*,
    outlets::{Cx, SourceRef},
    run::*,
};
use psys_runtime::host::private::PrivateHost;
use tokio::time::Instant;

fn run() -> Private {
    Private {
        attempt_ms: None,
        call: None,
        thinking: None,
        max_output: None,
        owner: Owner::new("app", "user", "agent").unwrap(),
        label: "step".into(),
        lane: Lane("facts".into()),
        model: "model".into(),
        effort: "low".into(),
        instructions: "Find facts".into(),
        input: "First source".into(),
        looks: vec![],
        files: vec![],
        shape: Shape {
            name: "count".into(),
            schema: Json(r#"{"type":"integer","minimum":1}"#.into()),
            tries: 2,
        },
        urgency: Urgency::Work,
        limits: Limits {
            turns: 5,
            retries: 2,
            deaths: 0,
            all_deaths: 0,
            ms: 1000,
        },
    }
}

// Allow both default waits (2 s and 4 s) in tests of retry exhaustion.
fn retry_run() -> Private {
    let mut task = run();
    task.limits.ms = 10_000;
    task
}

enum Script {
    Stream(Vec<Piece>),
    Fail(ModelError),
    Partial(ModelError),
    Silent,
    Hang,
}

fn done(text: &str) -> Script {
    Script::Stream(vec![Piece::Text(text.into()), Piece::End(Stop::Done)])
}

fn message(text: &str) -> Block {
    Block::Opaque {
        provider: Format::Responses.name().into(),
        model: run().model,
        raw: Json(
            serde_json::json!({
                "type": "message", "role": "assistant", "id": "msg_1",
                "content": [{"type": "output_text", "text": text}]
            })
            .to_string(),
        ),
    }
}

#[tokio::test]
async fn private_output_without_deltas() {
    let (host, _) = host(vec![Script::Stream(vec![
        Piece::Block(message("2")),
        Piece::End(Stop::Done),
    ])]);
    let mut input = run();
    input.shape.tries = 1;
    let result = host.private(input, None, &Cancel::default()).await;
    assert_eq!(result.end, PrivateEnd::Answer(Json("2".into())));
}

#[tokio::test]
async fn private_output_replays_only_the_completed_message_when_preview_differs() {
    let opaque = message("0");
    let (host, log) = host(vec![
        Script::Stream(vec![
            Piece::Text("1".into()),
            Piece::Block(opaque.clone()),
            Piece::End(Stop::Done),
        ]),
        done("3"),
    ]);
    let result = host.private(run(), None, &Cancel::default()).await;
    assert_eq!(result.end, PrivateEnd::Answer(Json("3".into())));
    assert_eq!(log.requests.lock().unwrap()[1].messages[1].blocks, [opaque]);
}

#[tokio::test]
async fn private_output_uses_plain_deltas_when_there_is_no_message() {
    let (host, _) = host(vec![done("4")]);
    let result = host.private(run(), None, &Cancel::default()).await;
    assert_eq!(result.end, PrivateEnd::Answer(Json("4".into())));
}

fn report() -> Usage {
    Usage {
        cache_read: Some(11),
        output: Some(1),
        account: Some("test".into()),
        ..Usage::default()
    }
}

struct Stream(VecDeque<Result<Piece, ModelError>>, bool);

impl Answering for Stream {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        Box::pin(async {
            if self.1 && self.0.is_empty() {
                std::future::pending().await
            } else {
                self.0.pop_front()
            }
        })
    }
}

#[derive(Default)]
struct ModelLog {
    scripts: Mutex<VecDeque<Script>>,
    requests: Mutex<Vec<Request>>,
    sends: Mutex<Vec<(Wire, Cancel)>>,
}

fn host(scripts: Vec<Script>) -> (PrivateHost, Arc<ModelLog>) {
    let log = Arc::new(ModelLog {
        scripts: Mutex::new(scripts.into()),
        ..ModelLog::default()
    });
    (PrivateHost::new(log.clone(), 321), log)
}

impl Model for ModelLog {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        self.requests.lock().unwrap().push(request.clone());
        common::render(request)
    }

    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        self.sends
            .lock()
            .unwrap()
            .push((wire.clone(), cancel.clone()));
        Box::pin(async {
            let stream = match self.scripts.lock().unwrap().pop_front().unwrap() {
                Script::Stream(pieces) => Stream(pieces.into_iter().map(Ok).collect(), false),
                Script::Fail(error) => return Err(error),
                Script::Partial(error) => {
                    Stream([Ok(Piece::Text("1".into())), Err(error)].into(), false)
                }
                Script::Silent => Stream(VecDeque::new(), true),
                Script::Hang => Stream(
                    [Ok(Piece::Usage(report())), Ok(Piece::Text("{".into()))].into(),
                    true,
                ),
            };
            Ok(Box::new(stream) as Box<dyn Answering>)
        })
    }
}

#[tokio::test(start_paused = true)]
async fn shape_repair_keeps_prefix_and_final_blocks_without_leaking_into_next_run() {
    let opaque = Block::Opaque {
        provider: Format::Messages.name().into(),
        model: run().model,
        raw: Json(r#"{"signature":"abc"}"#.into()),
    };
    let (host, log) = host(vec![
        Script::Stream(vec![
            Piece::Usage(report()),
            Piece::Block(opaque.clone()),
            Piece::Text("0".into()),
            Piece::Block(Block::Text("0".into())),
            Piece::Usage(Usage {
                output: Some(3),
                ..Usage::default()
            }),
            Piece::End(Stop::Done),
        ]),
        done(" 2 "),
        done("3"),
    ]);
    let cancel = Cancel::default();
    let result = host.private(run(), None, &cancel).await;
    assert_eq!(result.end, PrivateEnd::Answer(Json(" 2 ".into())));
    let mut expected = report();
    expected.output = Some(3);
    assert_eq!(result.usage, [expected, Usage::default()]);
    let mut another = run();
    another.input = "Second source".into();
    another.label = "different".into();
    host.private(another, None, &cancel).await;
    let requests = log.requests.lock().unwrap();
    let first = &requests[0];
    assert_eq!(first.affinity, Affinity::Lane(run().lane));
    assert_eq!(first.lane, run().lane);
    assert_eq!(first.instructions.fixed, run().instructions);
    assert!(first.tools.is_empty() && first.instructions.session.is_empty());
    assert_eq!(first.max_output, 321);
    assert_eq!(first.shape, Some(run().shape));
    let repair = &requests[1];
    assert!(repair.messages.starts_with(&first.messages));
    assert_eq!(repair.messages.len(), 3);
    assert_eq!(repair.messages[1].role, Role::Assistant);
    assert_eq!(repair.messages[1].blocks, [opaque, Block::Text("0".into())]);
    assert_eq!(repair.messages[2].role, Role::User);
    let mut next = first.clone();
    next.messages[0].blocks = vec![Block::Text("Second source".into())];
    assert_eq!(requests[2], next);
    let sends = log.sends.lock().unwrap();
    assert!(sends[0].0.is_continued_by(&sends[1].0));
    let body: serde_json::Value = serde_json::from_slice(&sends[1].0.bytes).unwrap();
    assert_eq!(body["messages"][1]["content"][0]["signature"], "abc");
    assert_eq!(common::input(&sends[2].0), "Second source");
}

#[tokio::test(start_paused = true)]
async fn private_retry_schedule_and_provider_hint() {
    let (runtime, log) = host(vec![
        Script::Fail(ModelError::Later { after_ms: None }),
        Script::Fail(ModelError::Later { after_ms: None }),
        Script::Fail(ModelError::Later { after_ms: None }),
        Script::Fail(ModelError::Later { after_ms: Some(45) }),
        done("1"),
    ]);
    let mut task = run();
    task.limits.retries = 4;
    task.limits.ms = 15_000;
    let start = Instant::now();
    let result = runtime.private(task, None, &Cancel::default()).await;
    assert_eq!(result.end, PrivateEnd::Answer(Json("1".into())));
    assert_eq!(log.sends.lock().unwrap().len(), 5);
    assert_eq!(start.elapsed(), Duration::from_millis(14_045));
}

#[tokio::test(start_paused = true)]
async fn private_retry_must_leave_time_for_the_next_send() {
    for after_ms in [None, Some(1000), Some(1001)] {
        let (runtime, log) = host(vec![
            Script::Partial(ModelError::Later { after_ms }),
            done("1"),
        ]);
        let start = Instant::now();
        let result = runtime.private(run(), None, &Cancel::default()).await;
        // A wait the provider named reaches the caller, who can honour it.
        match after_ms {
            Some(after_ms) => assert_eq!(result.end, PrivateEnd::ModelLater { after_ms }),
            None => assert!(matches!(result.end, PrivateEnd::ModelFailed(_))),
        }
        assert_eq!(start.elapsed(), Duration::ZERO);
        assert_eq!(log.sends.lock().unwrap().len(), 1);
        assert_eq!(result.usage.len(), 1);
    }
}

#[tokio::test(start_paused = true)]
async fn private_retry_is_interruptible() {
    let (runtime, log) = host(vec![Script::Fail(ModelError::Later {
        after_ms: Some(900),
    })]);
    let cancel = Cancel::default();
    let mut pending = runtime.private(run(), None, &cancel);
    tokio::select! {
        biased;
        _ = &mut pending => panic!("expected a retry wait"),
        _ = std::future::ready(()) => {}
    }
    cancel.cancel();
    let start = Instant::now();
    assert_eq!(pending.await.end, PrivateEnd::Cancelled);
    assert!(start.elapsed() <= Duration::from_millis(5));
    assert_eq!(log.sends.lock().unwrap().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn limits_for_shape_and_transport_are_independent() {
    for (tries, turns, count) in [(2, 4, 2), (3, 1, 1), (0, 1, 0), (2, 0, 0)] {
        let (host, _) = host(vec![done("bad"), done("null")]);
        let mut task = run();
        task.shape.tries = tries;
        task.limits.turns = turns;
        let result = host.private(task, None, &Cancel::default()).await;
        assert_eq!(result.end, PrivateEnd::Unreadable);
        assert_eq!(result.usage.len(), count);
    }
    let (host, log) = host(vec![
        Script::Stream(vec![Piece::Text("4".into())]),
        Script::Stream(vec![Piece::Text("5".into()), Piece::End(Stop::CutOff)]),
        done("bad"),
        Script::Fail(ModelError::Later { after_ms: Some(35) }),
        done("6"),
    ]);
    let start = Instant::now();
    let result = host.private(retry_run(), None, &Cancel::default()).await;
    assert_eq!(result.end, PrivateEnd::Answer(Json("6".into())));
    assert_eq!(start.elapsed(), Duration::from_millis(6035));
    assert_eq!(result.usage.len(), 5);
    assert_eq!(log.requests.lock().unwrap().len(), 2);
    let sends = log.sends.lock().unwrap();
    assert_eq!(sends[0].0, sends[1].0);
    assert_eq!(sends[1].0, sends[2].0);
    assert_ne!(sends[2].0, sends[3].0);
    assert_eq!(sends[3].0, sends[4].0);
}

#[tokio::test(start_paused = true)]
async fn refusal_after_output_keeps_the_reported_usage() {
    for started in [false, true] {
        let mut pieces = vec![Piece::Usage(report())];
        if started {
            pieces.push(Piece::Text("partial".into()));
        }
        pieces.push(Piece::End(Stop::Refused));
        let (host, _) = host(vec![Script::Stream(pieces)]);
        let result = host.private(run(), None, &Cancel::default()).await;
        assert!(matches!(result.end, PrivateEnd::Refused(_)));
        assert_eq!(
            result.usage,
            [if started { report() } else { Usage::default() }]
        );
    }
}

#[tokio::test(start_paused = true)]
async fn model_errors_and_deadlines_keep_one_receipt_per_attempt() {
    for (error, expected) in [
        (ModelError::TooLong, PrivateEnd::TooLong),
        (ModelError::Cancelled, PrivateEnd::Cancelled),
        (
            ModelError::Refused("content".into()),
            PrivateEnd::Refused("content".into()),
        ),
        (
            ModelError::Fatal("x".into()),
            PrivateEnd::ModelFailed("x".into()),
        ),
    ] {
        let (host, _) = host(vec![Script::Fail(error)]);
        let result = host.private(run(), None, &Cancel::default()).await;
        assert_eq!(result.end, expected);
        assert_eq!(result.usage, [Usage::default()]);
    }
    let (runtime, _) = host((0..3).map(|_| Script::Stream(vec![])).collect());
    let result = runtime.private(retry_run(), None, &Cancel::default()).await;
    assert!(matches!(result.end, PrivateEnd::ModelFailed(_)));
    assert_eq!(result.usage.len(), 3);
    let (runtime, log) = host(vec![Script::Silent, Script::Hang]);
    let start = Instant::now();
    let result = runtime.private(run(), None, &Cancel::default()).await;
    assert!(matches!(result.end, PrivateEnd::ModelFailed(_)));
    assert_eq!(start.elapsed(), Duration::from_millis(run().limits.ms));
    assert_eq!(result.usage, [Usage::default()]);
    assert!(log.sends.lock().unwrap()[0].1.expired());
    let start = Instant::now();
    let result = runtime.private(run(), None, &Cancel::default()).await;
    assert!(matches!(result.end, PrivateEnd::Refused(_)));
    assert_eq!(start.elapsed(), Duration::from_millis(run().limits.ms));
    assert_eq!(result.usage, [report()]);
    assert!(log.sends.lock().unwrap()[1].1.expired());
}

#[tokio::test(start_paused = true)]
async fn a_slow_send_is_cut_so_that_its_retry_still_fits_the_total() {
    let mut task = retry_run();
    task.attempt_ms = Some(1_000);
    // Silent, then stuck in the middle of an answer, then complete.
    let (runtime, log) = host(vec![Script::Silent, Script::Hang, done("3")]);
    let start = Instant::now();
    let result = runtime
        .private(task.clone(), None, &Cancel::default())
        .await;
    assert_eq!(result.end, PrivateEnd::Answer(Json("3".into())));
    assert_eq!(
        start.elapsed(),
        Duration::from_millis(1_000 + 2_000 + 1_000 + 4_000)
    );
    assert_eq!(result.usage.len(), 3);
    assert_eq!(log.requests.lock().unwrap().len(), 1);

    // Answers that never end keep the counted try. Silence gives it back.
    let (runtime, _) = host((0..3).map(|_| Script::Hang).collect());
    let result = runtime
        .private(task.clone(), None, &Cancel::default())
        .await;
    assert!(
        matches!(result.end, PrivateEnd::Refused(_)),
        "{:?}",
        result.end
    );
    let (runtime, _) = host((0..3).map(|_| Script::Silent).collect());
    let result = runtime
        .private(task.clone(), None, &Cancel::default())
        .await;
    assert!(
        matches!(result.end, PrivateEnd::ModelFailed(_)),
        "{:?}",
        result.end
    );

    // The total still stops everything.
    task.limits.ms = 3_500;
    let (runtime, log) = host(vec![Script::Hang, Script::Hang, done("3")]);
    let start = Instant::now();
    let result = runtime.private(task, None, &Cancel::default()).await;
    assert!(
        matches!(result.end, PrivateEnd::Refused(_)),
        "{:?}",
        result.end
    );
    assert_eq!(start.elapsed(), Duration::from_millis(3_500));
    assert_eq!(log.sends.lock().unwrap().len(), 2);
}

#[tokio::test(start_paused = true)]
async fn exhausted_private_retries_distinguish_cutoff_from_lost_streams() {
    for (first, counted) in [
        (Script::Stream(vec![Piece::End(Stop::CutOff)]), true),
        (Script::Stream(vec![Piece::Text("{".into())]), false),
        (
            Script::Partial(ModelError::Later { after_ms: Some(1) }),
            false,
        ),
    ] {
        let (runtime, log) = host(vec![
            first,
            Script::Stream(vec![]),
            Script::Fail(ModelError::Later { after_ms: None }),
        ]);
        let result = runtime.private(retry_run(), None, &Cancel::default()).await;
        if counted {
            assert_eq!(result.end, PrivateEnd::Unreadable);
        } else {
            assert!(matches!(result.end, PrivateEnd::ModelFailed(_)));
        }
        assert_eq!(result.usage.len(), 3);
        assert_eq!(log.requests.lock().unwrap().len(), 1);
        let sends = log.sends.lock().unwrap();
        assert_eq!(sends[0].0, sends[1].0);
        assert_eq!(sends[1].0, sends[2].0);
    }
}

#[tokio::test(start_paused = true)]
async fn private_policy_blocks_stop_immediately_and_malformed_streams_have_a_retry_limit() {
    let malformed = || Script::Fail(ModelError::MalformedStream("Invalid response."));
    let (runtime, _) = host(vec![
        Script::Fail(ModelError::LocalPolicyBlock),
        malformed(),
        malformed(),
        malformed(),
    ]);
    let cancel = Cancel::default();
    let blocked = runtime.private(retry_run(), None, &cancel).await;
    assert_eq!(blocked.end, PrivateEnd::LocalPolicyBlock);
    assert_eq!(blocked.usage.len(), 1);
    let broken = runtime.private(retry_run(), None, &cancel).await;
    assert_eq!(broken.end, PrivateEnd::Unreadable);
    assert_eq!(broken.usage.len(), 3);
}

#[tokio::test(start_paused = true)]
async fn provider_refusals_and_fatal_errors_remain_distinct_after_output() {
    let (runtime, _) = host(vec![
        Script::Stream(vec![Piece::Text("1".into()), Piece::End(Stop::Refused)]),
        Script::Partial(ModelError::Refused("policy".into())),
        Script::Partial(ModelError::Fatal("gateway".into())),
    ]);
    let cancel = Cancel::default();
    let result = runtime.private(run(), None, &cancel).await;
    assert!(matches!(result.end, PrivateEnd::Refused(_)));
    assert_eq!(result.usage.len(), 1);
    let result = runtime.private(run(), None, &cancel).await;
    assert_eq!(result.end, PrivateEnd::Refused("policy".into()));
    let result = runtime.private(run(), None, &cancel).await;
    assert_eq!(result.end, PrivateEnd::ModelFailed("gateway".into()));
}

#[tokio::test(start_paused = true)]
async fn invalid_shape_counts_before_rendering_a_request() {
    let (runtime, log) = host(vec![]);
    for invalid in ["{", r#"{"type":7}"#] {
        let mut task = run();
        task.shape.schema = Json(invalid.into());
        let result = runtime.private(task, None, &Cancel::default()).await;
        assert_eq!(result.end, PrivateEnd::Unreadable);
        assert!(result.usage.is_empty());
    }
    assert!(log.requests.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn caller_stops_a_pending_stream_without_losing_usage() {
    let (host, log) = host(vec![Script::Hang]);
    let cancel = Cancel::default();
    let mut pending = host.private(run(), None, &cancel);
    tokio::select! {
        biased;
        _ = &mut pending => panic!("stream still open"),
        _ = std::future::ready(()) => {}
    }
    cancel.cancel();
    let result = pending.await;
    assert_eq!(result.end, PrivateEnd::Cancelled);
    assert_eq!(result.usage, [report()]);
    assert!(log.sends.lock().unwrap()[0].1.is_cancelled());
    let stopped = host.private(run(), None, &cancel).await;
    assert_eq!(stopped.end, PrivateEnd::Cancelled);
    assert!(stopped.usage.is_empty());
}

#[tokio::test(start_paused = true)]
async fn foreground_preempts_idle_across_guards_without_cancelling_the_caller() {
    let (host, log) = host(vec![Script::Hang, done("1"), done("2")]);
    let guarded = host.guarded(Arc::new(Checks::default()), vec![]);
    let cancel = Cancel::default();
    let mut idle = run();
    idle.urgency = Urgency::Idle;
    let person = host.person();
    let skipped = guarded.private(idle.clone(), None, &cancel).await;
    assert_eq!(skipped.end, PrivateEnd::Yielded);
    assert!(skipped.usage.is_empty());
    drop(person);
    let mut pending = guarded.private(idle.clone(), None, &cancel);
    tokio::select! {
        biased;
        _ = &mut pending => panic!("stream still open"),
        _ = std::future::ready(()) => {}
    }
    let start = Instant::now();
    let work = host.private(run(), None, &cancel).await;
    assert_eq!(work.end, PrivateEnd::Answer(Json("1".into())));
    assert!(log.sends.lock().unwrap()[0].1.is_cancelled());
    let yielded = pending.await;
    assert_eq!(start.elapsed(), Duration::ZERO);
    assert_eq!(yielded.end, PrivateEnd::Yielded);
    assert_eq!(yielded.usage, [report()]);
    assert!(!cancel.is_cancelled());
    let resumed = guarded.private(idle, None, &cancel).await;
    assert_eq!(resumed.end, PrivateEnd::Answer(Json("2".into())));
}

#[derive(Default)]
struct Checks(Mutex<VecDeque<Result<bool, Unsure>>>);

impl RecordReader for Checks {
    fn fallen<'a>(
        &'a self,
        sources: &'a [SourceRef],
    ) -> BoxFuture<'a, Result<Vec<SourceRef>, Unsure>> {
        Box::pin(async move {
            assert_eq!(sources, [source()]);
            Ok(if self.0.lock().unwrap().pop_front().unwrap()? {
                sources.to_vec()
            } else {
                vec![]
            })
        })
    }

    fn fallen_since(
        &self,
        _: u64,
        _: usize,
    ) -> BoxFuture<'_, Result<Vec<(u64, SourceRef)>, Unsure>> {
        unreachable!()
    }
    fn read<'a>(
        &'a self,
        _: &'a str,
        _: &'a Owner,
        _: u64,
        _: usize,
    ) -> BoxFuture<'a, Result<Vec<Record>, Unsure>> {
        unreachable!()
    }
    fn done<'a>(
        &'a self,
        _: &'a str,
        _: &'a Owner,
        _: u64,
        _: usize,
    ) -> BoxFuture<'a, Result<Vec<(u64, StepKey)>, Unsure>> {
        unreachable!()
    }
}

impl Commit for Checks {
    fn claim(&self, _: Step, _: At, _: u64, _: u8) -> BoxFuture<'_, Result<Claimed, Unsure>> {
        unreachable!()
    }
    fn release(&self, _: Claim) -> BoxFuture<'_, Result<(), Unsure>> {
        unreachable!()
    }
    fn commit(&self, _: Claim, _: Vec<Proposal>) -> BoxFuture<'_, Result<Committed, Unsure>> {
        unreachable!()
    }
    fn stop<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<u64, Unsure>> {
        unreachable!()
    }
    fn start<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<u64, Unsure>> {
        unreachable!()
    }
}

fn source() -> SourceRef {
    SourceRef {
        id: "source".into(),
        revision: 1,
    }
}

#[tokio::test(start_paused = true)]
async fn withdrawal_or_two_unknown_checks_prevent_both_kinds_of_retry() {
    for first in [done("bad"), Script::Stream(vec![])] {
        let (host, log) = host(vec![first]);
        let unknown = Err(Unsure("offline".into()));
        let checks = Arc::new(Checks(Mutex::new(
            [
                unknown.clone(),
                Ok(false),
                Ok(true),
                unknown.clone(),
                unknown,
            ]
            .into(),
        )));
        let guarded = host.guarded(checks.clone(), vec![source()]);
        let result = guarded.private(retry_run(), None, &Cancel::default()).await;
        assert!(matches!(result.end, PrivateEnd::ModelFailed(_)));
        assert_eq!(result.usage.len(), 1);
        let result = guarded.private(run(), None, &Cancel::default()).await;
        assert!(matches!(result.end, PrivateEnd::ModelFailed(_)));
        assert!(result.usage.is_empty());
        assert!(checks.0.lock().unwrap().is_empty());
        assert_eq!(log.requests.lock().unwrap().len(), 1);
        assert_eq!(log.sends.lock().unwrap().len(), 1);
    }
}

struct Reader(Mutex<usize>);

impl Looks for Reader {
    fn look<'a>(
        &'a self,
        step: &'a Step,
        name: &'a str,
        args: &'a Json,
        cx: &'a Cx,
    ) -> BoxFuture<'a, Result<String, WorkerError>> {
        assert_eq!(step.key.0, "step");
        assert_eq!(name, "inspect");
        assert_eq!(args.0, "{}");
        assert!(!cx.cancel.is_cancelled() && cx.now < cx.deadline);
        *self.0.lock().unwrap() += 1;
        Box::pin(async { Ok("read result".into()) })
    }
}

#[tokio::test(start_paused = true)]
async fn looks_require_a_handler_a_declared_name_and_a_complete_turn() {
    let mut task = retry_run();
    task.shape.tries = 1;
    task.looks.push(Look {
        name: "inspect".into(),
        about: "read".into(),
        schema: Json(r#"{"type":"object"}"#.into()),
    });
    let step = Step {
        engine: "reader".into(),
        owner: task.owner.clone(),
        key: StepKey("step".into()),
        basis: vec![source()],
        seen: None,
    };
    let reader = Reader(Mutex::new(0));
    let handler = Some((&step, &reader as &dyn Looks));
    let call = |name: &str| {
        Piece::Block(Block::Call {
            item_id: None,
            id: "id".into(),
            tool: name.into(),
            args: Json("{}".into()),
        })
    };
    let (host, log) = host(vec![
        Script::Stream(vec![call("unknown"), Piece::End(Stop::Calls)]),
        Script::Stream(vec![
            Piece::Block(Block::Call {
                item_id: None,
                id: "id".into(),
                tool: "inspect".into(),
                args: Json("[]".into()),
            }),
            Piece::End(Stop::Calls),
        ]),
        Script::Stream(vec![call("inspect"), Piece::End(Stop::Done)]),
        Script::Stream(vec![call("inspect")]),
        Script::Stream(vec![call("inspect"), Piece::End(Stop::Calls)]),
        done("7"),
    ]);
    let cancel = Cancel::default();
    let missing = host.private(task.clone(), None, &cancel).await;
    assert_eq!(missing.end, PrivateEnd::Unreadable);
    let mut invalid = task.clone();
    invalid.looks[0].schema = Json(r#"{"type":7}"#.into());
    let invalid = host.private(invalid, handler, &cancel).await;
    assert_eq!(invalid.end, PrivateEnd::Unreadable);
    assert!(log.requests.lock().unwrap().is_empty());
    let unknown = host.private(task.clone(), handler, &cancel).await;
    assert_eq!(unknown.end, PrivateEnd::Unreadable);
    let bad_args = host.private(task.clone(), handler, &cancel).await;
    assert_eq!(bad_args.end, PrivateEnd::Unreadable);
    let in_done = host.private(task.clone(), handler, &cancel).await;
    assert_eq!(in_done.end, PrivateEnd::Unreadable);
    assert_eq!(*reader.0.lock().unwrap(), 0);
    let result = host.private(task, handler, &cancel).await;
    assert_eq!(result.end, PrivateEnd::Answer(Json("7".into())));
    assert_eq!(result.usage.len(), 3);
    assert_eq!(*reader.0.lock().unwrap(), 1);
    let requests = log.requests.lock().unwrap();
    let last = requests.last().unwrap();
    assert_eq!(last.tools[0].name, "inspect");
    assert_eq!(last.messages.len(), 3);
    assert_eq!(
        last.messages[2].blocks,
        [Block::Result {
            id: "id".into(),
            text: "read result".into(),
            error: false,
        }]
    );
}

#[tokio::test]
async fn two_kinds_on_one_host_send_their_own_settings_and_output_limits() {
    let (host, log) = host(vec![done("1"), done("2"), done("3")]);
    let thinking = Some(Json(r#"{"type":"enabled","budget_tokens":100}"#.into()));
    let mut extract = run();
    extract.call = Some(CallKind::Extract);
    extract.max_output = Some(200);
    extract.thinking.clone_from(&thinking);
    let mut organize = run();
    organize.call = Some(CallKind::Organize);
    organize.max_output = Some(700);
    for task in [extract, organize, run()] {
        let result = host.private(task, None, &Cancel::default()).await;
        assert!(matches!(result.end, PrivateEnd::Answer(_)));
    }
    let requests = log.requests.lock().unwrap();
    let sent: Vec<_> = requests
        .iter()
        .map(|r| (r.max_output, r.thinking.clone()))
        .collect();
    assert_eq!(sent, [(200, thinking), (700, None), (321, None)]);
}

/// A model that sees pictures, and knows itself by another name than its callers.
struct Sees(Arc<ModelLog>);

impl Model for Sees {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        self.0.wire(request)
    }
    fn reads(&self, model: &str) -> psys_outlets::media::Reads {
        assert_eq!(model, "known");
        psys_outlets::media::Reads::of(&["image/png"])
    }
    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        self.0.send(wire, cancel)
    }
}

impl psys_outlets::usage::MeasuredModel for Sees {
    fn observed(
        &self,
        _: Arc<dyn Fn(psys_outlets::usage::Measurement) + Send + Sync>,
    ) -> Arc<dyn Model> {
        Arc::new(Self(self.0.clone()))
    }
}

/// Keeps one picture.
#[derive(Debug)]
struct Shelf;

impl psys_outlets::store::Files for Shelf {
    fn put(
        &self,
        _: Vec<psys_types::Attachment>,
    ) -> BoxFuture<'_, Result<psys_outlets::store::Stored, psys_outlets::store::StoreError>> {
        unreachable!()
    }
    fn add<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
        _: Box<dyn psys_outlets::store::Pieces>,
    ) -> BoxFuture<'a, Result<psys_outlets::store::Stored, psys_outlets::store::StoreError>> {
        unreachable!()
    }
    fn load<'a>(
        &'a self,
        file: &'a psys_types::FileRef,
    ) -> BoxFuture<'a, Result<Option<Arc<str>>, psys_outlets::store::StoreError>> {
        Box::pin(async { Ok((file.name == "berth.png").then(|| "cGljdHVyZQ==".into())) })
    }
    fn open<'a>(
        &'a self,
        _: &'a psys_types::FileRef,
    ) -> BoxFuture<
        'a,
        Result<Option<Box<dyn psys_outlets::store::Pieces>>, psys_outlets::store::StoreError>,
    > {
        unreachable!()
    }
}

#[tokio::test]
async fn a_run_with_a_model_of_its_own_goes_there_and_shows_it_the_pictures() {
    let (host, usual) = host(vec![done("1")]);
    let other = Arc::new(ModelLog {
        scripts: Mutex::new([done("2")].into()),
        ..ModelLog::default()
    });
    let host =
        host.with_files(Arc::new(Shelf))
            .with_model("mine", "known", Arc::new(Sees(other.clone())));
    let picture = |name: &str| psys_types::FileRef {
        sha256: String::new(),
        size: 7,
        mime: "image/png".into(),
        name: name.into(),
    };
    let mut task = run();
    task.model = "mine".into();
    // Whatever its kind would choose.
    task.call = Some(CallKind::World);
    task.files = vec![picture("berth.png"), picture("gone.png")];
    for (task, answer) in [(task, "2"), (run(), "1")] {
        let result = host.private(task, None, &Cancel::default()).await;
        assert!(matches!(result.end, PrivateEnd::Answer(Json(text)) if text == answer));
    }
    let asked = other.requests.lock().unwrap();
    assert_eq!(asked[0].model, "known");
    let blocks = &asked[0].messages[0].blocks;
    assert!(
        matches!(&blocks[1], Block::Media { data: Some(data), .. } if &**data == "cGljdHVyZQ==")
    );
    assert!(matches!(&blocks[2], Block::Text(text) if text.contains("gone.png")));
    assert_eq!(usual.requests.lock().unwrap()[0].model, "model");
}
