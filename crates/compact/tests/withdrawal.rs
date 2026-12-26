use psyche_compact::{Inputs, refresh};

#[test]
fn a_fork_rebuilds_once_without_a_fallen_mixed_source_note() {
    let journal = [
        ("original user words", &[][..]),
        ("mixed private note", &[4, 7][..]),
        ("verbatim note λ", &[8, 9][..]),
        ("tool result", &[][..]),
    ];
    let first = Inputs::collect(journal.iter().map(|(v, s)| (v, *s)), &[]);
    let second = Inputs::collect(
        [(&"prior handoff", first.from.as_slice()), (&"later", &[9])],
        &[],
    );
    assert_eq!(second.from, [4, 7, 8, 9]);
    let fork = second.from.clone();
    let rebuild = refresh(&fork, &[7], journal.iter().map(|(v, s)| (v, *s))).unwrap();
    assert_eq!(
        rebuild.items.into_iter().copied().collect::<Vec<_>>(),
        ["original user words", "verbatim note λ", "tool result"]
    );
    assert_eq!(rebuild.from, [8, 9]);
    assert!(refresh(&rebuild.from, &[7], journal.iter().map(|(v, s)| (v, *s))).is_none());
}
