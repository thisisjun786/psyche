// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use super::*;
use psyche_outlets::outlets::{ActsAfter, ActsIn, Cx, Plug, PlugError, Plugs};

struct AskSend;
impl Rules for AskSend {
    fn may(&self, _: &SessionKey, call: &Call, yes: bool) -> Option<bool> {
        (call.tool != "send" || yes).then_some(true)
    }
}

struct CountedNote {
    calls: Arc<AtomicUsize>,
    slots: usize,
}

impl Plug<ActsAfter> for CountedNote {
    fn name(&self) -> &str {
        "batch"
    }

    fn at<'a>(
        &'a self,
        input: &'a ActsIn,
        cx: &'a Cx,
    ) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
        self.calls.fetch_add(1, SeqCst);
        assert_eq!(input.settled.len(), self.slots);
        BatchNote.at(input, cx)
    }
}

async fn check(
    batches: &'static [&'static [&'static str]],
    ask: bool,
    hidden: bool,
    expected: &str,
    launches: usize,
) {
    let dir = tempfile::tempdir().unwrap();
    let (mut parts, counts) = scenario(&dir.path().join("chat"), batches, ask);
    if ask && launches == 1 {
        parts.gate = Gate::new(Box::new(AskSend));
    }
    let calls = Arc::new(AtomicUsize::new(0));
    parts.plugs = Dispatcher::new(Plugs {
        acts_after: vec![Box::new(CountedNote {
            calls: calls.clone(),
            slots: batches[0].len(),
        })],
        ..Plugs::default()
    })
    .unwrap();
    let mut settings = opening(batches[0][0]);
    for &name in &batches[0][1..] {
        if !settings.tools.iter().any(|tool| tool.name == name) {
            settings.tools.extend(opening(name).tools);
            settings.grant.tools.push(name.into());
        }
    }
    if hidden {
        // Keep the hidden value exclusive to ARGS.
        settings.tools[0].about = "Read a file.".into();
        parts.hidden.push("sample".into());
    }
    timeout(Duration::from_secs(5), async {
        let first = Some(("go".into(), Delivery::Immediate));
        let live = Icarus::new(parts)
            .open(key(), settings, How::Create, first)
            .await
            .unwrap();
        let mut events = live.events();
        let mut refused = false;
        let mut done = 0;
        loop {
            match next_action(&mut events).await {
                EventKind::Question { id, reason, .. } => {
                    assert!(ask && !refused);
                    assert_eq!(done, launches);
                    assert_eq!(reason, Reason::Permission);
                    assert_eq!(live.answer(id, Decision::No).await, Ok(Status::Taken));
                    refused = true;
                }
                EventKind::ToolEnded {
                    how: Outcome::Done, ..
                } => done += 1,
                EventKind::QuestionClosed { yes: false, .. }
                | EventKind::ToolStarted { .. }
                | EventKind::ToolEnded { .. } => {}
                EventKind::Ended {
                    answer: Some(text), ..
                } => {
                    // The scenario echoes text blocks from the very next request.
                    assert_eq!(text.matches(expected).count(), 1, "{text}");
                    break;
                }
                other => panic!("unexpected batch event: {other:?}"),
            }
        }
        live.close().await.unwrap();
        assert_eq!(refused, ask);
        assert_eq!(counts.launches.load(SeqCst), launches);
        assert_eq!(calls.load(SeqCst), 1);
    })
    .await
    .expect("waiting for the after note stalled");
}

#[tokio::test]
async fn policy_denies_every_call() {
    check(
        &[&["read_denied", "read_denied"]],
        false,
        false,
        "read_denied Blocked, read_denied Blocked",
        0,
    )
    .await;
}

#[tokio::test]
async fn person_refuses_the_only_call() {
    check(&[&["read"]], true, false, "read Blocked", 0).await;
}

#[tokio::test]
async fn completed_read_precedes_the_final_denial() {
    check(
        &[&["read", "read_denied"]],
        false,
        false,
        "read Done, read_denied Blocked",
        1,
    )
    .await;
}

#[tokio::test]
async fn person_denies_the_last_call_after_a_completed_read() {
    check(
        &[&["read", "send"]],
        true,
        false,
        "read Done, send Blocked",
        1,
    )
    .await;
}

#[tokio::test]
async fn hidden_arguments_block_the_only_call() {
    check(&[&["read"]], false, true, "read Blocked", 0).await;
}
