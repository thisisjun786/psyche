// SPDX-License-Identifier: AGPL-3.0-only
//! Taking one talk at a time must not read every later talk again.
use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Counted(Talks, AtomicUsize);

impl Past for Counted {
    fn ended<'a>(
        &'a self,
        owner: &'a Owner,
    ) -> BoxFuture<'a, Result<Vec<(SourceRef, At)>, Unsure>> {
        self.0.ended(owner)
    }

    fn stretch<'a>(
        &'a self,
        owner: &'a Owner,
        source: &'a SourceRef,
    ) -> BoxFuture<'a, Result<Option<Stretch>, Unsure>> {
        self.1.fetch_add(1, Ordering::Relaxed);
        self.0.stretch(owner, source)
    }
}

/// Extracts every talk one at a time and counts the talks read for it. The
/// oldest `lost` of them are withdrawn first.
fn reads(count: u64, lost: u64) -> usize {
    let dir = Scratch::new();
    let seat = Arc::new(Seat::open(&dir.0));
    block(seat.start(NAME)).unwrap();
    let source = |id: String| SourceRef { id, revision: 1 };
    let talks = (1..=count)
        .map(|n| Stretch {
            source: source(format!("talk{n}")),
            session: format!("session{n}"),
            lines: vec![Line {
                of: None,
                utc_offset_min: None,
                source: source(format!("line{n}")),
                at: At(n),
                what: What::Said {
                    by: By::Person,
                    text: format!("Nia collected {n} kg"),
                },
            }],
        })
        .collect();
    for n in 1..=lost {
        seat.withdraw(&format!("line{n}")).unwrap();
    }
    let past = Arc::new(Counted(Talks(talks), AtomicUsize::new(0)));
    let engine = Engine::new(
        seat.clone(),
        past.clone(),
        Arc::new(MemoryView::default()),
        "fixture".into(),
    );
    // Indexing reads each talk once and is not what this measures.
    block(engine.follow(&owner(), &psys_outlets::Cancel::default())).unwrap();
    past.1.store(0, Ordering::Relaxed);
    for n in lost + 1..=count {
        let mut wave = forms(&engine, 1);
        let (step, run) = wave.pop().unwrap();
        assert!(wave.is_empty());
        assert!(run.input.contains(&format!("Nia collected {n} kg")));
        let held = lease(&seat, step, NOW);
        let rows = read(&engine, &held, &run);
        write(&seat, held, rows);
    }
    assert!(forms(&engine, 1).is_empty());
    past.1.load(Ordering::Relaxed)
}

#[test]
fn extracting_one_at_a_time_reads_each_talk_a_fixed_number_of_times() {
    for count in [20, 40, 80] {
        let read = reads(count, 0);
        assert!(read <= 3 * count as usize, "{count} talks: {read} reads");
    }
}

#[test]
fn withdrawn_talks_are_not_read_again_for_every_later_one() {
    let read = reads(80, 40);
    assert!(read <= 3 * 80, "{read} reads");
}
