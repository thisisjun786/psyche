// SPDX-License-Identifier: AGPL-3.0-only
//! Korean names and words are found whatever particle follows them, in the
//! question or in the memory.
use super::*;

pub(super) async fn check(view: &dyn View, owner: &Owner) {
    view.clear(owner).await.unwrap();
    let texts = [
        "프시케를 서버에 올렸다.",
        "어제 프시케가 멈췄다.",
        "고양이는 창가에서 잔다.",
    ];
    let said = (1..)
        .zip(texts)
        .map(|(n, text)| (line(n, 10, text), vec![]))
        .collect();
    let about = |name: &str| Claim {
        relation: None,
        about: vec![name.into()],
        ..depot(&line(1, 10, texts[0]), "Rome", 1)
    };
    let batch = Batch {
        said,
        claims: vec![
            (1, about("프시케를"), vec![]),
            (2, about("프시케"), vec![]),
            (3, about("프시케의"), vec![]),
            (4, about("고양이"), vec![]),
        ],
        upto: Mark {
            record: 4,
            withdrawal: 0,
        },
        ..Batch::default()
    };
    view.apply(owner, &batch).await.unwrap();
    let scope = Scope::default();
    for question in ["프시케", "프시케는", "프시케의 서버"] {
        let hits = view.by_words(owner, question, scope, 9).await.unwrap();
        let mut lines: Vec<_> = hits
            .into_iter()
            .filter_map(|hit| match hit.item {
                Item::Said(line) => Some(line.id),
                Item::Claim(_) => None,
            })
            .collect();
        lines.sort();
        assert_eq!(lines, ["line-1", "line-2"], "{question}");
    }
    for (name, expected) in [
        ("프시케", &[1, 2, 3][..]),
        ("프시케에게", &[1, 2, 3]),
        ("고양이를", &[4]),
    ] {
        let names = [name.to_owned()];
        let hits = view.by_links(owner, &[], &names, scope, 9);
        let mut claims: Vec<_> = hits
            .await
            .unwrap()
            .into_iter()
            .filter_map(|hit| match hit.item {
                Item::Claim(seq) => Some(seq),
                Item::Said(_) => None,
            })
            .collect();
        claims.sort_unstable();
        assert_eq!(claims, expected, "{name}");
    }
    // A later line goes in without a new record, and is found the same way.
    let late = line(5, 50, "수민이가 프시케에서 나갔다.");
    assert!(
        view.supplement(owner, batch.upto, std::slice::from_ref(&late), &[])
            .await
            .unwrap()
    );
    let hits = view.by_words(owner, "수민이는", scope, 9).await.unwrap();
    let items: Vec<_> = hits.into_iter().map(|hit| hit.item).collect();
    assert_eq!(items, [Item::Said(late.source)]);
    view.clear(owner).await.unwrap();
}
