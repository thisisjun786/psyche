// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use interruptions::scenarios::scenario;
use psyche_outlets::outlets::{ActBefore, ActIn, Cx, Narrow, Plug, PlugError, Plugs};
use psyche_runtime::host::dispatch::Dispatcher;

struct Unattended;

impl Rules for Unattended {
    fn may(&self, _: &SessionKey, _: &Call, _: bool) -> Option<bool> {
        Some(true)
    }

    fn may_resume(&self, who: &SessionKey, call: &Call) -> bool {
        who == &key() && call.tool == "send"
    }
}

struct Restrict(Narrow);

impl Plug<ActBefore> for Restrict {
    fn name(&self) -> &str {
        "restrict"
    }

    fn at<'a>(&'a self, _: &'a ActIn, _: &'a Cx) -> BoxFuture<'a, Result<Narrow, PlugError>> {
        Box::pin(async { Ok(self.0.clone()) })
    }
}

pub(super) fn through(journal: &str, event: &str) -> String {
    let marker = format!(r#"\"event\":\"{event}\""#);
    let mut prefix = String::new();
    for batch in journal.split_inclusive('\n') {
        prefix.push_str(batch);
        if batch.contains(&marker) {
            return prefix;
        }
    }
    panic!("missing durable {event}")
}

enum Expected {
    Run(u64),
    Ask,
    Block,
    Happened,
    Unknown,
}

fn settings() -> Opening {
    // The hidden argument in the masking case must not change the catalog.
    let mut settings = opening("send");
    settings.tools[0].about = "Send a letter.".into();
    settings
}

async fn start(parts: Parts) -> psyche_runtime::Live {
    Icarus::new(parts)
        .open(
            key(),
            settings(),
            How::Create,
            Some(("go".into(), Delivery::Immediate)),
        )
        .await
        .unwrap()
}

async fn resume(prefix: &str, unattended: bool, narrow: Narrow, expected: Expected) -> String {
    timeout(
        Duration::from_secs(5),
        reopen(prefix, unattended, narrow, expected),
    )
    .await
    .unwrap_or_else(|_| panic!("recovery stalled after {} batches", prefix.lines().count()))
}

async fn reopen(prefix: &str, unattended: bool, narrow: Narrow, expected: Expected) -> String {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("resume");
    fs::write(&path, prefix).unwrap();
    let (mut parts, _) = scenario(&path, &[], false);
    if unattended {
        parts.gate = Gate::new(Box::new(Unattended));
    }
    parts.plugs = Dispatcher::new(Plugs {
        act_before: vec![Box::new(Restrict(narrow))],
        ..Default::default()
    })
    .unwrap();
    let counts = Arc::new(Counts {
        checked_effect: Some(match expected {
            Expected::Unknown => Effect::Unknown,
            Expected::Happened => Effect::Happened,
            _ => Effect::DidNotHappen,
        }),
        ..Default::default()
    });
    parts.hands = Some(Arc::new(Hands {
        journal: path.clone(),
        counts: counts.clone(),
    }));
    let live = Icarus::new(parts)
        .open(key(), settings(), How::Resume, None)
        .await
        .unwrap();
    let mut events = live.events();
    let outcome = match expected {
        Expected::Run(rev) => {
            let EventKind::ToolStarted { call, .. } = next_action(&mut events).await else {
                panic!("expected automatic send at revision {rev}")
            };
            assert_eq!((call.act.id, call.act.rev), (0, rev));
            Outcome::Done
        }
        Expected::Ask => {
            assert!(matches!(
                next_action(&mut events).await,
                EventKind::Question {
                    reason: Reason::Permission,
                    ..
                }
            ));
            Outcome::Blocked
        }
        Expected::Block => Outcome::Blocked,
        Expected::Happened => Outcome::Done,
        Expected::Unknown => Outcome::Unknown,
    };
    if !matches!(expected, Expected::Ask) {
        assert_eq!(
            next_action(&mut events).await,
            EventKind::ToolEnded {
                call_id: "a_0".into(),
                how: outcome,
            }
        );
        assert!(matches!(
            next_action(&mut events).await,
            EventKind::Ended { .. }
        ));
    }
    live.close().await.unwrap();
    if matches!(expected, Expected::Happened | Expected::Unknown) {
        assert_eq!(counts.checks.load(SeqCst), 1);
    }
    let runs = usize::from(matches!(expected, Expected::Run(_)));
    assert_eq!(counts.launches.load(SeqCst), runs);
    assert_eq!(counts.releases.load(SeqCst), runs);
    fs::read_to_string(path).unwrap()
}

#[tokio::test]
async fn only_an_approved_send_can_resume_under_a_current_grant() {
    use Expected::*;
    use Narrow::NoObjection;
    let launched = timeout(Duration::from_secs(5), async {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chat");
        let (parts, _) = scenario(&path, &[&["send"]], true);
        let live = start(parts).await;
        let mut events = live.events();
        let EventKind::Question { id, .. } = next_action(&mut events).await else {
            panic!("expected an initial permission question")
        };
        assert_eq!(live.answer(id, Decision::Yes).await, Ok(Status::Taken));
        while !matches!(next_action(&mut events).await, EventKind::Ended { .. }) {}
        live.close().await.unwrap();

        fs::read_to_string(path.with_extension("crash")).unwrap()
    })
    .await
    .expect("initial approval stalled");
    resume(&through(&launched, "called"), true, NoObjection, Ask).await;
    let yes = through(&launched, "yes");
    resume(&yes, true, NoObjection, Run(0)).await;
    resume(&yes, false, NoObjection, Ask).await;
    resume(&launched, true, NoObjection, Unknown).await;
    resume(&launched, true, NoObjection, Happened).await;
    let retried = resume(&launched, true, NoObjection, Run(1)).await;
    let checked = through(&retried, "checked");
    resume(&checked, true, NoObjection, Run(1)).await;
    resume(&checked, false, NoObjection, Ask).await;
    resume(&checked, true, Narrow::Ask("review".into()), Ask).await;
    resume(&checked, true, Narrow::Deny("blocked".into()), Block).await;
}

#[tokio::test]
async fn unattended_grant_cannot_restore_masked_arguments() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chat");
    let (mut parts, _) = scenario(&path, &[&["send"]], false);
    parts.hidden.push("sample".into());
    let live = start(parts).await;
    let mut events = live.events();
    while !matches!(next_action(&mut events).await, EventKind::Ended { .. }) {}
    live.close().await.unwrap();
    let called = through(&fs::read_to_string(path).unwrap(), "called");
    assert!(called.contains("_psyche_masked"));
    resume(&called, true, Narrow::NoObjection, Expected::Block).await;
}

#[tokio::test]
async fn a_deferred_send_does_not_hold_back_its_approved_sibling_after_recovery() {
    timeout(Duration::from_secs(5), async {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chat");
        let (parts, counts) = scenario(&path, &[&["send_slow", "send", "send"]], true);
        let mut settings = settings();
        settings.tools.push(opening("send_slow").tools.remove(0));
        settings.grant.tools.push("send_slow".into());
        let live = Icarus::new(parts)
            .open(
                key(),
                settings.clone(),
                How::Create,
                Some(("go".into(), Delivery::Immediate)),
            )
            .await
            .unwrap();
        let mut events = live.events();
        let mut questions = vec![];
        while questions.len() < 3 {
            if let EventKind::Question { id, .. } = next_action(&mut events).await {
                questions.push(id);
            }
        }
        // A new request leaves a placeholder for every open question.
        live.say("continue", Delivery::Immediate).await.unwrap();
        while !matches!(events.recv().await.unwrap().kind, EventKind::Text(_)) {}
        assert_eq!(
            live.answer(questions[0], Decision::Yes).await,
            Ok(Status::Taken)
        );
        counts.first_started.notified().await;
        for id in &questions[1..] {
            assert_eq!(live.answer(*id, Decision::Yes).await, Ok(Status::Taken));
        }
        counts.last_finished.notify_one();
        while !matches!(next_action(&mut events).await, EventKind::Ended { .. }) {}
        live.close().await.unwrap();

        // The first remaining send was allowed but has no launch receipt.
        let journal = fs::read_to_string(&path).unwrap();
        let allowed = r#"\"event\":\"allowed\",\"id\":1"#;
        let end = journal.find(allowed).unwrap();
        let end = end + journal[end..].find('\n').unwrap() + 1;
        let path = dir.path().join("resume");
        fs::write(&path, &journal[..end]).unwrap();
        let (mut parts, counts) = scenario(&path, &[], false);
        parts.gate = Gate::new(Box::new(Unattended));
        let live = Icarus::new(parts)
            .open(key(), settings, How::Resume, None)
            .await
            .unwrap();
        let mut events = live.events();
        let mut started = vec![];
        let answer = loop {
            match next_action(&mut events).await {
                EventKind::ToolStarted { call, .. } => started.push((call.act.id, call.act.rev)),
                EventKind::ToolEnded { how, .. } => assert_eq!(how, Outcome::Done),
                EventKind::Ended { answer, .. } => break answer.unwrap(),
                _ => {}
            }
        };
        live.close().await.unwrap();
        started.sort();
        assert_eq!(started, [(1, 1), (2, 0)]);
        assert_eq!(counts.launches.load(SeqCst), 2);
        assert_eq!(counts.releases.load(SeqCst), 2);
        let journal = fs::read_to_string(&path).unwrap();
        for id in ["a_0", "b_0", "c_0"] {
            let result = format!(r#"\"kind\":\"late_tool\",\"data\":{{\"id\":\"{id}\""#);
            assert_eq!(journal.matches(&result).count(), 1, "{id}");
            assert_eq!(answer.matches(&format!("({id}) Done")).count(), 1, "{id}");
        }
    })
    .await
    .unwrap();
}
