// SPDX-License-Identifier: AGPL-3.0-only
use super::*;

const HIDDEN: &str = "orchid tangerine";

async fn compact(earlier: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(key().name);
    let model = automatic(|turn| match turn {
        // The local excerpt is permitted only after the handoff also fails for length.
        2 | 3 => vec![Err(ModelError::TooLong)],
        _ => reply(turn),
    });
    let live = runtime(&dir, model.clone())
        .open(key(), opening(), How::Create, None)
        .await
        .unwrap();
    let mut events = live.events();
    live.say(earlier, Delivery::Immediate).await.unwrap();
    through_end(&mut events).await;
    live.close().await.unwrap();
    let old = std::fs::read(&path).unwrap();

    let mut parts = parts(&dir, model.clone());
    parts.hidden.push(HIDDEN.into());
    let live = Icarus::new(parts)
        .open(key(), opening(), How::Resume, None)
        .await
        .unwrap();
    let mut events = live.events();
    live.say("continue", Delivery::Immediate).await.unwrap();
    let seen = through_end(&mut events).await;
    live.close().await.unwrap();
    assert!(seen.iter().any(|event| matches!(
        &event.kind, EventKind::Used(r) if r.reset == Some(Reset::Shortened)
    )));

    let journal = std::fs::read(&path).unwrap();
    let appended = journal.strip_prefix(old.as_slice()).unwrap();
    let gate = Gate::new(Box::new(Deny));
    let session =
        psyche_record::Session::open(key(), RunId(1), &gate, FileStore::open(path).unwrap())
            .await
            .unwrap();
    let items = session.items().unwrap();
    let summary = items
        .iter()
        .find_map(|item| match &item.event {
            Entry::Shortened(s) => Some(s.summary.clone()),
            _ => None,
        })
        .unwrap();
    let sent = model.sent.lock().unwrap();
    assert_eq!(sent.len(), 4);
    assert_eq!(common::input(&sent[0]), earlier);
    // Only the original request predates the new hidden value. Both
    // overflow attempts must protect history before the excerpt is built.
    for request in &sent[1..=2] {
        for fragment in HIDDEN.as_bytes().windows(4) {
            assert!(!request.bytes.windows(4).any(|part| part == fragment));
        }
    }
    assert_eq!(common::input(&sent[3]), summary);
    let retry: serde_json::Value = serde_json::from_slice(&sent[3].bytes).unwrap();
    assert_eq!(retry["messages"][1]["role"], "assistant");
    assert_eq!(retry["messages"][1]["content"][0]["text"], "reply 1");
    assert_eq!(retry["messages"][2]["content"][0]["text"], "continue");
    for bytes in [summary.as_bytes(), &sent[3].bytes[..], appended] {
        for fragment in HIDDEN.as_bytes().windows(4) {
            assert!(!bytes.windows(4).any(|part| part == fragment));
        }
    }
    // The accepted request ends before the answer. Only its user text
    // moves into the excerpt. The answer remains a separate message.
    let start = summary.find("User: ").expect("missing masked excerpt");
    summary[start..].to_owned()
}

async fn check_cut(value: &str) {
    let prefix = "abc ".repeat(59);
    assert!(prefix.len() + value.len() > 256);
    let summary = compact(&format!("{prefix}{value} after")).await;
    assert!(summary.starts_with(&format!("User: {prefix}«redacted-secret»")));
}

#[tokio::test]
async fn masks_old_values_before_the_excerpt_cut() {
    check_cut("orchid \t  \t tangerine").await;
}

#[tokio::test]
async fn masks_escaped_values_before_the_excerpt_cut() {
    check_cut(r"orchid\u0020tangerine").await;
}

#[tokio::test]
async fn exact_match_preserves_both_neighbors() {
    assert_eq!(
        compact("before orchid tangerine after").await,
        "User: before «redacted-secret» after"
    );
}

#[tokio::test]
async fn plain_excerpt_preserves_layout_and_utf8_boundary() {
    let plain = "a\t b\n".repeat(51);
    assert_eq!(
        compact(&format!("{plain}🪴 more")).await,
        format!("User: {plain}")
    );
}
