// SPDX-License-Identifier: AGPL-3.0-only
//! What is kept of other journals against a reading of all of them, and what happens when
//! one changes at the worst moment.
use super::*;
use crate::{
    cases::{self, check},
    sessions::probe::{Probe, Step},
    store::{self, create, exchange, key, open, owner},
};
use std::{
    fs::File,
    sync::{Mutex, mpsc},
    time::{Duration, SystemTime},
};

#[allow(dead_code, reason = "every place for journals shares these")]
#[path = "../../../tests/support/siblings.rs"]
mod siblings;
use siblings::{Blow, any_changes, beside, deleted_while_open};

fn now<T>(work: impl Future<Output = T>) -> T {
    let run = tokio::runtime::Builder::new_current_thread().build();
    run.unwrap().block_on(work)
}

fn age(path: &Path) {
    let old = SystemTime::now() - Duration::from_secs(60);
    let file = File::options().append(true).open(path).unwrap();
    file.set_modified(old).unwrap();
}

/// As old as most conversations are, so that the next reader can keep them.
fn settle(root: &Path) {
    for file in fs::read_dir(root.join(owner_id(&owner()))).unwrap() {
        let path = file.unwrap().path();
        if path.extension().is_some_and(|kind| kind == "jsonl") {
            age(&path);
        }
    }
}

/// Every other journal, read again from its first to its last line.
fn reread(db: &Sessions, key: &SessionKey, items: &[Item]) -> Related {
    let mut fallen = withdrawals(items);
    let mut through = HashMap::new();
    for other in db.keys(&key.owner).unwrap() {
        if other != *key
            && let Ok(other_items) = db.items(&other)
        {
            fallen.extend(withdrawals(&other_items));
            if let Some(last) = other_items.last() {
                through.insert(other.name, last.seq);
            }
        }
    }
    (fallen, through)
}

/// The same for all conversations that the person had.
fn reread_exchanges(db: &Sessions, world_only: bool) -> Vec<(String, At)> {
    let mut ended = vec![];
    for key in db.keys(&owner()).unwrap() {
        let Ok(journal) = db.journal(&key) else {
            continue;
        };
        let through = journal.origins.last().map_or(0, |(seq, _)| *seq);
        let (mut words, mut finished) = (HashSet::new(), HashSet::new());
        for item in journal.items {
            let shared = journal.world_runs.get(&item.run) == Some(&true);
            match item.event {
                Entry::Words(_) if shared || !world_only => drop(words.insert(item.run)),
                Entry::Ended { .. }
                    if finished.insert(item.run)
                        && item.seq > through
                        && words.contains(&item.run) =>
                {
                    ended.push((format!("{}/{}", crate::identity(&key), item.run.0), item.at));
                }
                _ => {}
            }
        }
    }
    ended
}

fn reread_notes(db: &Sessions, plugs: &[&str]) -> Vec<Note> {
    let mut notes = vec![];
    for key in db.keys(&owner()).unwrap() {
        let Ok(journal) = db.journal(&key) else {
            continue;
        };
        let through = journal.origins.last().map_or(0, |(seq, _)| *seq);
        for item in journal.items.into_iter().filter(|item| item.seq > through) {
            if let Entry::Note(name, note) = item.event
                && plugs.contains(&name.as_str())
            {
                notes.push(note);
            }
        }
    }
    notes
}

fn assert_as_reread(db: &Sessions, names: &[String]) {
    for name in names {
        let Ok(items) = db.items(&key(name)) else {
            continue;
        };
        let found = db.related(&key(name), &items).unwrap();
        assert_eq!(found, reread(db, &key(name), &items), "beside {name}");
    }
    for (world, found) in [
        (false, db.ended_exchanges(&owner())),
        (true, db.world_exchanges(&owner())),
    ] {
        assert_eq!(found.unwrap(), reread_exchanges(db, world));
    }
    for plugs in [&["moirai"][..], &["moirai", "context"]] {
        let found = db.delivered_notes(&owner(), plugs).unwrap();
        assert_eq!(found, reread_notes(db, plugs));
    }
    assert_eq!(beside(db, names), beside(&Sessions::at(&db.root), names));
}

#[test]
fn any_changes_read_the_same_as_without_anything_kept() {
    check(40, |from| {
        let dir = tempfile::tempdir().unwrap();
        let db = Sessions::at(dir.path());
        now(any_changes(
            &db,
            from,
            || settle(dir.path()),
            async |key, blow| match blow {
                Blow::Remove => fs::remove_file(db.path(key)).unwrap(),
                Blow::Damage => fs::write(db.path(key), "broken\nlines\n").unwrap(),
            },
            |names| assert_as_reread(&db, names),
        ));
    });
}

#[test]
fn a_deleted_message_is_never_in_the_next_request_of_an_open_conversation() {
    check(60, |from| {
        let dir = tempfile::tempdir().unwrap();
        now(deleted_while_open(&Sessions::at(dir.path()), from));
    });
}

/// A line of `of`, for a withdrawal.
fn line(db: &Sessions, of: &str, seq: usize) -> SourceRef {
    let trace = db.trace(&key(of)).unwrap();
    trace.source(&trace.items[seq - 1], 0)
}

fn withdraw(db: &Sessions, by: &str, source: SourceRef) {
    now(async {
        let mut session = open(db.resume(&key(by)).unwrap(), key(by), 9)
            .await
            .unwrap();
        session.record(Entry::Withdrawn { source }).await.unwrap();
    });
}

fn talks(db: &Sessions, count: usize) {
    for at in 0..count {
        now(async {
            let mut session = create(db, key(&format!("talk{at}"))).await;
            exchange(&mut session, "the words", "a reply", None).await;
        });
    }
}

type Hook = Box<dyn FnMut(Step) -> Result<(), StoreError> + Send>;

/// Sessions whose next accesses `hook` sees.
fn hooked(root: &Path) -> (Sessions, Arc<Mutex<Option<Hook>>>) {
    let hook: Arc<Mutex<Option<Hook>>> = Arc::default();
    let set = hook.clone();
    let probe = Probe::new(root, move |step| match &mut *set.lock().unwrap() {
        Some(hook) => hook(step),
        None => Ok(()),
    });
    (Sessions::with_journals(root, probe), hook)
}

/// The other journals that `read` opens.
fn opened(hook: &Mutex<Option<Hook>>, read: impl FnOnce()) -> Vec<String> {
    let (tell, told) = mpsc::channel();
    *hook.lock().unwrap() = Some(Box::new(move |step| {
        if let Step::Lines(key) = step {
            tell.send(key.name.clone()).unwrap();
        }
        Ok(())
    }));
    read();
    *hook.lock().unwrap() = None;
    told.iter().collect()
}

#[test]
fn an_unchanged_sibling_is_never_read_again_even_if_it_is_damaged() {
    let dir = tempfile::tempdir().unwrap();
    let (db, hook) = hooked(dir.path());
    talks(&db, 6);
    let whole = fs::read(db.path(&key("talk5"))).unwrap();
    fs::write(db.path(&key("talk5")), "broken\nlines\n").unwrap();
    settle(dir.path());
    let first = opened(&hook, || drop(db.entries(&key("talk0")).unwrap()));
    assert_eq!(first.len(), 6);
    let again = opened(&hook, || {
        db.entries(&key("talk0")).unwrap();
        db.history(&key("talk0")).unwrap();
        db.clone().rebuild_view(&key("talk0")).unwrap();
    });
    assert_eq!(again, ["talk0"; 3]);
    // Another conversation reads itself and the first one, which nobody kept yet.
    let other = opened(&hook, || drop(db.entries(&key("talk1")).unwrap()));
    assert_eq!(other, ["talk1", "talk0"]);
    let owner = owner();
    let none = opened(&hook, || {
        assert_eq!(db.ended_exchanges(&owner).unwrap().len(), 5);
        assert!(db.world_exchanges(&owner).unwrap().is_empty());
        assert!(db.delivered_notes(&owner, &["moirai"]).unwrap().is_empty());
    });
    assert!(none.is_empty(), "{none:?}");

    // One change costs one reading, and a repaired journal counts again.
    withdraw(&Sessions::at(dir.path()), "talk3", line(&db, "talk0", 2));
    fs::write(db.path(&key("talk5")), whole).unwrap();
    settle(dir.path());
    let changed = opened(&hook, || {
        assert!(db.entries(&key("talk0")).unwrap().withdrawn.contains(&2));
    });
    // Aging touches every file, so all of them are new states here.
    assert_eq!(changed.len(), 6);
    assert_eq!(db.ended_exchanges(&owner).unwrap().len(), 6);
    withdraw(&Sessions::at(dir.path()), "talk2", line(&db, "talk0", 4));
    let changed = opened(&hook, || {
        assert!(db.entries(&key("talk0")).unwrap().withdrawn.contains(&4));
    });
    assert_eq!(changed, ["talk0", "talk2"]);
}

/// The change comes at any access of a reading: between the list and a journal, or after
/// that journal was read and before it is kept. This reading may miss it. The next may not.
#[test]
fn a_change_during_a_reading_shows_in_the_next_one() {
    check(100, |from| {
        let dir = tempfile::tempdir().unwrap();
        let (db, hook) = hooked(dir.path());
        talks(&db, 4);
        let source = line(&db, "talk0", 2);
        settle(dir.path());
        if from.pick(2) == 1 {
            db.entries(&key("talk0")).unwrap();
            settle(dir.path());
        }
        let (mut wait, kind) = (from.pick(6), from.pick(4));
        let victim = format!("talk{}", 1 + from.pick(3));
        let (root, path) = (dir.path().to_owned(), db.path(&key(&victim)));
        let named = victim.clone();
        let change = move || {
            let other = Sessions::at(&root);
            match kind {
                0 => withdraw(&other, &named, source.clone()),
                1 => drop(other.clear(&key(&named), &[2]).unwrap()),
                2 => fs::remove_file(&path).unwrap(),
                _ => fs::write(&path, "broken\nlines\n").unwrap(),
            }
            // The dangerous case: it looks as if nobody wrote for a while.
            if path.exists() {
                age(&path);
            }
        };
        let mut change = Some(change);
        *hook.lock().unwrap() = Some(Box::new(move |_| {
            if wait == 0
                && let Some(change) = change.take()
            {
                std::thread::spawn(change).join().unwrap();
            }
            wait = wait.saturating_sub(1);
            Ok(())
        }));
        db.entries(&key("talk0")).unwrap();
        db.history(&key("talk0")).unwrap();
        *hook.lock().unwrap() = None;
        let names = ["talk0", "talk1", "talk2", "talk3"].map(str::to_owned);
        assert_as_reread(&db, &names);
    });
}

#[test]
fn a_sibling_that_could_not_be_read_once_is_tried_again() {
    let dir = tempfile::tempdir().unwrap();
    let (db, hook) = hooked(dir.path());
    talks(&db, 3);
    withdraw(&db, "talk1", line(&db, "talk0", 2));
    settle(dir.path());
    *hook.lock().unwrap() = Some(Box::new(|step| match step {
        Step::Lines(key) if key.name == "talk1" => Err(StoreError::Unsure("not now".into())),
        _ => Ok(()),
    }));
    assert!(db.entries(&key("talk0")).unwrap().withdrawn.is_empty());
    *hook.lock().unwrap() = None;
    assert!(db.entries(&key("talk0")).unwrap().withdrawn.contains(&2));
}

/// Both states have the same length and the same recent time, as two writes within one
/// tick of a coarse clock do.
#[test]
fn a_second_write_within_a_tick_of_the_clock_is_noticed() {
    let dirs = [(); 2].map(|()| tempfile::tempdir().unwrap());
    let states = [2, 4].map(|seq| {
        let db = Sessions::at(dirs[seq / 4].path());
        talks(&db, 2);
        let path = db.path(&key("talk1"));
        let before = fs::read(&path).unwrap();
        withdraw(&db, "talk1", line(&db, "talk0", seq));
        assert!(fs::read(&path).unwrap().len() > before.len());
        fs::read(path).unwrap()
    });
    assert_eq!(states[0].len(), states[1].len());
    let db = Sessions::at(dirs[0].path());
    let path = db.path(&key("talk1"));
    for ago in [0, 1] {
        let tick = SystemTime::now() - Duration::from_secs(ago);
        for (bytes, seq) in states.iter().zip([2, 4]).cycle().take(6) {
            fs::write(&path, bytes).unwrap();
            let file = File::options().append(true).open(&path).unwrap();
            file.set_modified(tick).unwrap();
            let gone = db.entries(&key("talk0")).unwrap().withdrawn;
            assert!(
                gone.contains(&seq) && !gone.contains(&(6 - seq)),
                "{gone:?}"
            );
        }
    }
}

/// Readers that share what is kept, while others write.
#[test]
fn readers_in_step_with_writers_see_every_finished_withdrawal() {
    let dir = tempfile::tempdir().unwrap();
    let db = Sessions::at(dir.path());
    talks(&db, 5);
    now(async {
        let mut session = open(db.resume(&key("talk0")).unwrap(), key("talk0"), 2)
            .await
            .unwrap();
        for _ in 0..24 {
            exchange(&mut session, "more words", "a reply", None).await;
        }
    });
    settle(dir.path());
    let lines: Vec<_> = (0..24)
        .map(|n| (6 + 4 * n as u64, line(&db, "talk0", 6 + 4 * n)))
        .collect();
    let done: Mutex<BTreeSet<u64>> = Mutex::default();
    std::thread::scope(|scope| {
        for writer in 0..4 {
            let (db, done, lines) = (&db, &done, &lines);
            scope.spawn(move || {
                let name = format!("talk{}", writer + 1);
                for (seq, source) in lines.iter().skip(writer).step_by(4) {
                    withdraw(db, &name, source.clone());
                    age(&db.path(&key(&name)));
                    done.lock().unwrap().insert(*seq);
                }
            });
            scope.spawn(move || {
                while done.lock().unwrap().len() < lines.len() {
                    let before = done.lock().unwrap().clone();
                    let seen = db.entries(&key("talk0")).unwrap().withdrawn;
                    assert!(seen.is_superset(&before), "{before:?} in {seen:?}");
                }
            });
        }
    });
    assert_eq!(db.entries(&key("talk0")).unwrap().withdrawn.len(), 24);
}
