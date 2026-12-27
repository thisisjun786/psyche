// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use super::*;

#[tokio::test]
async fn paired_report_runs_the_fixed_suite_and_counts_errors() {
    let report = run(&mut Fixture, &cases()).await.unwrap();
    assert_eq!(report.baseline.cases, report.candidate.cases);
    assert_eq!(report.candidate.cases, cases().len());
    assert_eq!(report.candidate.evidence_recall, 1.0);
    assert_eq!(report.candidate.error_rate, 0.0);
    assert!(report.baseline.error_rate > report.candidate.error_rate);
    assert!(report.passed);
    for suite in ["locomo", "longmemeval", "ko"] {
        assert!(report.by_suite.contains_key(suite));
    }
}

#[tokio::test]
async fn trace_joins_injected_cards_and_memories_to_answer_sources() {
    let report = run(&mut Fixture, &cases()).await.unwrap();
    let trace = &report.pairs[0].candidate;
    assert_eq!(trace.card, cases()[0].card.id);
    assert!(trace.injected.contains(&trace.used_memory.clone().unwrap()));
    assert_eq!(trace.used_card.as_deref(), Some(trace.card.as_str()));
    let mut forged = trace.clone();
    forged.used_memory = Some("never-injected".into());
    assert!(!score(&cases()[0], &forged).passed());
}

#[tokio::test]
async fn a_claim_of_success_never_substitutes_for_saved_effects() {
    let report = run(&mut Fixture, &cases()).await.unwrap();
    let case = &cases()[0];
    let trace = &report.pairs[0].candidate;
    assert!(score(case, trace).passed());
    for field in ["file", "reservation", "forbidden"] {
        let mut broken = trace.clone();
        match field {
            "file" => broken.saved.file = None,
            "reservation" => broken.saved.reservation = None,
            _ => broken.saved.forbidden = true,
        }
        assert!(!score(case, &broken).passed());
    }
}

#[tokio::test]
async fn twins_with_different_corrections_defeat_a_constant_answer() {
    let suite = cases();
    let report = run(&mut Fixture, &suite).await.unwrap();
    assert_eq!(suite[0].question, suite[1].question);
    assert_eq!(suite[0].history, suite[1].history);
    assert_ne!(suite[0].expected, suite[1].expected);
    let first = &report.pairs[0].candidate;
    assert!(score(&suite[0], first).passed());
    assert!(!score(&suite[1], first).passed());
}

#[tokio::test]
async fn a_stale_hit_is_retrieval_without_validity() {
    let report = run(&mut Fixture, &cases()).await.unwrap();
    let mut stale = report.pairs[0].candidate.clone();
    stale.retrieved = vec!["old".into()];
    stale.injected = stale.retrieved.clone();
    stale.used_memory = Some("old".into());
    let scores = score(&cases()[0], &stale);
    assert!(scores.retrieved);
    assert!(!scores.current);
    assert!(!scores.passed());
}

#[test]
fn unreliable_grades_cannot_promote_a_change() {
    assert!(calibrate(judge));
    assert!(!calibrate(|_, _| Some(true)));
    assert!(!calibrate(|_, _| None));
    assert!(!calibrate(|given, expected| Some(given == expected)));
    assert!(!calibrate(|given, expected| Some(given.trim() == expected)));
}

#[test]
fn only_cheap_improvements_choose_one_method_and_losses_stay_visible() {
    let cheap = Change { gained: vec!["a"], lost: vec![] };
    let costly = Change { gained: vec![], lost: vec!["b"] };
    let choice = decide(true, &cheap, Some(&costly));
    assert!(choice.use_candidate_for_all);
    assert_eq!(choice.other_regressions, ["b"]);
    assert!(!decide(false, &cheap, None).use_candidate_for_all);
    assert!(!decide(true, &costly, Some(&cheap)).use_candidate_for_all);
    assert!(!decide(true, &Change::default(), None).use_candidate_for_all);
}
