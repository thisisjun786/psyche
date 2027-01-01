// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::{life::support::*, stream::Stream};
use psys_outlets::{At, BoxFuture, Owner, commit::*, seat_test::block};
use std::{
    collections::BTreeMap,
    sync::atomic::{AtomicBool, Ordering},
};

#[derive(Clone, Default)]
pub(in crate::life) struct Pages {
    pub rows: Vec<Record>,
    pub done: Vec<Seq>,
    pub withdrawn: Option<SourceRef>,
    pub fail_after: Option<Seq>,
    /// A record withdrawn as soon as the first page has been read.
    pub falling: Option<(Seq, Arc<AtomicBool>)>,
    /// Keys of the finished steps, where they matter.
    pub keys: BTreeMap<Seq, StepKey>,
}

impl Pages {
    pub(in crate::life) fn append(&mut self, step: Step, proposals: Vec<Proposal>) {
        assert!(
            self.keys.values().all(|key| *key != step.key),
            "{} was finished before",
            step.key.0
        );
        let seq = self.done.len() as Seq + 1;
        assert_eq!(step.seen, Some(seq - 1));
        let [proposal] = <[_; 1]>::try_from(proposals).unwrap();
        self.keys.insert(seq, step.key.clone());
        self.done.push(seq);
        self.rows.push(Record {
            seq,
            engine: step.engine,
            owner: step.owner,
            key: step.key,
            proposal,
        });
    }

    fn fell(&self) -> Option<Seq> {
        let (seq, now) = self.falling.as_ref()?;
        now.load(Ordering::SeqCst).then_some(*seq)
    }
}

impl RecordReader for Pages {
    fn done<'a>(
        &'a self,
        engine: &'a str,
        owner: &'a Owner,
        after: Seq,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<(Seq, StepKey)>, Unsure>> {
        assert_eq!((engine, owner), ("world", &setting().owner));
        Box::pin(async move {
            Ok(self
                .done
                .iter()
                .copied()
                .filter(|n| *n > after)
                .take(limit.min(2))
                .map(|n| {
                    let key = self.keys.get(&n).cloned();
                    (n, key.unwrap_or_else(|| StepKey(n.to_string())))
                })
                .collect())
        })
    }

    fn read<'a>(
        &'a self,
        engine: &'a str,
        owner: &'a Owner,
        after: Seq,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<Record>, Unsure>> {
        assert_eq!((engine, owner), ("world", &setting().owner));
        Box::pin(async move {
            if self.fail_after == Some(after) {
                return Err(Unsure("interrupted".into()));
            }
            let fell = self.fell();
            let page = self
                .rows
                .iter()
                .filter(|r| r.seq > after && Some(r.seq) != fell)
                .take(limit.min(2))
                .cloned()
                .collect();
            if let Some((_, now)) = &self.falling {
                now.store(true, Ordering::SeqCst);
            }
            Ok(page)
        })
    }

    fn fallen<'a>(
        &'a self,
        refs: &'a [SourceRef],
    ) -> BoxFuture<'a, Result<Vec<SourceRef>, Unsure>> {
        Box::pin(async move {
            Ok(self
                .withdrawn
                .iter()
                .filter(|s| refs.contains(s))
                .cloned()
                .collect())
        })
    }
    fn fallen_since<'a>(
        &'a self,
        after: u64,
        _: usize,
    ) -> BoxFuture<'a, Result<Vec<(u64, SourceRef)>, Unsure>> {
        let late = self.fell().map(|seq| SourceRef {
            id: format!("record:{seq}"),
            revision: 1,
        });
        let fallen = self.withdrawn.iter().chain(&late).map(|s| (1, s.clone()));
        let rest = fallen.filter(|(n, _)| *n > after).collect();
        Box::pin(async { Ok(rest) })
    }
}

impl Commit for Pages {
    fn claim<'a>(
        &'a self,
        _: Step,
        _: At,
        _: u64,
        _: u8,
    ) -> BoxFuture<'a, Result<Claimed, Unsure>> {
        unreachable!()
    }
    fn commit<'a>(
        &'a self,
        _: Claim,
        _: Vec<Proposal>,
    ) -> BoxFuture<'a, Result<Committed, Unsure>> {
        unreachable!()
    }
    fn release<'a>(&'a self, _: Claim) -> BoxFuture<'a, Result<(), Unsure>> {
        unreachable!()
    }
    fn stop<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<u64, Unsure>> {
        unreachable!()
    }
    fn start<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<u64, Unsure>> {
        unreachable!()
    }
}

pub(in crate::life) fn history() -> Pages {
    let bodies = [
        Body::Talked(Talked {
            agent: "kite".into(),
            until: 1,
        }),
        Body::In(In {
            source: "letter".into(),
            revision: 3,
            author: "visitor".into(),
            to: vec!["reed".into()],
            text: "The ferry is late.".into(),
            at: 2,
        }),
        Body::Gap(Gap { from: 2, to: 4 }),
        Body::Chat(Chat {
            meeting: "meet/5/fern+kite".into(),
            at: 5,
            until: 6,
            encounter: Encounter {
                place: "pier".into(),
                agents: ["fern".into(), "kite".into()],
                why: Meaning::Everyday,
                sought_by: None,
                joined: vec![],
            },
            what: Some("They compared watches.".into()),
        }),
    ];
    Pages {
        rows: [1, 2, 4, 5]
            .into_iter()
            .zip(bodies)
            .map(|(n, b)| record(n, &n.to_string(), n, &b))
            .collect(),
        done: vec![1, 2, 3, 4, 5, 8],
        ..Pages::default()
    }
}

/// A village's stream, as the life and the last finished step it shows.
struct Reader(Stream<Book>);
impl Reader {
    async fn read(&mut self, seat: &dyn Commit) -> Result<(Life, Seq), WorkerError> {
        let seen = self.0.read(seat).await?;
        Ok((seen.state.life.clone(), seen.last))
    }
}

fn book() -> Reader {
    let setting = Arc::new(setting());
    let owner = setting.owner.clone();
    Reader(Stream::new("world".into(), owner, Book::new(setting)))
}

#[test]
fn restart_at_every_cut() {
    let full = history();
    let expected = block(book().read(&full)).unwrap();
    assert_eq!((expected.0.seq, expected.1), (5, 8));
    let mut running = book();
    let mut prefix = Pages::default();
    for &n in &full.done {
        prefix.done.push(n);
        prefix
            .rows
            .extend(full.rows.iter().filter(|r| r.seq == n).cloned());
        let mut fresh = book();
        let state = block(fresh.read(&prefix)).unwrap();
        assert_eq!(state.1, n);
        assert_eq!(block(running.read(&prefix)).unwrap(), state);
        assert_eq!(block(fresh.read(&full)).unwrap(), expected);
    }
}

#[test]
fn withdrawal_matches_a_clean_read() {
    let mut pages = history();
    pages.rows.truncate(2);
    pages.done.truncate(2);
    let mut running = book();
    block(running.read(&pages)).unwrap();
    pages.withdrawn = Some(SourceRef {
        id: "letter".into(),
        revision: 3,
    });
    pages.rows.remove(1);
    assert_eq!(
        block(running.read(&pages)).unwrap(),
        block(book().read(&pages)).unwrap()
    );
}

#[test]
fn a_record_withdrawn_itself_is_forgotten() {
    let mut pages = history();
    let mut running = book();
    let before = block(running.read(&pages)).unwrap();
    pages.withdrawn = Some(SourceRef {
        id: "record:5".into(),
        revision: 1,
    });
    pages.rows.pop();
    let after = block(running.read(&pages)).unwrap();
    assert_eq!(after, block(book().read(&pages)).unwrap());
    assert_ne!(after.0, before.0);
    // Once taken into account it does not cost another reading.
    pages.fail_after = Some(0);
    assert_eq!(block(running.read(&pages)).unwrap(), after);
}

#[test]
fn a_record_withdrawn_during_a_read_is_not_in_it() {
    let mut pages = history();
    pages.falling = Some((2, Arc::default()));
    let read = block(book().read(&pages)).unwrap();
    assert_eq!(read, block(book().read(&pages)).unwrap());
    assert!(!format!("{read:?}").contains("The ferry is late."));
}

#[test]
fn a_record_left_standing_on_a_withdrawn_source_is_an_error_not_a_loop() {
    let mut pages = history();
    pages.withdrawn = Some(SourceRef {
        id: "letter".into(),
        revision: 3,
    });
    let mut running = book();
    assert!(block(running.read(&pages)).is_err());
    pages.rows.remove(1);
    assert_eq!(
        block(running.read(&pages)).unwrap(),
        block(book().read(&pages)).unwrap()
    );
}

#[test]
fn unknown_version_stops_even_on_retry() {
    let mut pages = history();
    pages.rows[2].proposal.body.0 =
        format!(r#"{{"kind":"gap","from":2,"to":4,"v":{}}}"#, VERSION + 1);
    let mut running = book();
    for _ in 0..2 {
        let err = block(running.read(&pages)).unwrap_err();
        assert!(err.0.contains("unknown version"));
    }
}

#[test]
fn a_record_committed_during_a_read_waits_for_the_next_one() {
    let full = history();
    let mut pages = history();
    pages.done.truncate(1);
    let mut running = book();
    let (life, seen) = block(running.read(&pages)).unwrap();
    assert_eq!((life.seq, seen), (1, 1));
    assert_eq!(
        block(running.read(&full)).unwrap(),
        block(book().read(&full)).unwrap()
    );
}

#[test]
fn interrupted_page_resumes_without_skipping() {
    let mut pages = history();
    let mut running = book();
    pages.fail_after = Some(2);
    assert_eq!(block(running.read(&pages)).unwrap_err().0, "interrupted");
    pages.fail_after = Some(0);
    let resumed = block(running.read(&pages)).unwrap();
    assert_eq!(resumed, block(book().read(&history())).unwrap());
}

#[test]
fn unordered_pages_are_rejected() {
    let mut pages = history();
    pages.done.swap(0, 1);
    assert!(block(book().read(&pages)).is_err());
    let mut pages = history();
    pages.rows.swap(0, 1);
    assert!(block(book().read(&pages)).is_err());
}
