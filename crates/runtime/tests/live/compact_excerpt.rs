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

    let gate = Gate::new(Box::new(Deny));
    let session =
        psys_record::Session::open(key(), RunId(1), &gate, FileStore::open(path).unwrap())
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
    assert_eq!(common::input(&sent[3]), summary);
    let retry: serde_json::Value = serde_json::from_slice(&sent[3].bytes).unwrap();
    assert_eq!(retry["messages"][1]["role"], "assistant");
    assert_eq!(retry["messages"][1]["content"][0]["text"], "reply 1");
    assert_eq!(retry["messages"][2]["content"][0]["text"], "continue");
    // The accepted request ends before the answer. Only its user text
    // moves into the excerpt. The answer remains a separate message.
    let start = summary.find("User: ").expect("missing excerpt");
    summary[start..].to_owned()
}

#[tokio::test]
async fn a_registered_value_stays_in_the_excerpt() {
    assert_eq!(
        compact("before orchid tangerine after").await,
        "User: before orchid tangerine after"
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
