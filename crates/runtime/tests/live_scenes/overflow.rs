// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use std::io::Write;

// Survives the crash runner. Observe sends at the provider and writes
// after FileStore confirms them, independently of the reducer's state.
pub(super) fn record(dir: &Path, event: &str) {
    let mut file = fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(dir.join("overflow"))
        .unwrap();
    writeln!(file, "{event}").unwrap();
}

fn valid_order(events: &[&str]) -> bool {
    matches!(
        events,
        ["refused", "summary", "words", "end", "cut", "ordinary"]
            // At exit 8 the words survived but the stream did not.
            | ["refused", "summary", "words", "reopen", "summary", "end", "cut", "ordinary"]
    )
}

pub(super) fn terminal(cancel: &Cancel) -> &'static str {
    if cancel.is_cancelled() {
        "cancelled"
    } else {
        "end"
    }
}

fn accepted_only(accepted: &[u8], plain: &[u8], ends: &[usize]) -> bool {
    let [.., before, last] = ends else {
        return false;
    };
    if *before != accepted.len() || !plain.starts_with(accepted) {
        return false;
    }
    // Only the instruction may follow the byte-identical accepted messages.
    let Ok(prompt) = serde_json::from_slice::<serde_json::Value>(&plain[before + 1..*last]) else {
        return false;
    };
    prompt["role"] == "user"
        && prompt["content"]
            .as_array()
            .is_some_and(|blocks| blocks.len() == 1)
        && prompt["content"][0]["text"]
            == "Summarize the accepted history only. Keep the goal, prohibitions, decisions, identifiers, unresolved work and uncertain outcomes. Do not use tools."
}

fn delivered(text: &str) -> bool {
    text.matches(URGENT).count() == 1 && text.contains(ACCEPTED)
}

pub(super) fn sent(dir: &Path, wire: &Wire, summary: bool) {
    if summary {
        let front = fs::read(dir.join("front")).unwrap();
        assert!(accepted_only(&front, &wire.plain, &wire.ends));
        record(dir, "summary");
    } else {
        record(dir, "ordinary");
        assert!(delivered(std::str::from_utf8(&wire.bytes).unwrap()));
    }
}

fn correct_cut(cut: u64, ready: u64, summary: &str) -> bool {
    cut == ready && summary == ACCEPTED
}

pub(super) fn verify(dir: &Path, items: &[Item]) {
    let trace = fs::read_to_string(dir.join("overflow")).unwrap();
    assert!(valid_order(&trace.lines().collect::<Vec<_>>()), "{trace}");
    // A crash immediately after Ready can leave an unsent attempt.
    // The accepted request is the one that produced the tool call.
    let answer = items
        .iter()
        .position(|i| {
            matches!(
                &i.event, Entry::Answer { answer, .. } if answer.end == Some(Stop::Calls)
            )
        })
        .unwrap();
    let ready = items[..answer]
        .iter()
        .rev()
        .find(|i| matches!(i.event, Entry::Loop(psyche_loop::Event::Ready { .. })))
        .unwrap();
    let mut cuts = items.iter().filter_map(|i| match &i.event {
        Entry::Shortened(s) => Some(s),
        _ => None,
    });
    let cut = cuts.next().unwrap();
    assert!(correct_cut(cut.cut, ready.seq, &cut.summary));
    assert!(cuts.next().is_none());
}

#[test]
fn rejects_broken_overflow_sequences() {
    let good = ["refused", "summary", "words", "end", "cut", "ordinary"];
    assert!(valid_order(&good));
    let mut late = good;
    late.swap(2, 3);
    assert!(!valid_order(&late));
    for index in 1..=4 {
        let mut early = good.to_vec();
        early.insert(index, "ordinary");
        assert!(!valid_order(&early));
    }
    let mut cancelled = good;
    let token = Cancel::default();
    token.cancel();
    cancelled[3] = terminal(&token);
    assert!(!valid_order(&cancelled));
    assert!(!delivered(ACCEPTED));
    assert!(!delivered(&format!("{ACCEPTED} {URGENT} {URGENT}")));
    assert!(!delivered(URGENT));
    assert!(!correct_cut(4, 3, ACCEPTED));
    assert!(!correct_cut(3, 3, &format!("{ACCEPTED} {URGENT}")));
}

#[test]
fn rejects_unaccepted_summary_input() {
    let front = br#"{"role":"user","content":[{"text":"initial"}]}"#;
    let mut plain = front.to_vec();
    plain.extend_from_slice(br#",{"role":"user","content":[{"text":"Summarize the accepted history only. Keep the goal, prohibitions, decisions, identifiers, unresolved work and uncertain outcomes. Do not use tools."}]}"#);
    let ends = [front.len(), plain.len()];
    assert!(accepted_only(front, &plain, &ends));
    let mut changed = plain.clone();
    changed[1] = b' ';
    assert!(!accepted_only(front, &changed, &ends));
    let mut rejected = front.to_vec();
    rejected.extend_from_slice(br#",{"role":"assistant","content":[{"text":"probe_one"}]}"#);
    let extra = rejected.len();
    rejected.extend_from_slice(&plain[front.len()..]);
    assert!(!accepted_only(
        front,
        &rejected,
        &[front.len(), extra, rejected.len()]
    ));
    let injected = String::from_utf8(plain)
        .unwrap()
        .replace("tools.", &format!("tools. {URGENT}"));
    assert!(!accepted_only(
        front,
        injected.as_bytes(),
        &[front.len(), injected.len()]
    ));
}
