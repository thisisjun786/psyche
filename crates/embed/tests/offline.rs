// SPDX-License-Identifier: AGPL-3.0-only
use futures_lite::future::block_on;
use psyche_cognition::mind::ports::{Embed, Judge, Use};
use psyche_embed::{DEFAULT_EMBED, DEFAULT_JUDGE, Error, LocalEmbed, LocalJudge, fetch};
use psyche_outlets::Cancel;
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
    let scores = block_on(judge.score(question, &texts, &cancel)).unwrap();
    assert_eq!(scores.len(), 2);
    assert!(scores[1] > scores[0]);
    assert!(
        block_on(judge.score(question, &[], &cancel))
            .unwrap()
            .is_empty()
    );
    cancel.cancel();
    assert!(block_on(embed.embed(&texts, Use::Asked, &cancel)).is_err());
    assert!(block_on(judge.score(question, &texts, &cancel)).is_err());
}
