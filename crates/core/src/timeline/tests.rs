// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use super::*;
use crate::{index, seat};
use psyche_outlets::store::{Opened, Writer};
use psyche_types::Json;
use std::path::Path;

fn open(dir: &Path) -> Timeline {
    let seat = seat::open(dir.join("engines.json")).unwrap();
    Timeline::new(Sessions::at(dir), &index::owner(), Arc::new(seat))
}

fn texts(posts: &[Post]) -> Vec<&str> {
    posts.iter().map(|post| post.text.as_str()).collect()
}

#[tokio::test]
async fn posts_keep_their_number_and_source_and_stay_out_of_conversations() {
    let dir = tempfile::tempdir().unwrap();
    let timeline = open(dir.path());
    let files = || std::fs::read_dir(dir.path()).unwrap().count();
    let before = files();
    assert_eq!(timeline.posts().await, Ok(vec![]));
    assert_eq!(timeline.withdraw(2).await, Err(PostError::Missing));
    assert_eq!(files(), before, "reading writes nothing");
    let first = timeline.post("The lamp is lit.".into()).await.unwrap();
    let second = open(dir.path()).post("Snow.".into()).await.unwrap();
    assert!(first.id < second.id && first.source != second.source);
    assert_eq!(open(dir.path()).posts().await, Ok(vec![first, second]));
    assert!(index::list(dir.path()).unwrap().is_empty());
}

#[tokio::test]
async fn only_a_post_can_be_taken_back_and_repeating_it_is_fine() {
    let dir = tempfile::tempdir().unwrap();
    let timeline = open(dir.path());
    let first = timeline.post("The lamp is lit.".into()).await.unwrap();
    let second = timeline.post("Snow.".into()).await.unwrap();
    for missing in [1, second.id + 1] {
        assert_eq!(timeline.withdraw(missing).await, Err(PostError::Missing));
    }
    for _ in 0..2 {
        assert_eq!(timeline.withdraw(first.id).await, Ok(()));
        assert_eq!(texts(&timeline.posts().await.unwrap()), ["Snow."]);
    }
}

#[tokio::test]
async fn a_withdrawal_cut_after_the_seat_is_already_hidden_and_can_be_finished() {
    let dir = tempfile::tempdir().unwrap();
    let timeline = open(dir.path());
    let post = timeline.post("The lamp is lit.".into()).await.unwrap();
    timeline
        .seat
        .withdraw_source(&post.source.id)
        .await
        .unwrap();
    let journal = || timeline.db.entries(&timeline.key).unwrap();
    assert!(journal().withdrawn.is_empty());
    assert_eq!(timeline.posts().await, Ok(vec![]));
    assert_eq!(open(dir.path()).withdraw(post.id).await, Ok(()));
    assert!(journal().withdrawn.contains(&post.id));
}

#[tokio::test]
async fn a_journal_created_without_a_line_is_still_usable() {
    let dir = tempfile::tempdir().unwrap();
    let timeline = open(dir.path());
    drop(timeline.db.create(&timeline.key).unwrap());
    assert_eq!(timeline.posts().await, Ok(vec![]));
    timeline.post("The lamp is lit.".into()).await.unwrap();
    assert_eq!(
        texts(&timeline.posts().await.unwrap()),
        ["The lamp is lit."]
    );
}

#[tokio::test]
async fn a_second_writer_waits_or_says_it_is_busy_and_readers_do_not() {
    let dir = tempfile::tempdir().unwrap();
    let timeline = open(dir.path());
    let post = timeline.post("The lamp is lit.".into()).await.unwrap();
    let held = timeline.writer().await.unwrap();
    assert_eq!(timeline.posts().await, Ok(vec![post.clone()]));
    assert_eq!(timeline.post("Snow.".into()).await, Err(PostError::Busy));
    assert_eq!(timeline.withdraw(post.id).await, Err(PostError::Busy));
    let other = open(dir.path());
    let ((), late) = tokio::join!(async { drop(held) }, other.post("Snow.".into()));
    late.unwrap();
    let (a, b) = tokio::join!(timeline.post("Rain.".into()), other.post("Wind.".into()));
    a.unwrap();
    b.unwrap();
    assert_eq!(timeline.posts().await.unwrap().len(), 4);
}

/// Loses the answer of an append, after or instead of writing the lines.
struct Unanswered {
    store: FileStore,
    written: bool,
}

impl Store for Unanswered {
    fn open(&self, key: SessionKey) -> BoxFuture<'_, Result<Opened, StoreError>> {
        self.store.open(key)
    }
    fn append<'a>(
        &'a self,
        writer: &'a mut Writer,
        after: u64,
        lines: &'a [Json],
    ) -> BoxFuture<'a, Result<u64, StoreError>> {
        Box::pin(async move {
            if self.written {
                self.store.append(writer, after, lines).await?;
            }
            Err(StoreError::Unsure("no answer".into()))
        })
    }
}

#[tokio::test]
async fn looking_first_after_an_unsure_post_leaves_exactly_one() {
    for written in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let timeline = open(dir.path());
        let store = Unanswered {
            store: timeline.db.create(&timeline.key).unwrap(),
            written,
        };
        let key = &timeline.key;
        let mut session = Session::open(key.clone(), RunId(1), &hands::gate(), store)
            .await
            .unwrap();
        let answer = write(&mut session, key, "Snow.".into()).await;
        assert_eq!(answer, Err(PostError::Unsure("no answer".into())));
        drop(session);
        let seen = timeline.posts().await.unwrap();
        assert_eq!(seen.len(), usize::from(written));
        if seen.is_empty() {
            timeline.post("Snow.".into()).await.unwrap();
        }
        assert_eq!(texts(&timeline.posts().await.unwrap()), ["Snow."]);
    }
}
