// SPDX-License-Identifier: AGPL-3.0-only
use futures_lite::future::block_on;
use psys_embed::{DEFAULT_EMBED, DEFAULT_JUDGE, Error, LocalEmbed, LocalJudge, fetch};
use psys_outlets::{Cancel, Embed, Rerank, Use};
use std::path::PathBuf;

#[test]
fn opening_is_read_only_and_rejects_wrong_roles() {
    let root = tempfile::tempdir().unwrap();
    let cache = root.path().join("missing");
    assert!(matches!(fetch(&cache, "../file"), Err(Error::Model)));
    assert!(matches!(
        LocalEmbed::open(&cache, DEFAULT_JUDGE),
        Err(Error::Model)
    ));
    assert!(matches!(
        LocalJudge::open(&cache, DEFAULT_EMBED),
        Err(Error::Model)
    ));
    assert!(matches!(
        LocalEmbed::open(&cache, DEFAULT_EMBED),
        Err(Error::Io(_))
    ));
    assert!(!cache.exists());
}

#[test]
#[ignore = "requires explicitly fetched defaults in PSYCHE_EMBED_CACHE"]
fn defaults_preserve_order_and_respect_cancellation() {
    let cache = PathBuf::from(std::env::var_os("PSYCHE_EMBED_CACHE").unwrap());
    let embed = LocalEmbed::open(&cache, DEFAULT_EMBED).unwrap();
    let judge = LocalJudge::open(&cache, DEFAULT_JUDGE).unwrap();
    let cancel = Cancel::default();
    let texts = ["The forest is green.".into(), "Paris is in France.".into()];
    let question = "Where is Paris?";
    let rows = block_on(embed.embed(&texts, Use::Stored, &cancel)).unwrap();
    let single = block_on(embed.embed(&texts[1..], Use::Stored, &cancel)).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1].len(), 384);
    assert_ne!(rows[0], rows[1]);
    assert_eq!(rows[1], single[0]);
    let ranking = block_on(judge.rerank(question, &texts, None, &cancel)).unwrap();
    assert_eq!(ranking.len(), 2);
    assert_eq!((ranking[0].index, ranking[1].index), (1, 0));
    assert!(ranking[0].score > ranking[1].score);
    assert!(
        block_on(judge.rerank(question, &[], None, &cancel))
            .unwrap()
            .is_empty()
    );
    cancel.cancel();
    assert!(block_on(embed.embed(&texts, Use::Asked, &cancel)).is_err());
    assert!(block_on(judge.rerank(question, &texts, None, &cancel)).is_err());
}

#[test]
#[ignore = "requires explicitly fetched defaults in PSYCHE_EMBED_CACHE"]
fn defaults_serve_korean_and_english() {
    let cache = PathBuf::from(std::env::var_os("PSYCHE_EMBED_CACHE").unwrap());
    let embed = LocalEmbed::open(&cache, DEFAULT_EMBED).unwrap();
    let judge = LocalJudge::open(&cache, DEFAULT_JUDGE).unwrap();
    let cancel = Cancel::default();
    let stored = [
        "우리 집 고양이 이름은 보리다.",
        "지난주에 부산에서 회를 먹었다.",
        "프로젝트 마감은 다음 주 금요일이다.",
        "자전거 자물쇠 번호를 바꿨다.",
        "The spare keys are in the top drawer.",
        "The evening train leaves from the east side.",
    ]
    .map(String::from);
    let dot = |a: &[f32], b: &[f32]| a.iter().zip(b).map(|(x, y)| x * y).sum::<f32>();
    let rows = block_on(embed.embed(&stored, Use::Stored, &cancel)).unwrap();
    for (question, answer) in [
        ("반려동물을 뭐라고 불러?", 0),
        ("여행 가서 무슨 음식을 먹었지?", 1),
        ("언제까지 일을 끝내야 해?", 2),
        ("Where did we leave the extra keys?", 4),
        ("여분 열쇠는 어디에 있어?", 4),
    ] {
        let asked = [question.to_owned()];
        let asked = block_on(embed.embed(&asked, Use::Asked, &cancel)).unwrap();
        let score = |at: &usize| dot(&rows[*at], &asked[0]);
        let best = (0..rows.len()).max_by(|a, b| score(a).total_cmp(&score(b)));
        assert_eq!(best, Some(answer), "{question}");
    }
    // A question and a stored text get different words before them.
    let asked = block_on(embed.embed(&stored[..1], Use::Asked, &cancel)).unwrap();
    assert!(dot(&asked[0], &rows[0]) < 0.9999);

    // It reads both languages, and is weak when the answer is in the other one.
    for (question, answer) in [
        ("우리 고양이를 뭐라고 불러?", 0),
        ("프로젝트를 언제까지 끝내야 해?", 2),
        ("Where did we leave the extra keys?", 4),
    ] {
        assert!(judge.reads(question, &stored));
        let ranking = block_on(judge.rerank(question, &stored, Some(1), &cancel)).unwrap();
        assert_eq!(ranking[0].index, answer, "{question}");
    }
}
