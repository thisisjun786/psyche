// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::mind::{claim::record, ports::View, recall::MemoryView};
use psys_outlets::{
    BoxFuture,
    commit::{Commit, RecordReader},
    seat_test::block,
};
use std::path::PathBuf;

#[allow(dead_code)]
mod seat {
    include!("../../moirai/seat.rs");
}

mod crash {
    pub fn pause(_: &std::path::Path) -> ! {
        unreachable!()
    }
}

impl SessionSeat for seat::Seat {
    fn withdraw_source<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<(), Unsure>> {
        self.withdraw(id);
        Box::pin(async { Ok(()) })
    }
}

const NOW: At = At(5);
const MEMORY: &str = "moirai";

fn owner() -> Owner {
    Owner::new("app", "Ada", "agent").unwrap()
}

struct Fixture {
    dir: PathBuf,
    seat: Arc<seat::Seat>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.dir).unwrap();
    }
}

fn set(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

fn person(name: &str, accounts: &[&str]) -> Link {
    Link {
        entry: None,
        kind: Some(Kind::Person),
        name: Some(name.into()),
        accounts: set(accounts),
        member_of: BTreeSet::new(),
        why: "Both sign as Nia.".into(),
    }
}

fn more(entry: u64, accounts: &[&str]) -> Link {
    Link {
        entry: Some(entry),
        kind: None,
        name: None,
        ..person("", accounts)
    }
}

/// Lines are named after the account that wrote them, or after the record that
/// a lookup told.
fn origin_of(source: &SourceRef) -> Option<Origin> {
    if let Some(told) = source.id.strip_prefix("told ") {
        return Some(Origin::Records(vec![line(told)]));
    }
    let (account, _) = source.id.rsplit_once('#')?;
    Some(Origin::Account(account.into()))
}

fn line(id: &str) -> SourceRef {
    SourceRef {
        id: id.into(),
        revision: 1,
    }
}

fn refused<T: std::fmt::Debug>(result: Result<T, Error>) -> Refused {
    match result {
        Err(Error::Refused(why)) => why,
        other => panic!("{other:?}"),
    }
}

fn until<T>(mut work: impl FnMut() -> Result<T, Error>) -> T {
    loop {
        match work() {
            Ok(done) => return done,
            Err(Error::Store(_)) => std::thread::yield_now(),
            Err(error) => panic!("{error:?}"),
        }
    }
}

impl Fixture {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("directory-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let seat = Arc::new(seat::Seat::open(&dir));
        block(seat.start(NAME)).unwrap();
        block(seat.start(MEMORY)).unwrap();
        Self { dir, seat }
    }

    fn directory(&self) -> Directory {
        Directory::new(self.seat.clone(), owner())
    }

    fn book(&self) -> Book {
        block(self.directory().book()).unwrap()
    }

    fn link(&self, link: &Link) -> Entry {
        let directory = self.directory();
        let proposal = block(directory.propose(link, NOW)).unwrap();
        block(directory.confirm(proposal, NOW)).unwrap()
    }

    /// A conclusion of the memory from these sources.
    fn conclude(&self, key: &str, made_from: Vec<SourceRef>) -> SourceRef {
        let step = Step {
            engine: MEMORY.into(),
            owner: owner(),
            key: StepKey(key.into()),
            basis: vec![],
            seen: None,
        };
        let Claimed::Yours(claim) = block(self.seat.claim(step, NOW, 100, 3)).unwrap() else {
            panic!()
        };
        let rows = vec![Proposal {
            kind: "memory".into(),
            at: NOW,
            body: Json("{}".into()),
            made_from,
        }];
        let Committed::Written(seqs) = block(self.seat.commit(claim, rows)).unwrap() else {
            panic!()
        };
        SourceRef::from(&record(seqs[0]))
    }

    fn standing(&self) -> Vec<String> {
        let rows = block(self.seat.read(MEMORY, &owner(), 0, 100)).unwrap();
        rows.into_iter().map(|row| row.key.0).collect()
    }

    fn split(&self, entry: u64, accounts: &[&str], name: &str) -> Result<(Entry, usize), Error> {
        let directory = self.directory();
        let (accounts, conclusions) = (set(accounts), (&[MEMORY][..], &origin_of as _));
        block(directory.split(entry, &accounts, name, conclusions, NOW))
    }
}

#[test]
fn nothing_is_linked_before_the_owner_says_so() {
    let f = Fixture::new();
    let directory = f.directory();
    let link = person("Nia", &["slack:U1", "mail:nia@example.com"]);
    let proposal = block(directory.propose(&link, NOW)).unwrap();
    // The model can find the same pair again in the next conversation.
    assert_eq!(block(directory.propose(&link, NOW)).unwrap(), proposal);
    let book = f.book();
    assert!(book.entries.is_empty() && book.of("slack:U1").is_none());
    assert_eq!(book.pending.len(), 1);

    block(directory.decline(proposal, NOW)).unwrap();
    let book = f.book();
    assert!(book.entries.is_empty() && book.pending.is_empty());
    let late = block(directory.confirm(proposal, NOW));
    assert_eq!(refused(late), Refused::NoProposal(proposal));

    let nia = f.link(&link);
    assert_eq!(nia.accounts, link.accounts);
    let book = f.book();
    assert_eq!(book.of("slack:U1"), Some(&nia));
    assert_eq!(book.find("NIA@").collect::<Vec<_>>(), [&nia]);
    assert_eq!(book.basis(&nia).len(), 1);
}

#[test]
fn every_kind_has_members_and_none_is_a_part_of_itself() {
    let f = Fixture::new();
    let of = |kind, name: &str, member_of: &[u64]| {
        f.link(&Link {
            kind: Some(kind),
            member_of: member_of.iter().copied().collect(),
            ..person(name, &[])
        })
    };
    let harbor = of(Kind::Organization, "Harbor", &[]);
    let crew = of(Kind::Team, "Crew", &[harbor.id]);
    let list = of(Kind::Other, "Announcements", &[harbor.id]);
    let nia = of(Kind::Person, "Nia", &[crew.id, list.id]);
    let directory = f.directory();
    let up = Link {
        member_of: BTreeSet::from([nia.id]),
        ..more(harbor.id, &[])
    };
    let circle = block(directory.propose(&up, NOW));
    assert_eq!(refused(circle), Refused::Circle(nia.id));
    let absent = block(directory.propose(&more(99, &["slack:U9"]), NOW));
    assert_eq!(refused(absent), Refused::NoEntry(99));
    let empty = block(directory.propose(&more(nia.id, &[]), NOW));
    assert_eq!(refused(empty), Refused::Empty);
    let blank = block(directory.propose(&person(" ", &[]), NOW));
    assert_eq!(refused(blank), Refused::TooLong);

    // The team turns out to be known already. Its members move along.
    let old = of(Kind::Team, "Deck", &[]);
    f.link(&more(old.id, &["slack:T1"]));
    let whole = f.link(&more(crew.id, &["slack:T1"]));
    assert_eq!(whole.id, crew.id);
    let sam = of(Kind::Person, "Sam", &[old.id]);
    assert_eq!(sam.member_of, BTreeSet::from([crew.id]));
    let book = f.book();
    assert_eq!(book.entry(old.id), Some(&whole));
    assert_eq!(book.entries.len(), 5);
}

#[test]
fn a_split_takes_back_only_what_rests_on_both_sides() {
    let f = Fixture::new();
    let nia = f.link(&person("Nia", &["slack:U1", "slack:U2"]));
    let first = f.book().basis(&nia);
    let both = f.link(&more(nia.id, &["mail:nia"]));
    let second = f.book().basis(&both).pop().unwrap();
    assert_ne!(first[0], second);

    let here = f.conclude("here", vec![line("slack:U1#1"), line("slack:U2#1")]);
    f.conclude("mail", vec![line("mail:nia#1")]);
    let joint = f.conclude("joint", vec![line("slack:U1#2"), line("mail:nia#2")]);
    f.conclude("after joint", vec![joint]);
    f.conclude("later joint", vec![here, line("mail:nia#3")]);
    f.conclude("by the first link", first.clone());
    f.conclude(
        "told the first link",
        vec![line(&format!("told {}", first[0].id))],
    );
    f.conclude(
        "told the second link",
        vec![line(&format!("told {}", second.id))],
    );
    f.conclude("by the second link", vec![second]);
    f.conclude("elsewhere", vec![line("slack:U7#1"), line("mail:nia#4")]);

    for wrong in [
        &[][..],
        &["slack:U7"],
        &["slack:U1", "slack:U2", "mail:nia"],
    ] {
        assert_eq!(
            refused(f.split(nia.id, wrong, "Niall")),
            Refused::NothingToSplit
        );
    }
    let (niall, gone) = f.split(nia.id, &["mail:nia"], "Niall").unwrap();
    assert_eq!((niall.name.as_str(), gone), ("Niall", 5));
    assert_eq!(
        f.standing(),
        [
            "here",
            "mail",
            "by the first link",
            "told the first link",
            "elsewhere"
        ]
    );
    let book = f.book();
    let stays = book.of("slack:U2").unwrap();
    assert_eq!(stays.id, nia.id);
    assert_eq!(stays.accounts, set(&["slack:U1", "slack:U2"]));
    // That these two are one was never in doubt.
    assert_eq!(book.basis(stays), first);
    assert_eq!(book.of("mail:nia"), Some(&niall));

    // Asking again changes nothing, and the owner can change their mind.
    assert_eq!(f.split(nia.id, &["mail:nia"], "Niall").unwrap().1, 0);
    assert_eq!(f.book(), book);
    let again = f.link(&more(nia.id, &["mail:nia"]));
    assert_eq!(again.accounts.len(), 3);
    assert_eq!(f.book().entries.len(), 1);
    f.split(nia.id, &["mail:nia"], "Niall").unwrap();
    assert_eq!(f.book().entries.len(), 2);

    // The same when the one that left takes the other in.
    let niall = f.book().of("mail:nia").unwrap().id;
    assert_eq!(f.link(&more(niall, &["slack:U1"])).id, niall);
    assert_eq!(f.book().entries.len(), 1);
    let (left, _) = f.split(niall, &["mail:nia"], "Niall").unwrap();
    assert_eq!(left.accounts, set(&["mail:nia"]));
    let book = f.book();
    assert_eq!(book.of("slack:U1").unwrap().id, niall);
    assert_eq!(book.of("mail:nia"), Some(&left));
}

#[test]
fn a_split_that_was_cut_off_finishes_when_asked_again() {
    struct Cut(Arc<seat::Seat>, std::sync::atomic::AtomicUsize);
    macro_rules! forward {
        ($($name:ident($($arg:ident: $of:ty),*) -> $out:ty;)*) => {$(
            fn $name<'a>(&'a self, $($arg: $of),*) -> BoxFuture<'a, Result<$out, Unsure>> {
                self.0.$name($($arg),*)
            }
        )*};
    }
    impl RecordReader for Cut {
        forward! {
            read(engine: &'a str, owner: &'a Owner, after: u64, limit: usize)
                -> Vec<psys_outlets::commit::Record>;
            done(engine: &'a str, owner: &'a Owner, after: u64, limit: usize)
                -> Vec<(u64, StepKey)>;
            fallen(sources: &'a [SourceRef]) -> Vec<SourceRef>;
            fallen_since(after: u64, limit: usize) -> Vec<(u64, SourceRef)>;
        }
    }
    impl Commit for Cut {
        forward! {
            claim(step: Step, now: At, hold_ms: u64, max_tries: u8) -> Claimed;
            release(claim: psys_outlets::commit::Claim) -> ();
            commit(claim: psys_outlets::commit::Claim, rows: Vec<Proposal>) -> Committed;
            stop(engine: &'a str) -> u64;
            start(engine: &'a str) -> u64;
        }
    }
    impl SessionSeat for Cut {
        fn withdraw_source<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<(), Unsure>> {
            use std::sync::atomic::Ordering::SeqCst;
            if self.1.fetch_sub(1, SeqCst) == 0 {
                return Box::pin(async { Err(Unsure("lost".into())) });
            }
            self.0.withdraw_source(id)
        }
    }

    for after in 0..3 {
        let f = Fixture::new();
        let nia = f.link(&person("Nia", &["slack:U1", "mail:nia"]));
        let tie = f.book().basis(&nia).remove(0);
        f.conclude("one", vec![line("slack:U1#1"), line("mail:nia#1")]);
        f.conclude("two", vec![line("slack:U1#2"), line("mail:nia#2")]);
        f.conclude("three", vec![tie]);
        f.conclude("apart", vec![line("slack:U1#3")]);
        let cut = Directory::new(Arc::new(Cut(f.seat.clone(), after.into())), owner());
        let accounts = set(&["mail:nia"]);
        let conclusions = (&[MEMORY][..], &origin_of as _);
        let result = block(cut.split(nia.id, &accounts, "Niall", conclusions, NOW));
        assert!(matches!(result, Err(Error::Store(_))), "{result:?}");
        // They are apart from the first moment on.
        assert_eq!(f.book().entries.len(), 2);
        let (niall, _) = f.split(nia.id, &["mail:nia"], "Niall").unwrap();
        assert_eq!(f.standing(), ["apart"]);
        assert_eq!(f.book().of("mail:nia"), Some(&niall));
        assert_eq!(f.book().entries.len(), 2);
    }
}

#[test]
fn the_directory_outlives_every_view_and_two_writers_lose_nothing() {
    let f = Fixture::new();
    std::thread::scope(|scope| {
        for writer in 0..4 {
            let f = &f;
            scope.spawn(move || {
                for n in 0..5 {
                    let account = format!("slack:{writer}-{n}");
                    let link = person(&account, &[&account]);
                    let directory = f.directory();
                    // A writer that holds the next number is waited for.
                    let proposal = until(|| block(directory.propose(&link, NOW)));
                    until(|| block(directory.confirm(proposal, NOW)));
                }
            });
        }
    });
    let book = f.book();
    assert_eq!(book.entries.len(), 20);
    // A view of the same records is emptied and filled again.
    let view = MemoryView::default();
    block(view.clear(&owner())).unwrap();
    let reopened = seat::Seat::open(&f.dir);
    let again = Directory::new(Arc::new(reopened), owner());
    assert_eq!(block(again.book()).unwrap(), book);
}

#[test]
fn of_writers_who_ask_for_the_same_at_once_one_wins() {
    let f = Fixture::new();
    let (nia, taken) = (person("Nia", &["slack:U1"]), &person("Sam", &["mail:sam"]));
    let asked = std::thread::scope(|scope| {
        let writers = [0; 4].map(|_| {
            scope.spawn(|| {
                let id = until(|| block(f.directory().propose(&nia, NOW)));
                let added = loop {
                    match block(f.directory().add(taken, NOW)) {
                        Err(Error::Store(_)) => std::thread::yield_now(),
                        added => break added.is_ok(),
                    }
                };
                (id, added)
            })
        });
        writers.map(|writer| writer.join().unwrap())
    });
    assert!(asked.iter().all(|(id, _)| *id == asked[0].0), "{asked:?}");
    assert_eq!(asked.iter().filter(|(_, added)| *added).count(), 1);
    let book = f.book();
    assert_eq!((book.pending.len(), book.entries.len()), (1, 1));
    // Adding what the model proposed answers the proposal too.
    block(f.directory().add(&nia, NOW)).unwrap();
    let twice = refused(block(f.directory().add(&nia, NOW)));
    assert_eq!(twice, Refused::Taken(f.book().of("slack:U1").unwrap().id));
    assert!(f.book().pending.is_empty());
}
