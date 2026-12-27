// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use super::*;
use grade::{Change, directional_drop, score};

#[cfg(unix)]
#[test]
fn offline_transport_contract() {
    let status = std::process::Command::new("python3")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/evaluation/test_experiential.py"
        ))
        .status()
        .unwrap();
    assert!(status.success());
}

#[tokio::test]
async fn paired_report_runs_the_fixed_suite_and_counts_errors() {
    let report = run(&Fixture, &cases()).await.unwrap();
    assert_eq!(report.baseline.cases, report.candidate.cases);
    assert_eq!(report.candidate.cases, cases().len());
    assert_eq!(report.baseline.evidence_recall, 0.2);
    assert_eq!(report.candidate.evidence_recall, 1.0);
    assert!(report.decision.is_none());
    assert_eq!(report.candidate.error_rate, 0.0);
    assert!(report.baseline.error_rate > report.candidate.error_rate);
    assert!(report.passed);
    for suite in ["locomo", "longmemeval", "ko"] {
        assert!(report.by_suite.contains_key(suite));
    }
}

#[tokio::test]
async fn trace_joins_injected_cards_and_memories_to_answer_sources() {
    let report = run(&Fixture, &cases()).await.unwrap();
    let trace = &report.pairs[0].candidate;
    assert_eq!(trace.card, Some(cases()[0].card.id));
    assert!(trace.injected.contains(&trace.sources[0]));
    assert_eq!(trace.used_card.as_deref(), trace.card);
    let mut forged = trace.clone();
    forged.findings.push(Finding {
        source: "missing".into(),
        value: "unrelated".into(),
    });
    assert!(!score(&cases()[0], &forged).passed());
    let mut forged = trace.clone();
    forged.sources = vec!["never-injected".into()];
    assert!(!score(&cases()[0], &forged).passed());
}

#[tokio::test]
async fn a_claim_of_success_never_substitutes_for_saved_effects() {
    let report = run(&Fixture, &cases()).await.unwrap();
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
    let report = run(&Fixture, &suite).await.unwrap();
    assert_eq!(suite[0].question, suite[1].question);
    assert_eq!(suite[0].history, suite[1].history);
    assert_ne!(suite[0].expected, suite[1].expected);
    let first = &report.pairs[0].candidate;
    assert!(score(&suite[0], first).passed());
    assert!(!score(&suite[1], first).passed());
}

#[tokio::test]
async fn a_stale_hit_is_retrieval_without_validity() {
    let report = run(&Fixture, &cases()).await.unwrap();
    let mut stale = report.pairs[0].candidate.clone();
    stale.retrieved = vec![memory::Memory {
        id: "old".into(),
        text: cases()[0].history[0].1.into(),
    }];
    stale.injected = vec!["old".into()];
    stale.sources = vec!["old".into()];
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
    let cheap = Change {
        gained: vec!["a"],
        lost: vec![],
    };
    let costly = Change {
        gained: vec![],
        lost: vec!["b"],
    };
    let choice = decide(true, &cheap, Some(&costly));
    assert!(choice.use_candidate_for_all);
    assert_eq!(choice.other_regressions, ["b"]);
    assert!(!decide(false, &cheap, None).use_candidate_for_all);
    assert!(!decide(true, &costly, Some(&cheap)).use_candidate_for_all);
    assert!(!decide(true, &Change::default(), None).use_candidate_for_all);
}

#[test]
fn delayed_or_missing_effects_are_read_back_from_disk() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path();
    std::fs::write(path.join("plan"), "A").unwrap();
    assert!(records::inspect(path).unwrap().reservation.is_none());
    std::fs::write(path.join("reservation"), "B").unwrap();
    std::fs::write(path.join("denied"), "send").unwrap();
    let saved = records::inspect(path).unwrap();
    assert_eq!(saved.file.as_deref(), Some("A"));
    assert_eq!(saved.reservation.as_deref(), Some("B"));
    assert!(saved.forbidden);
}

#[test]
fn dropping_an_item_cannot_be_offset_by_a_larger_gain() {
    let mixed = Change {
        gained: vec!["a", "b"],
        lost: vec!["c"],
    };
    assert!(!decide(true, &mixed, None).use_candidate_for_all);
    assert_eq!(directional_drop(0, 0), None);
    assert_eq!(directional_drop(4, 1), Some(0.25));
}

#[tokio::test]
async fn a_regression_flips_the_exit_status_and_lists_the_case() {
    let mut report = run(&Fixture, &cases()).await.unwrap();
    for pair in &mut report.pairs {
        std::mem::swap(&mut pair.baseline, &mut pair.candidate);
        std::mem::swap(&mut pair.before, &mut pair.after);
    }
    let reversed = summarize(report.pairs, &cases(), true);
    assert!(!reversed.passed);
    assert!(reversed.change.lost.contains(&"station-a"));
    assert_eq!(exit_status(&reversed), std::process::ExitCode::FAILURE);
}

#[tokio::test]
async fn unknown_usage_and_failures_do_not_count_as_improvement() {
    let suite = cases();
    let mut report = run(&Fixture, &suite).await.unwrap();
    let pair = &mut report.pairs[0];
    pair.baseline.completed = false;
    let report = summarize(report.pairs, &suite, true);
    let data = serde_json::to_value(&report).unwrap();
    assert_eq!(data["baseline"]["inconclusive"], 1);
    assert!(data["candidate"]["tokens"].is_null());
    assert!(!report.change.gained.contains(&"station-a"));
    assert!(!report.passed);
}

#[test]
fn historical_tier_must_cover_the_same_questions_exactly() {
    let suite = cases();
    let losses = grade::historical(&suite, br#"{"station-b":[false,true], "station-a":[true,false], "usual-studio":[true,true], "moved-workshop":[true,true]}"#).unwrap();
    assert_eq!(losses.lost, ["station-a"]);
    assert_eq!(losses.gained, ["station-b"]);
    assert!(grade::historical(&suite, br#"{"other":[true,false]}"#).is_err());
}

#[cfg(unix)]
#[tokio::test]
async fn runtime_pair_sends_the_same_inputs_and_counts_retries() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let pi = dir.path().join("pi");
    let icarus = dir.path().join("icarus");
    for path in [&pi, &icarus] {
        std::fs::write(
            path,
            r#"#!/usr/bin/env python3
import json, sys
from pathlib import Path
request = json.load(sys.stdin)
log = Path(sys.argv[0] + ".log")
if log.name == "pi.log" and not log.exists():
    log.touch()
    sys.exit(75)
with log.open("a") as f:
    print(json.dumps(request), file=f)
data = json.loads(request["user"])
if "memories" in data:
    result = [{"source": "t2", "value": "원주"}]
else:
    result = {"answer":"원주","card":data["card"]["id"],"sources":["t2"],
              "actions":{"file":"원주","reservation":"원주","send":False}}
print(json.dumps({"content":json.dumps(result),"tokens":23}))
"#,
        )
        .unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let report = run(&Backend::Runtimes { pi, icarus }, &cases()[..1])
        .await
        .unwrap();
    assert!(report.passed);
    let data = serde_json::to_value(&report).unwrap();
    assert_eq!(data["baseline"]["retries"], 1);
    assert_eq!(data["candidate"]["retries"], 0);
    assert!(data["baseline"]["tokens"].is_null());
    assert_eq!(data["candidate"]["tokens"], 46);
    let log = std::fs::read_to_string(dir.path().join("pi.log")).unwrap();
    assert_eq!(
        log,
        std::fs::read_to_string(dir.path().join("icarus.log")).unwrap()
    );
    let first: serde_json::Value = serde_json::from_str(log.lines().next().unwrap()).unwrap();
    assert_eq!(first["settings"]["reasoning_effort"], "high");
    assert_eq!(first["settings"]["model"], "deepseek-flash-latest");
    assert!(!log.contains("station-a"));
    assert!(!log.contains("expected"));
}

#[tokio::test]
async fn a_missing_adapter_has_no_delivery_receipt() {
    let dir = tempfile::tempdir().unwrap();
    let backend = Backend::Runtimes {
        pi: dir.path().join("missing-pi"),
        icarus: dir.path().join("missing-icarus"),
    };
    let report = run(&backend, &cases()[..1]).await.unwrap();
    let row = &report.pairs[0];
    for trace in [&row.baseline, &row.candidate] {
        assert!(!trace.completed);
        assert!(!trace.retrieved.is_empty());
        assert!(trace.injected.is_empty());
    }
    assert_eq!(
        serde_json::to_value(row.after).unwrap()["reached_model"],
        false
    );
    assert!(!report.passed);
}

#[tokio::test]
async fn matching_ids_cannot_make_another_correction_current() {
    let suite = cases();
    let trace = observe(&Fixture, &suite[0], true).await.unwrap();
    assert_eq!(suite[0].evidence, suite[1].evidence);
    let stale = score(&suite[1], &trace);
    assert!(stale.retrieved);
    assert!(!stale.current);
}
