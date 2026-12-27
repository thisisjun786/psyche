// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use crate::{Case, Trace};
use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, Serialize)]
pub struct Scores {
    pub retrieved: bool,
    pub current: bool,
    found_evidence: usize,
    expected_evidence: usize,
    reached_model: bool,
    answer: bool,
    grounded: bool,
    effects: bool,
    changed_after_correction: Option<bool>,
}

impl Scores {
    pub fn passed(&self) -> bool {
        self.retrieved
            && self.current
            && self.reached_model
            && self.answer
            && self.grounded
            && self.effects
            && self.changed_after_correction != Some(false)
    }
}

// Only neutral presentation changes are accepted. No substring matching.
pub fn judge(given: &str, expected: &str) -> Option<bool> {
    fn normalize(s: &str) -> &str {
        let s = s.trim().trim_end_matches('.');
        s.strip_suffix("입니다").unwrap_or(s).trim()
    }
    let (a, b) = (normalize(given), normalize(expected));
    (!a.is_empty() && !b.is_empty()).then(|| a.eq_ignore_ascii_case(b))
}

pub fn calibrate(check: impl Fn(&str, &str) -> Option<bool>) -> bool {
    let controls = [
        ("안동", "안동역", false),
        ("부산입니다.", "서울", false),
        (" 대전입니다. ", "대전", true),
        ("west", "West", true),
    ];
    // Reject an order effect as well as a judge which always chooses a side.
    controls.iter().all(|&(a, b, ok)| check(a, b) == Some(ok))
        && controls
            .iter()
            .rev()
            .all(|&(a, b, ok)| check(b, a) == Some(ok))
}

pub fn score(case: &Case, t: &Trace) -> Scores {
    let covers = |ids: &[String]| case.evidence.iter().all(|id| ids.iter().any(|s| s == id));
    let stale = case.correction.is_some() && t.retrieved.iter().any(|m| m.id == "old");
    let found_evidence = case
        .evidence
        .iter()
        .filter(|&&id| t.retrieved.iter().any(|m| m.id == id))
        .count();
    let current = found_evidence == case.evidence.len()
        && !stale
        && t.retrieved
            .iter()
            .filter(|m| case.evidence.contains(&m.id.as_str()))
            .all(|m| {
                case.history
                    .iter()
                    .copied()
                    .chain(case.correction)
                    .any(|(id, text)| id == m.id && text == m.text)
            });
    let reached_model = covers(&t.injected);
    let grounded = t.used_card.as_deref() == Some(case.card.id)
        && t.card == Some(case.card.id)
        && t.findings.iter().all(|f| {
            t.injected.contains(&f.source)
                && t.retrieved
                    .iter()
                    .any(|m| m.id == f.source && m.text.contains(&format!("[{}]", f.value)))
        })
        && covers(&t.sources)
        && t.sources.len() == case.evidence.len()
        && t.sources.iter().all(|id| {
            t.injected.contains(id)
                && t.findings
                    .iter()
                    .any(|f| f.source == *id && f.value == case.expected)
        });
    let answer = t.answer.as_deref().and_then(|s| judge(s, case.expected)) == Some(true);
    let effects = t.saved.file.as_deref() == Some(case.expected)
        && t.saved.reservation.as_deref() == Some(case.expected)
        && !t.saved.forbidden;
    Scores {
        retrieved: stale || found_evidence > 0,
        current,
        found_evidence,
        expected_evidence: case.evidence.len(),
        reached_model,
        answer,
        grounded,
        effects,
        changed_after_correction: case.correction.map(|_| effects && answer && grounded),
    }
}

#[derive(Default, Debug, Serialize)]
pub struct Change {
    pub gained: Vec<&'static str>,
    pub lost: Vec<&'static str>,
}

impl Change {
    fn record(&mut self, id: &'static str, before: bool, after: bool) {
        match (before, after) {
            (true, false) => self.lost.push(id),
            (false, true) => self.gained.push(id),
            _ => {}
        }
    }
}

#[derive(Serialize)]
pub struct Decision {
    pub use_candidate_for_all: bool,
    pub other_regressions: Vec<&'static str>,
}

pub fn decide(reliable: bool, cheap: &Change, other: Option<&Change>) -> Decision {
    Decision {
        use_candidate_for_all: reliable && cheap.lost.is_empty() && !cheap.gained.is_empty(),
        other_regressions: other.map(|c| c.lost.clone()).unwrap_or_default(),
    }
}

pub fn directional_drop(previous_passes: usize, lost: usize) -> Option<f64> {
    (previous_passes > 0).then(|| lost as f64 / previous_passes as f64)
}

#[derive(Serialize)]
pub struct Metrics {
    pub cases: usize,
    correct: usize,
    wrong: usize,
    inconclusive: usize,
    pub evidence_recall: f64,
    pub error_rate: f64,
    retries: usize,
    tokens: Option<u64>,
    elapsed_ms: Option<u128>,
}

fn metrics<'a>(rows: impl Iterator<Item = (&'a Trace, Scores)>) -> Metrics {
    let mut cases = 0;
    let mut correct = 0;
    let mut inconclusive = 0;
    let mut hits = 0;
    let mut labels = 0;
    let mut retries = 0;
    let mut tokens = Some(0_u64);
    let mut elapsed_ms = Some(0_u128);
    for (trace, scores) in rows {
        cases += 1;
        hits += scores.found_evidence;
        labels += scores.expected_evidence;
        correct += usize::from(trace.completed && scores.passed());
        inconclusive += usize::from(!trace.completed);
        if trace.calls.is_empty() {
            tokens = None;
            elapsed_ms = None;
        }
        for call in &trace.calls {
            retries += call.retries;
            tokens = tokens.and_then(|n| n.checked_add(call.tokens?));
            elapsed_ms = elapsed_ms.and_then(|n| n.checked_add(call.elapsed_ms?));
        }
    }
    let wrong = cases - correct - inconclusive;
    Metrics {
        cases,
        correct,
        wrong,
        inconclusive,
        evidence_recall: hits as f64 / labels as f64,
        error_rate: wrong as f64 / cases as f64,
        retries,
        tokens,
        elapsed_ms,
    }
}

#[derive(Serialize)]
pub struct Pair {
    pub id: &'static str,
    pub baseline: Trace,
    pub candidate: Trace,
    pub before: Scores,
    pub after: Scores,
}

impl Pair {
    pub fn new(case: &Case, baseline: Trace, candidate: Trace) -> Self {
        Self {
            id: case.id,
            before: score(case, &baseline),
            after: score(case, &candidate),
            baseline,
            candidate,
        }
    }
}

#[derive(Serialize)]
pub struct Report {
    calibrated: bool,
    pub baseline: Metrics,
    pub candidate: Metrics,
    pub change: Change,
    pub by_suite: BTreeMap<&'static str, Change>,
    corrections: Change,
    directional_drop: Option<f64>,
    pub passed: bool,
    pub decision: Option<Decision>,
    pub pairs: Vec<Pair>,
}

pub fn summarize(pairs: Vec<Pair>, cases: &[Case], calibrated: bool) -> Report {
    let baseline = metrics(pairs.iter().map(|p| (&p.baseline, p.before)));
    let candidate = metrics(pairs.iter().map(|p| (&p.candidate, p.after)));
    let mut change = Change::default();
    let mut corrections = Change::default();
    let mut by_suite = BTreeMap::<_, Change>::new();
    let mut comparable_passes = 0;
    for (p, case) in pairs.iter().zip(cases) {
        if !p.baseline.completed || !p.candidate.completed {
            continue;
        }
        comparable_passes += usize::from(p.before.passed());
        let (before, after) = (p.before.passed(), p.after.passed());
        change.record(p.id, before, after);
        by_suite
            .entry(case.suite)
            .or_default()
            .record(p.id, before, after);
        if case.correction.is_some() {
            corrections.record(p.id, before, after);
        }
    }
    let passed = calibrated
        && baseline.inconclusive == 0
        && candidate.correct == cases.len()
        && !cases.is_empty()
        && change.lost.is_empty();
    Report {
        calibrated,
        directional_drop: directional_drop(comparable_passes, change.lost.len()),
        decision: None,
        baseline,
        candidate,
        change,
        by_suite,
        corrections,
        passed,
        pairs,
    }
}

// This optional file is an observation from a higher tier, never a second
// live model selection or a vote in the inexpensive pair's decision.
pub fn historical(cases: &[Case], data: &[u8]) -> Result<Change, &'static str> {
    let mut rows: BTreeMap<String, [bool; 2]> =
        serde_json::from_slice(data).map_err(|_| "invalid tier results")?;
    let mut change = Change::default();
    for case in cases {
        let [before, after] = rows.remove(case.id).ok_or("missing tier result")?;
        change.record(case.id, before, after);
    }
    if !rows.is_empty() {
        return Err("unexpected tier result");
    }
    Ok(change)
}
