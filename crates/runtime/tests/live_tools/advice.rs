// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use psys_runtime::advice::*;
use std::sync::Mutex;

struct Checks {
    object: bool,
    warnings: Mutex<Vec<Warning>>,
}

impl Advisor for Checks {
    fn object(&self, _: Context<'_>, call: &Call) -> bool {
        assert_eq!(call.tool, "read");
        self.object
    }
    fn stop_score(&self, _: Context<'_>, why: psys_loop::Why) -> Option<u8> {
        assert_eq!(why, psys_loop::Why::CutOff);
        Some(89)
    }
    fn warn(&self, _: Context<'_>, warning: Warning) {
        self.warnings.lock().unwrap().push(warning);
    }
}

#[tokio::test]
async fn objections_neither_grant_nor_deny_and_waiting_is_normal() {
    for object in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let (mut parts, _, counts) = fixture(
            &dir.path().join("chat"),
            Script::new("read", How::Create),
            true,
        );
        let checks = Arc::new(Checks {
            object,
            warnings: Mutex::default(),
        });
        parts.advisor = Some(checks.clone());
        let live = Icarus::new(parts)
            .open(
                key(),
                opening("read"),
                How::Create,
                Some(("go".into(), Delivery::Immediate)),
            )
            .await
            .unwrap();
        let mut events = live.events();
        let EventKind::Question { id, .. } = next_action(&mut events).await else {
            panic!("permission bypassed")
        };
        assert_eq!(counts.launches.load(SeqCst), 0);
        let expected = if object {
            vec![Warning::ToolObjection { act: 0 }]
        } else {
            vec![]
        };
        assert_eq!(*checks.warnings.lock().unwrap(), expected);
        assert_eq!(live.answer(id, Decision::Yes).await, Ok(Status::Taken));
        loop {
            if let EventKind::Ended { answer, .. } = next_action(&mut events).await {
                assert_eq!(answer.as_deref(), Some("finished"));
                break;
            }
        }
        live.close().await.unwrap();
        assert_eq!(counts.launches.load(SeqCst), 1);
        assert_eq!(*checks.warnings.lock().unwrap(), expected);
    }
}

#[test]
fn korean_claims_get_the_same_second_look() {
    let ran = Evidence {
        seq: 12,
        tool: "shell",
        kind: Kind::Outward,
        how: Outcome::Done,
    };
    let failed = Evidence {
        how: Outcome::Failed,
        ..ran
    };
    for text in [
        "테스트를 실행했습니다.",
        "제가 메일을 보냈습니다!",
        "설정을 확인했고 보고서를 저장했어요.",
        "네. 방금 배포했습니다.",
        "이번에는 테스트를 실행했습니다.",
        "서버에서는 이 명령을 실행했습니다.",
    ] {
        assert!(Assessment::default().recheck(text, &[]), "{text}");
        assert!(!Assessment::default().recheck(text, &[ran]), "{text}");
    }
    for text in ["버그를 수정했습니다.", "작업을 완료했습니다."] {
        // A translation or a plan is finished without a call.
        assert!(!Assessment::default().recheck(text, &[]), "{text}");
        assert!(Assessment::default().recheck(text, &[failed]), "{text}");
        assert!(
            !Assessment::default().recheck(text, &[failed, ran]),
            "{text}"
        );
    }
    for text in [
        "테스트를 실행했나요?",
        "테스트를 실행했습니까?",
        "테스트를 실행하겠습니다.",
        "테스트를 실행하지 않았습니다.",
        "아직 메일을 못 보냈습니다.",
        "철수가 메일을 보냈습니다.",
        "지난번에 테스트를 실행했습니다.",
        "팀은 어제 배포했습니다.",
        "그는 \"메일을 보냈습니다",
        "이 명령은 테스트를 실행합니다.",
    ] {
        assert!(!Assessment::default().recheck(text, &[]), "{text}");
    }
}

#[test]
fn only_suspect_claims_get_a_second_look() {
    let receipt = Evidence {
        seq: 12,
        tool: "read",
        kind: Kind::Read,
        how: Outcome::Done,
    };
    let ran = Evidence {
        tool: "shell",
        kind: Kind::Outward,
        ..receipt
    };
    let failed = Evidence {
        how: Outcome::Failed,
        ..ran
    };
    for text in ["I ran the tests.", "Sent!", "I have saved the report."] {
        assert!(Assessment::default().recheck(text, &[]));
    }
    for text in [
        "What should I run?",
        "Done!",
        "I have completed the translation.",
        "I haven't done that.",
        "If you ran it, paste the output.",
        "The answer is 42.",
        "Ran is a film by Kurosawa.",
    ] {
        assert!(!Assessment::default().recheck(text, &[]));
    }
    assert!(!Assessment::default().recheck("Done.", &[receipt]));
    assert!(Assessment::default().recheck("I ran the tests.", &[receipt]));
    for text in ["I ran the tests.", "Saved the report.", "Sent."] {
        assert!(!Assessment::default().recheck(text, &[ran]));
    }
    assert!(!Assessment::default().recheck("I ran the tests. They fail.", &[failed]));
    assert!(Assessment::default().recheck("Saved the report.", &[failed]));
    // A failure that was put right is ordinary work.
    assert!(!Assessment::default().recheck("Done.", &[failed, ran]));
    assert!(!Assessment::default().recheck("Done.", &[ran, failed]));
    assert!(Assessment::default().recheck("Done.", &[failed]));
    assert!(!Assessment::default().recheck("I ran out of time.", &[]));
    assert!(Assessment::default().recheck(
        "Done.",
        &[Evidence {
            how: Outcome::Unknown,
            ..receipt
        }]
    ));
    assert!(
        Assessment {
            mismatch: true,
            ..Default::default()
        }
        .recheck("It was blue.", &[receipt])
    );
    assert!(
        Assessment {
            claimed_results: vec![11],
            ..Default::default()
        }
        .recheck("Read successfully", &[receipt])
    );
    assert!(
        !Assessment {
            claimed_results: vec![12],
            ..Default::default()
        }
        .recheck("Read successfully", &[receipt])
    );
}

#[test]
fn every_site_needs_its_own_paired_win() {
    use Site::*;
    for site in [
        Worker,
        Tier,
        Effort,
        Shape,
        Grounding,
        Completion,
        ToolObjection,
        UnexpectedStop,
        Retention,
        FreeTurn,
        Reaction,
        Continuation,
        Location,
        Recall,
        EvidenceSelection,
        Skill,
        Delegation,
        Correction,
        ClaimConflict,
        TurnAction,
    ] {
        let compare = |base, candidate, pairs: &[(u32, u32)]| {
            Comparison::paired(site, base, candidate, pairs.iter().copied())
        };
        let writer = ("writer", 50);
        let win = compare(writer, writer, &[(2, 3), (4, 4)]);
        let default = match site {
            Worker | Tier | Effort | Shape | Skill | Delegation | TurnAction => {
                Mode::Recommendation
            }
            FreeTurn | Reaction | Continuation | Retention | Recall | EvidenceSelection => {
                Mode::Ranking
            }
            _ => Mode::Warning,
        };
        assert_eq!(site.mode(), default);
        assert!(!site.eligible(None));
        assert!(site.eligible(Some(&win)));
        for bad in [
            compare(writer, writer, &[]),
            compare(writer, writer, &[(1, 1)]),
            compare(writer, writer, &[(0, 10), (1, 0)]),
            compare(writer, ("other", 50), &[(1, 2)]),
            compare(("writer", 51), writer, &[(1, 2)]),
            compare(("writer", 0), ("writer", 0), &[(1, 2)]),
        ] {
            assert!(!site.eligible(Some(&bad)));
        }
        assert!(!(if site == Worker { Tier } else { Worker }).eligible(Some(&win)));
    }
}

struct Final(&'static str, Stop);
impl Model for Final {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        common::render(request)
    }
    fn send<'a>(
        &'a self,
        _: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async move {
            let pieces = [Piece::Text(self.0.into()), Piece::End(self.1.clone())];
            Ok(Box::new(Pieces(pieces.into_iter())) as Box<dyn Answering>)
        })
    }
}

#[tokio::test]
async fn answer_warnings_and_abrupt_ends_do_not_change_the_final_result() {
    use psys_loop::Why;
    for (text, stop, expected) in [
        ("I ran the tests.", Stop::Done, Some(Warning::RecheckAnswer)),
        ("Which tests should I run?", Stop::Done, None),
        (
            "Partial",
            Stop::CutOff,
            Some(Warning::UnexpectedStop {
                why: Why::CutOff,
                score: Some(89),
            }),
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let (mut parts, _, counts) =
            fixture(&dir.path().join("chat"), Final(text, stop.clone()), false);
        let checks = Arc::new(Checks {
            object: false,
            warnings: Mutex::default(),
        });
        parts.advisor = Some(checks.clone());
        let live = Icarus::new(parts)
            .open(
                key(),
                opening("read"),
                How::Create,
                Some(("go".into(), Delivery::Immediate)),
            )
            .await
            .unwrap();
        let mut events = live.events();
        loop {
            if let EventKind::Ended { answer, .. } = next_action(&mut events).await {
                assert_eq!(answer.as_deref(), (stop == Stop::Done).then_some(text));
                assert_eq!(*checks.warnings.lock().unwrap(), expected.as_slice());
                break;
            }
        }
        live.close().await.unwrap();
        assert_eq!(counts.launches.load(SeqCst), 0);
    }
}

#[tokio::test]
async fn judgment_gateway_outage_stops_before_writer_and_external_action() {
    use psys_runtime::{Error, Module, RunHealth};
    struct Outage;
    impl TurnObserver for Outage {
        fn observe<'a>(&'a self, turn: TurnEvidence<'a>, _: &'a Cancel) -> BoxFuture<'a, ()> {
            Box::pin(async move {
                assert_eq!(turn.words, "go");
                turn.health.stop(Module::Gateway);
            })
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let (mut parts, model, counts) = fixture(
        &dir.path().join("chat"),
        Script::new("send", How::Create),
        false,
    );
    parts.turn_observer = Some(Arc::new(Outage));
    let live = Icarus::new(parts)
        .open(
            key(),
            opening("send"),
            How::Create,
            Some(("go".into(), Delivery::Immediate)),
        )
        .await
        .unwrap();
    let health: RunHealth = live.health();
    assert_eq!(
        timeout(Duration::from_secs(3), health.stopped())
            .await
            .unwrap(),
        Module::Gateway
    );
    assert_eq!(live.close().await, Err(Error::Unavailable(Module::Gateway)));
    assert_eq!(model.sends.load(SeqCst), 0);
    assert_eq!(counts.launches.load(SeqCst), 0);
}

#[tokio::test]
async fn a_hung_turn_observer_only_delays_the_writer_briefly() {
    struct Hung;
    impl TurnObserver for Hung {
        fn observe<'a>(&'a self, _: TurnEvidence<'a>, _: &'a Cancel) -> BoxFuture<'a, ()> {
            Box::pin(std::future::pending())
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let (mut parts, model, _) = fixture(
        &dir.path().join("chat"),
        Script::new("send", How::Create),
        false,
    );
    parts.turn_observer = Some(Arc::new(Hung));
    let live = Icarus::new(parts)
        .open(
            key(),
            opening("send"),
            How::Create,
            Some(("go".into(), Delivery::Immediate)),
        )
        .await
        .unwrap();
    timeout(Duration::from_secs(4), async {
        while model.sends.load(SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the writer never ran");
    let _ = live.close().await;
}

#[tokio::test]
async fn the_turn_observer_sees_the_notes_declared_as_recalled_under_any_name() {
    use psys_outlets::outlets::{Cx, Declaration, Heard, HeardIn, Plug, PlugError, Plugs};
    struct Say(&'static str);
    impl Plug<Heard> for Say {
        fn name(&self) -> &str {
            self.0
        }
        fn at<'a>(
            &'a self,
            _: &'a HeardIn,
            _: &'a Cx,
        ) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
            Box::pin(async {
                Ok(vec![Note {
                    text: self.0.into(),
                    seen: Seen::ModelOnly,
                    from: vec![],
                }])
            })
        }
    }
    struct Notes(Mutex<Vec<String>>);
    impl TurnObserver for Notes {
        fn observe<'a>(&'a self, turn: TurnEvidence<'a>, _: &'a Cancel) -> BoxFuture<'a, ()> {
            let notes = turn.notes.iter().map(|note| note.text.clone());
            self.0.lock().unwrap().extend(notes);
            Box::pin(async {})
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let (mut parts, _, _) = fixture(
        &dir.path().join("chat"),
        Script::new("send", How::Create),
        false,
    );
    let mut plugs = Plugs {
        heard: vec![Box::new(Say("acme.heard")), Box::new(Say("moirai.heard"))],
        ..Default::default()
    };
    plugs.declare(
        "acme.heard",
        Declaration {
            recalls: true,
            ..Default::default()
        },
    );
    parts.plugs = psys_runtime::host::dispatch::Dispatcher::new(plugs).unwrap();
    let seen = Arc::new(Notes(Mutex::default()));
    parts.turn_observer = Some(seen.clone());
    let live = Icarus::new(parts)
        .open(
            key(),
            opening("send"),
            How::Create,
            Some(("go".into(), Delivery::Immediate)),
        )
        .await
        .unwrap();
    let mut events = live.events();
    while !matches!(next_action(&mut events).await, EventKind::Ended { .. }) {}
    live.close().await.unwrap();
    assert_eq!(*seen.0.lock().unwrap(), ["acme.heard"]);
}
