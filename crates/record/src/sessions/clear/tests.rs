// SPDX-License-Identifier: AGPL-3.0-only
//! A deletion reports success only when no copy holds the words.
use super::*;
use crate::sessions::probe::{Probe, Step};
use proptest::prelude::*;
use psys_types::{Answer, How, Stop};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use crate::store::{self, OLD, create, exchange, key};

fn holders(root: &std::path::Path) -> usize {
    let mut found = 0;
    for entry in std::fs::read_dir(root).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found += holders(&path);
        } else {
            let bytes = std::fs::read(path).unwrap();
            found += usize::from(String::from_utf8_lossy(&bytes).contains(OLD));
        }
    }
    found
}

/// A conversation of its own, whose tool looked the words up.
async fn quote(db: &Sessions, name: &str, ask: u64) {
    let mut session = create(db, key(name)).await;
    exchange(&mut session, "what was it", "let me look", None).await;
    let call = Block::Call {
        id: "call".into(),
        item_id: None,
        tool: "look_back".into(),
        args: Json("{}".into()),
    };
    let entries = [
        Entry::Answer {
            request: 90,
            attempt: 1,
            answer: Answer {
                blocks: vec![call],
                end: Some(Stop::Calls),
                native_stop: None,
            },
        },
        Entry::ToolResult {
            id: "call".into(),
            text: OLD.into(),
            view: 0..OLD.len(),
            how: How::Done,
            from: vec![crate::past::source_of(&key("main"), &[], ask, 0, 1)],
            gaps: Vec::new(),
            repeats: Vec::new(),
            files: Vec::new(),
        },
    ];
    for entry in entries {
        session.record(entry).await.unwrap();
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(16))]

    /// Each fork copies the first conversation or an earlier fork, others quote
    /// it, and the words are deleted from any fork. Every single failure is tried
    /// in turn.
    #[test]
    fn one_failure_never_leaves_a_copy_behind_a_success(
        forks in prop::collection::vec(any::<prop::sample::Index>(), 0..4),
        quotes in 0usize..3,
        from in any::<prop::sample::Index>(),
        broken in any::<bool>(),
    ) {
        let run = tokio::runtime::Builder::new_current_thread().build().unwrap();
        for fails in 0.. {
            let dir = tempfile::tempdir().unwrap();
            // The access of this number breaks once, as a disk or a connection can.
            let steps = Arc::new([AtomicUsize::new(0), AtomicUsize::new(usize::MAX)]);
            let counted = steps.clone();
            let journals = Probe::new(dir.path(), move |_| {
                match counted[0].fetch_add(1, Relaxed) == counted[1].load(Relaxed) {
                    true => Err(StoreError::Unsure("not now".into())),
                    false => Ok(()),
                }
            });
            let db = Sessions::with_journals(dir.path(), journals);
            let mut names = vec!["main".to_owned()];
            let (ask, answer) = run.block_on(async {
                let mut session = create(&db, key("main")).await;
                let (ask, answer) = exchange(&mut session, OLD, "It is violet.", None).await;
                drop(session);
                for (at, of) in forks.iter().enumerate() {
                    let to = format!("fork{at}");
                    let of = key(&names[of.index(names.len())]);
                    db.fork(&of, answer + 1, &to).await.unwrap();
                    names.push(to);
                }
                for at in 0..quotes {
                    quote(&db, &format!("{}quote", ["a", "z"][at]), ask).await;
                }
                (ask, answer)
            });
            prop_assert_eq!(holders(dir.path()), names.len() + quotes);
            if broken {
                // Nobody can read this one, so it stands in nobody's way.
                let bad = key("bad");
                let path = crate::file::folder::path(dir.path(), &bad);
                std::fs::write(path, "broken\nlines\n").unwrap();
            }
            let asked = key(&names[from.index(names.len())]);
            steps[0].store(0, Relaxed);
            steps[1].store(fails, Relaxed);
            match db.clear(&asked, &[ask, answer]) {
                Ok(cleared) => {
                    prop_assert_eq!(cleared, [ask, answer]);
                    prop_assert_eq!(holders(dir.path()), 0, "call {} failed unheard", fails);
                }
                Err(cause) => {
                    prop_assert_eq!(cause, StoreError::Unsure("not now".into()));
                    // Asking again finishes the rest.
                    prop_assert_eq!(db.clear(&asked, &[ask, answer]).unwrap(), [ask, answer]);
                    prop_assert_eq!(holders(dir.path()), 0);
                }
            }
            if steps[0].load(Relaxed) <= fails {
                break;
            }
        }
    }

    /// Whoever asks for a deletion hears of every conversation that could still
    /// hold the words, and a list marks each one that nobody can read.
    #[test]
    fn a_conversation_that_cannot_be_read_is_always_reported(
        states in prop::collection::vec(0u8..3, 1..6),
    ) {
        let run = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let name = |at: usize| format!("talk{at}");
        let away: Arc<Mutex<HashSet<String>>> = Arc::default();
        let hidden = away.clone();
        let journals = Probe::new(dir.path(), move |step| match step {
            Step::First(key) | Step::Lines(key) if hidden.lock().unwrap().contains(&key.name) => {
                Err(StoreError::Unsure("not now".into()))
            }
            _ => Ok(()),
        });
        let db = Sessions::with_journals(dir.path(), journals);
        let (ask, answer) = run.block_on(async {
            let mut session = create(&db, key("main")).await;
            let said = exchange(&mut session, OLD, "It is violet.", None).await;
            for at in 0..states.len() {
                quote(&db, &name(at), said.0).await;
            }
            said
        });
        let mut unread = BTreeSet::new();
        for (at, state) in states.iter().enumerate() {
            match state {
                1 => drop(away.lock().unwrap().insert(name(at))),
                2 => {
                    let path = crate::file::folder::path(dir.path(), &key(&name(at)));
                    std::fs::write(path, "broken\nlines\n").unwrap();
                }
                _ => continue,
            }
            unread.insert(name(at));
        }
        let damaged = |info: SessionInfo| info.damaged.then_some(info.key.name);
        let listed = db.list(&store::owner()).unwrap().into_iter().filter_map(damaged);
        prop_assert_eq!(listed.collect::<BTreeSet<_>>(), unread.clone());
        let shown = db.overview(&store::owner()).unwrap().into_iter();
        let shown = shown.filter_map(|one| damaged(one.info)).collect::<BTreeSet<_>>();
        prop_assert_eq!(shown, unread);
        let asked = db.clear(&key("main"), &[ask, answer]);
        if states.contains(&1) {
            prop_assert_eq!(asked, Err(StoreError::Unsure("not now".into())));
            away.lock().unwrap().clear();
        } else {
            prop_assert_eq!(asked, Ok(vec![ask, answer]));
        }
        prop_assert_eq!(db.clear(&key("main"), &[ask, answer]), Ok(vec![ask, answer]));
        prop_assert_eq!(holders(dir.path()), 0);
    }

    /// Any parts, deleted in any order and any number of times, end as if they
    /// went at once, and no number that a memory names goes missing.
    #[test]
    fn a_repeated_deletion_of_any_answer_changes_nothing_more(
        answers in prop::collection::vec(prop::collection::vec(0u8..5, 1..5), 1..4),
        asked in prop::collection::vec(any::<prop::sample::Index>(), 0..5),
    ) {
        let run = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let dirs = [(); 2].map(|()| tempfile::tempdir().unwrap());
        let [at_once, bit_by_bit] = dirs.each_ref().map(|dir| Sessions::at(dir.path()));
        let main = key("main");
        let mut seqs = vec![];
        for db in [&at_once, &bit_by_bit] {
            seqs = run.block_on(async {
                let mut session = create(db, main.clone()).await;
                let mut seqs = vec![];
                for (n, kinds) in answers.iter().enumerate() {
                    let answer = Answer {
                        blocks: kinds.iter().map(|kind| part(*kind)).collect(),
                        end: Some(Stop::Done),
                        native_stop: None,
                    };
                    let entry = Entry::Answer { request: n as u64, attempt: 1, answer };
                    seqs.push(session.record_at(At(5), entry).await.unwrap().seq);
                }
                seqs
            });
        }
        let parts = |db: &Sessions| -> Vec<usize> {
            let items = db.trace(&main).unwrap().items.into_iter();
            items.filter_map(|item| match item.event {
                Entry::Answer { answer, .. } => Some(answer.blocks.len()),
                _ => None,
            }).collect()
        };
        let before = parts(&at_once);
        at_once.clear(&main, &seqs).unwrap();
        for one in asked {
            let seq = seqs[one.index(seqs.len())];
            prop_assert_eq!(bit_by_bit.clear(&main, &[seq]), Ok(vec![seq]));
        }
        for _ in 0..2 {
            prop_assert_eq!(bit_by_bit.clear(&main, &seqs), Ok(seqs.clone()));
            prop_assert_eq!(bit_by_bit.recorded(&main), at_once.recorded(&main));
        }
        for (before, after) in before.into_iter().zip(parts(&bit_by_bit)) {
            prop_assert!(after >= before, "{} parts became {}", before, after);
        }
    }
}

/// A block that shows one line, none, or several.
fn part(kind: u8) -> Block {
    let raw = match kind {
        0 => return Block::Text("violet".into()),
        1 => serde_json::json!({"type":"reasoning"}),
        lines => {
            let line = serde_json::json!({"type":"output_text","text":"violet"});
            let content = vec![line; usize::from(lines) - 1];
            serde_json::json!({"type":"message","role":"assistant","content":content})
        }
    };
    Block::Opaque {
        provider: psys_types::Format::Responses.name().into(),
        model: "fixture".into(),
        raw: Json(raw.to_string()),
    }
}

#[test]
fn a_deleted_answer_keeps_as_many_parts_as_a_memory_could_name() {
    let message = serde_json::json!({"type":"message","role":"assistant","content":[
        {"type":"output_text","text":"one"},{"type":"output_text","text":"two"}]});
    let opaque = |raw: serde_json::Value| Block::Opaque {
        provider: psys_types::Format::Responses.name().into(),
        model: "fixture".into(),
        raw: Json(raw.to_string()),
    };
    let mut event = Entry::Answer {
        request: 1,
        attempt: 1,
        answer: Answer {
            blocks: vec![
                opaque(serde_json::json!({"type":"reasoning"})),
                opaque(message),
                Block::Text("three".into()),
            ],
            end: Some(Stop::Done),
            native_stop: None,
        },
    };
    for _ in 0..2 {
        assert!(blank(&mut event, WITHDRAWN));
        let Entry::Answer { answer, .. } = &event else {
            unreachable!()
        };
        assert_eq!(answer.blocks, vec![Block::Text(WITHDRAWN.into()); 4]);
    }
}
