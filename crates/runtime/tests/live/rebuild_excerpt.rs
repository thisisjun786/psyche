// SPDX-License-Identifier: AGPL-3.0-only
use super::*;

#[tokio::test]
async fn withdrawal_uses_an_excerpt_only_if_the_summary_fails() {
    let sent = rebuild(|turn| match turn {
        2 => vec![Err(ModelError::Later { after_ms: None })],
        _ => reply(turn),
    })
    .await;
    assert_eq!(sent.len(), 3);
    assert!(common::input(&sent[1]).contains("NRYHW"));
    let summary = common::input(&sent[2]);
    assert!(summary.contains(&"x".repeat(248)));
    assert!(!summary.contains("replace this"));
    assert!(!summary.contains("NRYHW"));
}

#[tokio::test]
async fn withdrawal_folds_smaller_pieces_after_a_length_refusal() {
    let sent = rebuild(|turn| match turn {
        2 => vec![Err(ModelError::TooLong)],
        _ => reply(turn),
    })
    .await;
    assert_eq!(sent.len(), 5);
    let body = |index: usize| std::str::from_utf8(&sent[index].bytes).unwrap();
    assert!(body(2).contains("NRYHW"));
    assert!(!body(2).contains("reply 1"));
    assert!(!body(3).contains("NRYHW"));
    assert!(body(3).contains("reply 3") && body(3).contains("reply 1"));
    assert_eq!(common::input(&sent[4]), "reply 4");
    for wire in &sent[1..] {
        let text = std::str::from_utf8(&wire.bytes).unwrap();
        assert!(!text.contains("replace this"));
        assert!(!text.contains("Orchids"));
    }
}

async fn rebuild(responses: Responses) -> Vec<Wire> {
    let dir = tempfile::tempdir().unwrap();
    let model = automatic(responses);
    let seat = Arc::new(FileSeat::open(dir.path().join("seat.json")).unwrap());
    let note = committed_note(&seat).await;
    let mut old = parts(&dir, model.clone());
    old.seat = Some(seat.clone());
    let live = Icarus::new(old)
        .open(key(), opening(), How::Create, None)
        .await
        .unwrap();
    live.add_note("garden".into(), note.clone()).await.unwrap();
    let prefix = "x".repeat(248);
    live.say(format!("{prefix}VQKPZ\t  NRYHW"), Delivery::Immediate)
        .await
        .unwrap();
    through_end(&mut live.events()).await;
    live.shorten("replace this".into()).await.unwrap();
    live.close().await.unwrap();

    let mut new = parts(&dir, model.clone());
    new.seat = Some(seat);
    let resumed = Icarus::new(new)
        .open(key(), opening(), How::Resume, None)
        .await
        .unwrap();
    resumed.forget(note.from[0].clone()).await.unwrap();
    resumed.say("next", Delivery::Immediate).await.unwrap();
    through_end(&mut resumed.events()).await;
    resumed.close().await.unwrap();
    model.sent.lock().unwrap().clone()
}
