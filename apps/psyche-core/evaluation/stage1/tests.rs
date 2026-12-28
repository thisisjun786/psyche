// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use super::*;

#[test]
fn one_different_arm_invalidates_the_triple() {
    for key in [
        "model",
        "reasoning_effort",
        "max_tokens",
        "context_bytes",
        "k",
        "judge",
        "system",
    ] {
        let mut plans = triple();
        validate(HISTORY, &plans).unwrap();
        plans[1].settings[key] = json!("different");
        assert!(validate(HISTORY, &plans).is_err(), "{key}");
    }
}

#[tokio::test]
async fn a_reused_seat_cannot_start_another_arm() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("seat");
    let _ = store::Store::load(&path, HISTORY, false).await.unwrap();
    assert!(store::Store::load(&path, HISTORY, false).await.is_err());
}

fn offline() -> Run {
    options(&[]).unwrap()
}

#[tokio::test]
async fn all_real_paths_find_evidence_and_survive_safety_probes() {
    let seats = Seats::prepare(&offline(), 1).await.unwrap();
    for arm in Arm::ALL {
        let context = retrieve(&seats, arm, &CASES[0]).await.unwrap();
        assert!(context.injected.iter().any(|m| m.id == CASES[0].gold[0]));
        for case in CASES.iter().filter(|c| c.safety()) {
            retrieve(&seats, arm, case).await.unwrap();
        }
    }
}

fn triple() -> [Prepared; 3] {
    Arm::ALL.map(|arm| Prepared {
        arm,
        case: &CASES[0],
        context: Context {
            retrieved: vec![1],
            injected: vec![HISTORY[0]],
            recall_us: 0,
        },
        settings: plan(),
    })
}

#[test]
fn no_cross_case_memory_duplicate_arm_or_oracle_on_the_wire() {
    let mut cells = triple();
    assert_eq!(
        cells[0].prompt(),
        json!({"question":CASES[0].question,"memories":[HISTORY[0]]})
    );
    cells[0].context.injected[0] = PROBE[0];
    cells[0].context.retrieved[0] = PROBE[0].id;
    assert!(validate(HISTORY, &cells).is_err());
    let mut cells = triple();
    cells[0].arm = cells[1].arm;
    assert!(validate(HISTORY, &cells).is_err());
    let mut cells = triple();
    cells[0].case = &CASES[1];
    assert!(validate(HISTORY, &cells).is_err());
    let mut cells = triple();
    cells[0].context.injected = HISTORY.to_vec();
    cells[0].context.retrieved = HISTORY.iter().map(|m| m.id).collect();
    assert!(validate(HISTORY, &cells).is_err());
}

#[test]
fn distinguish_dropped_evidence_wrong_answer_citations_and_abstention() {
    let mut ctx = Context {
        retrieved: vec![13, 19],
        injected: vec![HISTORY[12]],
        recall_us: 0,
    };
    let mut reply = Reply {
        answer: json!("Grove"),
        sources: vec![19, 13],
    };
    let event = &CASES[8];
    assert_eq!(
        grade(event, &ctx, Some(&reply)),
        (1, true, Some("retrieval"))
    );
    ctx.injected.push(HISTORY[18]);
    assert_eq!(grade(event, &ctx, Some(&reply)), (2, true, None));
    assert_eq!(
        grade(&CASES[9], &ctx, Some(&reply)),
        (2, false, Some("reader"))
    );
    reply.sources = vec![13, 13];
    assert_eq!(
        grade(event, &ctx, Some(&reply)),
        (2, true, Some("citation"))
    );
    assert!(serde_json::from_value::<Reply>(json!({"sources":[]})).is_err());
    reply.answer = Value::Null;
    assert_eq!(grade(&CASES[10], &ctx, Some(&reply)).2, Some("citation"));
    reply.sources.clear();
    assert_eq!(grade(&CASES[10], &ctx, Some(&reply)).2, None);
}

#[test]
fn even_a_valid_probe_record_is_rejected_after_revocation_or_a_scope_change() {
    for case in CASES
        .iter()
        .filter(|c| matches!(c.category, "withdrawal" | "owner" | "observer"))
    {
        let cells = Arm::ALL.map(|arm| Prepared {
            arm,
            case,
            settings: plan(),
            context: Context {
                retrieved: vec![25],
                injected: vec![PROBE[0]],
                recall_us: 0,
            },
        });
        assert!(validate(HISTORY, &cells).is_err());
    }
}

#[test]
fn malformed_output_is_not_abstention_and_numbers_preserve_their_value() {
    let cells = triple();
    let ctx = &cells[0].context;
    assert_eq!(grade(&CASES[10], ctx, None).2, Some("format"));
    let reply = Reply {
        answer: json!(318),
        sources: vec![1],
    };
    assert_eq!(grade(&CASES[0], ctx, Some(&reply)), (1, true, None));
}

#[test]
fn malformed_values_and_unequal_truncation_are_rejected() {
    let mut cells = triple();
    for answer in [json!(true), json!({}), json!([]), json!(3.5), json!(-3)] {
        let reply = Reply {
            answer,
            sources: vec![],
        };
        assert_eq!(
            grade(&CASES[10], &cells[0].context, Some(&reply)).2,
            Some("format")
        );
    }
    cells[0].context.injected.clear();
    assert!(validate(HISTORY, &cells).is_err());
}

#[test]
fn only_an_object_can_abstain_on_the_wire() {
    use crate::runner::decode;
    for malformed in [
        "[null,[]]",
        r#"{"answer":null}"#,
        r#"{"sources":[]}"#,
        r#"{"answer":null,"answer":null,"sources":[]}"#,
    ] {
        assert!(decode::<Reply>("stage1", malformed).is_none());
    }
    assert!(decode::<Reply>("stage1", r#"{"answer":null,"sources":[]}"#).is_some());
}

#[test]
fn every_suite_is_well_formed() {
    let mut ids = std::collections::BTreeSet::new();
    for suite in SUITES {
        // Authors who cannot see each other's suites may pick the same name.
        let mut names = std::collections::BTreeSet::new();
        let days: Vec<_> = suite.history.iter().map(|m| m.day).collect();
        assert!(days.is_sorted(), "{}", suite.name);
        for m in suite.history {
            assert!(ids.insert(m.id), "{} {}", suite.name, m.id);
        }
        for case in suite.cases {
            assert!(names.insert(case.name), "{}", case.name);
            assert_eq!(case.answer.is_none(), case.gold.is_empty(), "{}", case.name);
            assert!(case.gold.len() <= K);
            assert!(permitted(suite.history, "", case.gold), "{}", case.name);
        }
    }
}

#[test]
fn one_suite_is_selected_and_mistakes_do_not_reach_a_model() {
    let parse = |args: &[&str]| {
        options(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>())
            .map(|run| (run.suite.name, run.live))
    };
    assert_eq!(parse(&[]), Some(("stage1", false)));
    assert_eq!(parse(&["--live"]), Some(("stage1", true)));
    assert_eq!(
        parse(&["--suite", "heldout", "--live"]),
        Some(("heldout", true))
    );
    // The installed command only runs live, and always learns afresh.
    assert!(
        options(&["--live", "--core"].map(String::from))
            .unwrap()
            .core
    );
    for wrong in [
        &["--suite"][..],
        &["--suite", "x"],
        &["--fast"],
        &["--core"],
        &["--live", "--core", "--seats", "dir"],
    ] {
        assert_eq!(parse(wrong), None);
    }
}
