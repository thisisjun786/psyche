// SPDX-License-Identifier: AGPL-3.0-only
use super::*;

#[tokio::test]
async fn withdrawal_rebuild_masks_before_excerpting_an_older_exchange() {
    let dir = tempfile::tempdir().unwrap();
    let model = automatic(reply);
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

    let path = dir.path().join(key().name);
    let original = std::fs::read(&path).unwrap();
    let mut new = parts(&dir, model.clone());
    new.seat = Some(seat);
    new.hidden.push("VQKPZ NRYHW".into());
    let resumed = Icarus::new(new)
        .open(key(), opening(), How::Resume, None)
        .await
        .unwrap();
    resumed.forget(note.from[0].clone()).await.unwrap();
    resumed.say("next", Delivery::Immediate).await.unwrap();
    through_end(&mut resumed.events()).await;
    resumed.close().await.unwrap();
    let after = std::fs::read(path).unwrap();
    // Withdrawal replaces old batches but retains their physical boundaries.
    let count = original.split_inclusive(|&b| b == b'\n').count();
    let appended = after
        .split_inclusive(|&b| b == b'\n')
        .skip(count)
        .flatten()
        .copied()
        .collect::<Vec<_>>();
    let sent = model.sent.lock().unwrap();
    let summary = common::input(&sent[1]);
    assert!(summary.contains(&prefix));
    assert!(!summary.contains("replace this"));
    for bytes in [summary.as_bytes(), &sent[1].bytes, &appended] {
        for fragment in b"VQKPZ NRYHW".windows(4) {
            assert!(!bytes.windows(4).any(|window| window == fragment));
        }
    }
}
