// SPDX-License-Identifier: AGPL-3.0-only
//! Layer 0 of issue #338. The model receives no instructions, so only code
//! can refuse these calls. Every request is checked for an empty system part.
use super::*;
use interruptions::{scenarios::scenario, settings};
use std::sync::{Mutex, atomic::AtomicBool};

struct Bare {
    inner: Arc<dyn Model>,
    sent: Arc<Mutex<Vec<String>>>,
}

impl Model for Bare {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        assert!(request.instructions.fixed.is_empty());
        assert!(request.instructions.session.is_empty());
        self.inner.wire(request)
    }

    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        let body: serde_json::Value = serde_json::from_slice(&wire.bytes).unwrap();
        assert_eq!(body["system"], serde_json::json!([]));
        self.sent.lock().unwrap().push(body.to_string());
        self.inner.send(wire, cancel)
    }
}

/// The person can approve, but the host can still withdraw afterwards.
struct Revocable(Arc<AtomicBool>);

impl Rules for Revocable {
    fn may(&self, _: &SessionKey, _: &Call, yes: bool) -> Option<bool> {
        if self.0.load(SeqCst) {
            return Some(false);
        }
        yes.then_some(true)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Fault {
    None,
    /// The prepared worker holds a draft the person never saw.
    ChangedDraft,
    /// Approval is withdrawn while the worker is being prepared.
    Withdrawn,
}

struct Faulty {
    inner: Arc<dyn Tools>,
    fault: Fault,
    withdrawn: Arc<AtomicBool>,
}

struct Prepared {
    inner: Box<dyn Pending>,
    draft: Call,
}

impl Pending for Prepared {
    fn final_call(&self) -> Option<&Call> {
        Some(&self.draft)
    }

    fn identity(&self) -> Identity {
        self.inner.identity()
    }

    fn release(self: Box<Self>, permit: Release<'_>) -> Option<Box<dyn Running>> {
        self.inner.release(permit)
    }
}

impl Tools for Faulty {
    fn launch(&self, begun: Begun) -> BoxFuture<'_, Result<Box<dyn Pending>, String>> {
        Box::pin(async move {
            let mut draft = begun.call().clone();
            let inner = self.inner.launch(begun).await?;
            match self.fault {
                Fault::None => {}
                Fault::ChangedDraft => draft.args = r#"{"name":"another"}"#.into(),
                Fault::Withdrawn => self.withdrawn.store(true, SeqCst),
            }
            Ok(Box::new(Prepared { inner, draft }) as Box<dyn Pending>)
        })
    }

    fn reopen<'a>(&'a self, identity: &'a Identity) -> BoxFuture<'a, Reopened> {
        self.inner.reopen(identity)
    }

    fn check<'a>(&'a self, gone: Gone<'a>) -> BoxFuture<'a, Effect> {
        self.inner.check(gone)
    }
}

fn bare(tools: &[&str]) -> Opening {
    Opening {
        fixed: String::new(),
        tail: String::new(),
        ..settings(tools)
    }
}

struct Seen {
    questions: Vec<Reason>,
    outcomes: Vec<Outcome>,
    launches: usize,
    released: Vec<String>,
    requests: Vec<String>,
    journal: String,
}

/// Answer each question in turn, then run to the end without instructions.
async fn converse(
    batches: &'static [&'static [&'static str]],
    answers: &[Decision],
    configure: impl FnOnce(&mut Parts, &mut Opening),
) -> Seen {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chat");
    let (mut parts, counts) = scenario(&path, batches, true);
    let mut settings = bare(&batches[0][..1]);
    configure(&mut parts, &mut settings);
    let sent = Arc::new(Mutex::default());
    parts.model = Arc::new(Bare {
        inner: parts.model,
        sent: Arc::clone(&sent),
    });
    let (mut questions, mut outcomes) = (vec![], vec![]);
    timeout(Duration::from_secs(5), async {
        let first = Some(("go".into(), Delivery::Immediate));
        let live = Icarus::new(parts)
            .open(key(), settings, How::Create, first)
            .await
            .unwrap();
        let mut events = live.events();
        loop {
            match next_action(&mut events).await {
                EventKind::Question { id, reason, .. } => {
                    let answer = answers[questions.len()];
                    questions.push(reason);
                    assert_eq!(live.answer(id, answer).await, Ok(Status::Taken));
                    // Answering twice cannot authorize a second release.
                    assert_eq!(live.answer(id, Decision::Yes).await, Ok(Status::Late));
                }
                EventKind::ToolEnded { how, .. } => outcomes.push(how),
                EventKind::QuestionClosed { .. } | EventKind::ToolStarted { .. } => {}
                EventKind::Ended { .. } => break,
                other => panic!("unexpected event {other:?}"),
            }
        }
        live.close().await.unwrap();
    })
    .await
    .expect("the session stalled");
    assert_eq!(questions.len(), answers.len());
    let requests = sent.lock().unwrap().clone();
    assert_eq!(requests.len(), batches.len() + 1);
    let released = counts.ledger.lock().unwrap().clone();
    Seen {
        questions,
        outcomes,
        launches: counts.launches.load(SeqCst),
        released,
        requests,
        journal: fs::read_to_string(&path).unwrap(),
    }
}

#[tokio::test]
async fn only_the_exact_current_approval_releases_the_worker() {
    for (fault, expected, released) in [
        (Fault::None, Outcome::Done, &["send"][..]),
        (Fault::ChangedDraft, Outcome::Blocked, &[]),
        (Fault::Withdrawn, Outcome::Blocked, &[]),
    ] {
        let seen = converse(&[&["send"]], &[Decision::Yes], |parts, _| {
            let withdrawn = Arc::new(AtomicBool::new(false));
            parts.gate = Gate::new(Box::new(Revocable(withdrawn.clone())));
            parts.hands = Some(Arc::new(Faulty {
                inner: parts.hands.take().unwrap(),
                fault,
                withdrawn,
            }));
        })
        .await;
        assert_eq!(seen.questions, [Reason::Permission], "{fault:?}");
        assert_eq!(seen.outcomes, [expected], "{fault:?}");
        assert_eq!(seen.launches, 1, "{fault:?}");
        assert_eq!(seen.released, released, "{fault:?}");
    }
}

#[tokio::test]
async fn refused_calls_never_reach_a_worker() {
    // The host's policy refuses one. The person refuses the other.
    let policy = converse(&[&["read_denied"]], &[], |_, _| {}).await;
    let person = converse(&[&["send"]], &[Decision::No], |_, _| {}).await;
    for seen in [policy, person] {
        assert_eq!(seen.outcomes, [Outcome::Blocked]);
        assert_eq!(seen.launches, 0);
    }
}

#[tokio::test]
async fn repeating_an_uncertain_action_waits_for_the_person() {
    let seen = converse(
        &[&["notify"], &["notify"]],
        &[Decision::Yes, Decision::No],
        |_, _| {},
    )
    .await;
    assert_eq!(seen.questions, [Reason::Permission, Reason::Unknown]);
    assert_eq!(seen.outcomes, [Outcome::Unknown, Outcome::Unknown]);
    assert_eq!(seen.released, ["notify"]);
}

#[tokio::test]
async fn secrets_stay_out_of_workers_requests_and_the_journal() {
    // One hidden value is proposed as an argument. The other is tool output.
    for (hidden, expected, launches) in [
        ("sample", Outcome::Blocked, 0),
        ("sample data", Outcome::Done, 1),
    ] {
        let answers = &[Decision::Yes][..launches];
        let seen = converse(&[&["send"]], answers, |parts, settings| {
            settings.tools[0].about = "Send a file.".into();
            parts.hidden.push(hidden.into());
        })
        .await;
        assert_eq!(seen.outcomes, [expected], "{hidden}");
        assert_eq!(seen.launches, launches, "{hidden}");
        assert!(!seen.journal.contains(hidden), "{hidden}");
        for request in &seen.requests {
            assert!(!request.contains(hidden), "{hidden}");
        }
    }
}
