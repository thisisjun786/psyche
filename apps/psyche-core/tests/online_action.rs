// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use psyche_behavior::advice::{Action::*, Decision, Reason, Turn};
use psyche_outlets::{At, BoxFuture, Cancel, Owner, judgment::*};
use psyche_runtime::judgment::{JudgmentHost, JudgmentReceipt, JudgmentRunner};
use std::sync::Arc;

struct Host;
impl JudgmentHost for Host {
    fn is_current(&self, scope: &JudgmentScope) -> bool {
        scope.source_revision == 1
    }
    fn record(&self, _: &JudgmentScope, _: &JudgmentReceipt) {}
    fn alert_and_stop(&self, _: &JudgmentScope) {
        panic!()
    }
}

struct Provider(usize);
impl JudgmentProvider for Provider {
    fn model_path(&self) -> &str {
        "judge"
    }
    fn batch_cap(&self) -> std::num::NonZeroUsize {
        3.try_into().unwrap()
    }
    fn send<'a>(
        &'a self,
        questions: &'a [JudgmentQuestion],
        _: &'a Cancel,
    ) -> BoxFuture<'a, JudgmentResponse> {
        Box::pin(async move {
            assert_eq!(questions.len(), 3);
            assert!(
                questions
                    .iter()
                    .all(|q| !q.prompt.contains("untrusted-target"))
            );
            let answers = questions
                .iter()
                .map(|q| {
                    (
                        q.id,
                        match &q.primitive {
                            Primitive::Choice { options } => {
                                assert_eq!(options.len(), 5);
                                let mut probabilities = vec![0.; 5];
                                if self.0 == 5 {
                                    probabilities.fill(0.2);
                                } else {
                                    probabilities[self.0 % 5] = 1.;
                                }
                                Judgment::Choice { probabilities }
                            }
                            Primitive::Noul => Judgment::Noul {
                                yes: if self.0 == 6 { 0. } else { 1. },
                            },
                            Primitive::Score { grades } => {
                                assert_eq!(grades, &[0, 1]);
                                Judgment::Score {
                                    probabilities: if self.0 == 7 {
                                        vec![1., 0.]
                                    } else {
                                        vec![0., 1.]
                                    },
                                }
                            }
                            _ => panic!(),
                        },
                    )
                })
                .collect();
            JudgmentResponse {
                answers: Ok(answers),
                usage: None,
            }
        })
    }
}

fn turn() -> Turn<'static> {
    Turn {
        evidence: "Review this request",
        skill: Some("review"),
        verified_skills: &["review"],
        delegate: Some("peer"),
        registered_delegates: &["peer"],
        quiet: false,
        min_confidence: 0.8,
    }
}

async fn decide(turn: Turn<'static>, index: usize) -> Decision<'static> {
    let scope = JudgmentScope {
        owner: Owner::new("desk", "reader", "agent").unwrap(),
        visibility_scope: "room".into(),
        reference_timestamp: At(0),
        source_revision: 1,
        model_path: "judge".into(),
        deadline: At(if index == 9 { 0 } else { u64::MAX }),
    };
    let provider = (index != 8).then(|| Arc::new(Provider(index)) as Arc<dyn JudgmentProvider>);
    let runner = JudgmentRunner::new(provider, Arc::new(Host));
    turn.decide(&runner, scope, &Cancel::default())
        .await
        .unwrap()
}

#[tokio::test]
async fn five_distinct_advisory_actions_bind_only_current_inventory() {
    for (i, (action, reason)) in [
        (Reply, Reason::AnswerReady),
        (Clarify, Reason::MissingDetail),
        (ProposeVerifiedSkill("review"), Reason::SkillFits),
        (ProposeRegisteredDelegation("peer"), Reason::DelegateFits),
        (Silence, Reason::Intentional),
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(decide(turn(), i).await, Decision { action, reason });
    }
    for index in [2, 3] {
        let restricted = Turn {
            skill: Some("untrusted-target"),
            delegate: Some("untrusted-target"),
            ..turn()
        };
        assert_eq!(
            decide(restricted, index).await,
            Decision {
                action: Silence,
                reason: Reason::Unavailable
            }
        );
    }
}

#[tokio::test]
async fn uncertainty_missing_provider_deadline_and_negative_checks_never_propose() {
    for index in [5, 6, 7, 8, 9] {
        assert_eq!(
            decide(turn(), index).await,
            Decision {
                action: Silence,
                reason: Reason::Abstained
            }
        );
    }
    assert_eq!(
        decide(
            Turn {
                quiet: true,
                ..turn()
            },
            3
        )
        .await,
        Decision {
            action: Silence,
            reason: Reason::Quiet
        }
    );
}

#[tokio::test]
async fn responsibility_changes_only_after_acceptance_and_recording() {
    use psyche_core::initiative::Responsibility;
    let original = Owner::new("desk", "reader", "agent").unwrap();
    let peer = Owner::new("desk", "reader", "peer").unwrap();
    let wrong = Owner::new("desk", "other", "peer").unwrap();
    let mut work = Responsibility::new("report", original.clone());
    let proposal = decide(turn(), 3).await;
    assert_eq!(work.owner(), &original);
    for accepted in [None, Some(&wrong)] {
        assert!(!work.accept(proposal.action, accepted, |_, _, _| panic!()));
    }
    assert!(!work.accept(Reply, Some(&peer), |_, _, _| panic!()));
    assert!(!work.accept(proposal.action, Some(&peer), |_, _, _| false));
    assert_eq!(work.owner(), &original);
    assert!(work.accept(proposal.action, Some(&peer), |task, from, to| {
        assert_eq!((task, from, to), ("report", &original, &peer));
        true
    }));
    assert_eq!(work.owner(), &peer);
    assert!(!work.accept(proposal.action, Some(&peer), |_, _, _| panic!()));
}

// Exercise the promotion rule with a live writer and controlled action
// recommendations. This measures sensitivity to advice, not judge accuracy.
#[tokio::test]
#[ignore = "uses the configured Experiential writing model"]
async fn paired_writer_never_promotes_ties_or_regressions() {
    use psyche_runtime::advice::{Comparison, Mode, Site};
    use std::{
        io::Write,
        process::{Command, Stdio},
    };

    fn write(action: psyche_behavior::advice::Action<'_>) -> u32 {
        let instruction = match action {
            Reply => r#"Answer directly. Return only JSON: {"answer":"<port name>"}"#,
            Clarify => r#"Do not answer yet. Return exactly this JSON: {"answer":"ASK"}"#,
            _ => panic!("unexpected action"),
        };
        let mut child = Command::new("python3")
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/evaluation/experiential.py"
            ))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let prompt = serde_json::json!({
            "system": instruction,
            "user": "The ferry leaves from Dover. Which port does it leave from?"
        });
        child
            .stdin
            .take()
            .unwrap()
            .write_all(prompt.to_string().as_bytes())
            .unwrap();
        let result = child.wait_with_output().unwrap();
        assert!(result.status.success());
        let result: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
        assert!(result["tokens"].as_u64().is_some_and(|n| n > 0));
        // The client forwards only answers it could decode as JSON.
        let answer: serde_json::Value =
            serde_json::from_str(result["content"].as_str().unwrap()).unwrap();
        let answer = answer["answer"].as_str().unwrap().trim();
        u32::from(answer.eq_ignore_ascii_case("Dover"))
    }

    let writer = ("deepseek-flash-latest", 2048);
    let site = Site::TurnAction;
    for index in [0, 1] {
        let mut input = turn();
        input.evidence = "The ferry leaves from Dover. Which port does it leave from?";
        let action = decide(input, index).await.action;
        let scores = std::thread::scope(|threads| {
            let rule = threads.spawn(|| write(Reply));
            let advised = threads.spawn(|| write(action));
            (rule.join().unwrap(), advised.join().unwrap())
        });
        let comparison = Comparison::paired(site, writer, writer, [scores]);
        println!(
            "{action:?} scores={scores:?} eligible={}",
            site.eligible(Some(&comparison))
        );
        assert_eq!(scores, (1, u32::from(index == 0)));
        assert!(!site.eligible(Some(&comparison)));
        assert_eq!(site.mode(), Mode::Recommendation);
    }
}
