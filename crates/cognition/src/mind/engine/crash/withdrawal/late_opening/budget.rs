// SPDX-License-Identifier: MIT
use super::*;

fn delayed(dir: &Scratch, engine: &Engine, read: fn(&Seat) -> Result<(), Unsure>) -> Engine {
    block(engine.follow(&owner(), &Cancel::default())).unwrap();
    let mut seat = Seat::open(&dir.0);
    seat.before_full_read = Some(read);
    let mut clone = engine.clone();
    clone.seat = Arc::new(seat);
    clone
}

fn slow(_: &Seat) -> Result<(), Unsure> {
    clock::advance(Duration::from_millis(Heard::LIMIT_MS / 2 + 1));
    Ok(())
}

#[test]
fn slow_reads_leave_each_recall_intact_then_fast_reads_deliver_once() {
    let _clock = clock::freeze();
    let (dir, _, engine) = standing();
    late(&engine);
    let slow = delayed(&dir, &engine, slow);
    for words in ["cats", "Oslo", "cats"] {
        // Recreate a compacted request with no retained ranges each turn.
        engine.restore(&owner(), "new", &[]);
        engine.restore(&owner(), "ordinary", &[]);
        let ordinary = listen(&engine, "ordinary", words);
        assert!(ordinary[0].text.contains(words));
        assert_eq!(listen(&slow, "new", words), ordinary);
    }
    engine.restore(&owner(), "new", &[]);
    let recovered = listen(&engine, "new", "cats");
    assert_eq!(recovered.len(), 2);
    assert!(recovered[0].text.contains(REQUEST));
    assert!(recovered[1].text.contains("cats"));
    engine.restore(&owner(), "new", &[]);
    assert!(listen(&engine, "new", QUESTION).is_empty());
}

#[test]
fn withdrawal_while_over_budget_does_not_leak_into_recall() {
    let _clock = clock::freeze();
    let (dir, _, engine) = standing();
    late(&engine);
    let interrupted = delayed(&dir, &engine, |seat| {
        seat.withdraw("pets");
        slow(seat)
    });
    let notes = listen(&interrupted, "new", "Oslo cats");
    assert_eq!(notes.len(), 1);
    assert!(notes[0].text.contains("Oslo"));
    assert!(!notes[0].text.contains("cats"));
    assert!(notes[0].from.iter().all(|s| s.id != "pets"));
    assert!(listen(&engine, "new", QUESTION)[0].text.contains(REQUEST));
}

#[test]
fn a_failed_full_read_preserves_ordinary_recall_and_the_request() {
    let _clock = clock::freeze();
    let (dir, _, engine) = standing();
    late(&engine);
    let failed = delayed(&dir, &engine, |_| Err(Unsure("read interrupted".into())));
    let ordinary = listen(&engine, "ordinary", "cats");
    assert!(ordinary[0].text.contains("cats"));
    assert_eq!(listen(&failed, "new", "cats"), ordinary);
    assert!(listen(&engine, "new", QUESTION)[0].text.contains(REQUEST));
}
