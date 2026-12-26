// SPDX-License-Identifier: MIT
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

fn through(journal: &str, event: &str) -> String {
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
        checked_effect: (!matches!(expected, Expected::Unknown)).then_some(Effect::DidNotHappen),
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
