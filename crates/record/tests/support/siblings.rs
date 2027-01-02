// SPDX-License-Identifier: AGPL-3.0-only
//! One conversation is read beside the others of its owner. What was kept of them from
//! before must never show. Every place for journals runs this.
use super::cases::Source;
use super::store::{create, exchange, key, open, owner};
use psys_outlets::store::Arrival;
use psys_session_journal::{Session, SessionStore, Sessions};
use psys_types::*;

/// What a test does to a journal behind the back of every reader.
pub enum Blow {
    Remove,
    Damage,
}

/// Everything that consults other journals, also for a conversation that is gone.
pub fn beside(db: &Sessions, names: &[String]) -> Vec<String> {
    let mut seen: Vec<_> = names
        .iter()
        .map(|name| {
            let key = key(name);
            let (whole, own) = (db.entries(&key), db.current(&key));
            format!("{name}: {whole:?}\n{own:?}\n{:?}", db.history(&key))
        })
        .collect();
    let (owner, plugs) = (owner(), ["moirai", "context"]);
    seen.push(format!("{:?}", db.ended_exchanges(&owner)));
    seen.push(format!("{:?}", db.world_exchanges(&owner)));
    seen.push(format!("{:?}", db.delivered_notes(&owner, &plugs[..1])));
    seen.push(format!("{:?}", db.delivered_notes(&owner, &plugs)));
    seen.push(format!("{:?}", db.overview(&owner)));
    seen
}

async fn resume(db: &Sessions, name: &str, run: u64) -> Session<SessionStore> {
    open(db.resume(&key(name)).unwrap(), key(name), run)
        .await
        .unwrap()
}

/// Say, withdraw, erase, delete, note, fork, damage and remove in any order. `check` gets
/// every name so far after each step, and `settle` makes the writes look old.
pub async fn any_changes(
    db: &Sessions,
    from: &mut Source,
    settle: impl Fn(),
    blow: impl AsyncFn(&SessionKey, Blow),
    check: impl Fn(&[String]),
) {
    let mut names = vec!["talk0".to_owned(), "talk1".to_owned()];
    for name in &names {
        let mut session = create(db, key(name)).await;
        exchange(&mut session, "the first words", "a reply", None).await;
    }
    let mut readable = names.clone();
    for step in 0..4 + from.pick(8) as u64 {
        if from.pick(4) > 0 {
            settle();
        }
        check(&names);
        if readable.is_empty() {
            return;
        }
        let at = from.pick(readable.len());
        let name = readable[at].clone();
        // Any line of any readable conversation, also an inherited one.
        let other = key(&readable[from.pick(readable.len())]);
        let trace = db.trace(&other).unwrap();
        let item = &trace.items[from.pick(trace.items.len())];
        let source = trace.source(item, 0);
        match from.pick(9) {
            0 | 1 => {
                let arrival = Arrival {
                    world_required: None,
                    world_exchange: from.pick(2) == 1,
                };
                let mut session = resume(db, &name, step + 2).await.with_arrival(arrival);
                let said = format!("words of step {step}");
                exchange(&mut session, &said, "another reply", None).await;
            }
            2 | 3 => {
                let mut session = resume(db, &name, step + 2).await;
                session.record(Entry::Withdrawn { source }).await.unwrap();
            }
            4 => {
                let mut session = resume(db, &other.name, step + 2).await;
                // It refuses beside a damaged journal, where a copy could stay.
                let _ = session.purge_withdrawals(&[source]).await;
            }
            5 => {
                db.clear(&other, &[item.seq]).unwrap();
            }
            6 => {
                let note = Note {
                    text: format!("a note of step {step}"),
                    from: vec![source],
                    seen: from.one(&[Seen::Everyone, Seen::ModelOnly]),
                };
                let plug = from.one(&["moirai", "context", "other"]);
                let mut session = resume(db, &name, step + 2).await;
                let note = Entry::Note(plug.into(), note);
                session.record(note).await.unwrap();
            }
            7 => {
                let ends = trace.items.iter();
                let ends = ends.filter(|item| matches!(item.event, Entry::Ended { .. }));
                let ends: Vec<_> = ends.map(|item| item.seq).collect();
                let to = format!("talk{}", names.len());
                db.fork(&other, from.one(&ends), &to).await.unwrap();
                readable.push(to.clone());
                names.push(to);
            }
            _ => {
                let how = match from.pick(2) {
                    0 => Blow::Remove,
                    _ => Blow::Damage,
                };
                readable.remove(at);
                blow(&key(&name), how).await;
            }
        }
        check(&names);
        // The same again, now that the last step was read.
        check(&names);
    }
}

/// Somebody else deletes messages of an open conversation between its turns. Its next
/// request is made from what it holds then.
pub async fn deleted_while_open(db: &Sessions, from: &mut Source) {
    let mut session = create(db, key("open")).await;
    let mut said: Vec<(u64, String, bool)> = vec![];
    for turn in 0..2 + from.pick(6) {
        let (ask, answer) = (format!("question <{turn}>"), format!("reply <{turn}>"));
        let (first, second) = exchange(&mut session, &ask, &answer, None).await;
        said.extend([(first, ask, true), (second, answer, true)]);
        let gone: Vec<_> = (0..from.pick(3)).map(|_| from.pick(said.len())).collect();
        let seqs: Vec<_> = gone.iter().map(|at| said[*at].0).collect();
        db.clear(&key("open"), &seqs).unwrap();
        gone.into_iter().for_each(|at| said[at].2 = false);
        session.take_edits().await.unwrap();
        let held = format!("{:?}", session.items().unwrap());
        for (seq, text, stays) in &said {
            assert_eq!(held.contains(text), *stays, "{text} in line {seq}");
        }
    }
}
