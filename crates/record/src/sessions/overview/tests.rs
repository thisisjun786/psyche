// SPDX-License-Identifier: AGPL-3.0-only
//! The single pass against the plain way: ask `entries` once per session.
use super::*;
use proptest::{collection::vec, option, prelude::*};
use serde_json::json;
use std::sync::atomic::{AtomicU64, Ordering};

fn owner() -> Owner {
    Owner::new("desk", "user", "agent").unwrap()
}

fn key(name: &str) -> SessionKey {
    SessionKey {
        owner: owner(),
        name: name.into(),
    }
}

/// The last one never has a journal.
const NAMES: [&str; 5] = ["a", "b", "c", "d", "gone"];
const LINES: [&str; 6] = [
    "saffron",
    "",
    " \n\t\n",
    "\n  second line \nthird",
    "same words",
    "긴 줄 0123456789012345678901234567890123456789012345678901234567890123456789012345678901234567890123456789",
];

#[derive(Clone, Debug)]
enum Turn {
    Words(usize),
    Used,
    Changed,
    End,
    /// Withdraw the line with this number in that session.
    Withdraw(usize, u64),
    Delegate(usize),
    Gap,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Damage {
    None,
    Torn,
    Unreadable,
}

#[derive(Clone, Debug)]
struct Written {
    delegated: bool,
    copied: Vec<(u64, usize)>,
    turns: Vec<Turn>,
    split: usize,
    damage: Damage,
    title: Option<&'static str>,
}

fn turn() -> impl Strategy<Value = Turn> {
    prop_oneof![
        4 => (0..LINES.len()).prop_map(Turn::Words),
        1 => Just(Turn::Used),
        1 => Just(Turn::Changed),
        1 => Just(Turn::End),
        3 => (0..NAMES.len(), 2_u64..8).prop_map(|(name, seq)| Turn::Withdraw(name, seq)),
        1 => (0..NAMES.len()).prop_map(Turn::Delegate),
        1 => Just(Turn::Gap),
    ]
}

fn written() -> impl Strategy<Value = Written> {
    (
        prop::bool::weighted(0.15),
        vec((1_u64..5, 0..NAMES.len()), 0..3),
        vec(turn(), 0..9),
        1_usize..4,
        prop_oneof![
            6 => Just(Damage::None),
            1 => Just(Damage::Torn),
            1 => Just(Damage::Unreadable),
        ],
        option::of(Just("title")),
    )
        .prop_map(|(delegated, copied, turns, split, damage, title)| Written {
            delegated,
            copied,
            turns,
            split,
            damage,
            title,
        })
}

fn grant(folder: &str) -> ChildGrant {
    ChildGrant {
        tools: vec![],
        folder: folder.into(),
        limits: Limits {
            turns: 1,
            retries: 1,
            deaths: 1,
            all_deaths: 1,
            ms: 100,
        },
    }
}

fn receipt() -> Entry {
    Entry::Used(Box::new(Receipt {
        request: 8,
        attempt: 2,
        model: "asked".into(),
        actual_model: None,
        format: Format::Messages,
        sent_ms: 1,
        first_piece_ms: None,
        ended_ms: 9,
        plain: Some(3),
        read: None,
        written: None,
        output: None,
        account: None,
        front: [4; 32],
        front_len: 9,
        reset: None,
        rejected: false,
        miss_reason: None,
        cost_usd: None,
        http_status: None,
        retry_after_ms: None,
        route: None,
    }))
}

fn line(name: &str, seq: u64) -> SourceRef {
    let id = crate::identity(&key(name)).to_string();
    line_source(&id, seq, 0, 1)
}

/// The journal lines, as an older or interrupted process may have left them:
/// no sweep has carried a withdrawal to the other sessions.
fn lines(name: &str, plan: &Written) -> Vec<Json> {
    let folder = format!("/work/{name}");
    let parent = plan.delegated.then(|| ChildFirst {
        call_id: "call".into(),
        parent: key("parent"),
        grant: grant(&folder),
    });
    let opening = Opening {
        affinity: key(name),
        format: Format::Messages,
        model: "model".into(),
        effort: String::new(),
        thinking: None,
        max_output: 10,
        lane: Lane("lane".into()),
        fixed: String::new(),
        tail: String::new(),
        tools: vec![],
        shape: None,
        parent,
        grant: grant(&folder),
    };
    let mut events = vec![Some(Entry::Opened(Box::new(opening)))];
    for (at, turn) in plan.turns.iter().enumerate() {
        match turn {
            Turn::Words(text) => events.push(Some(Entry::Words(Message {
                id: MessageId(at as u64 + 1),
                text: LINES[*text].into(),
                delivery: Delivery::Immediate,
                files: vec![],
                speaker: None,
            }))),
            Turn::Used => events.push(Some(receipt())),
            Turn::Changed => events.push(Some(Entry::ModelChanged {
                model: "other".into(),
                format: Format::Responses,
                effort: "high".into(),
                thinking: None,
                reason: "asked".into(),
            })),
            Turn::End => events.push(Some(Entry::Ended {
                why: format!("end {at}"),
                answer: None,
            })),
            Turn::Withdraw(other, seq) => events.push(Some(Entry::Withdrawn {
                source: line(NAMES[*other], *seq),
            })),
            Turn::Delegate(other) => {
                let id = format!("call {at}");
                events.push(Some(Entry::Answer {
                    request: 1,
                    attempt: 1,
                    answer: Answer {
                        blocks: vec![
                            Block::Text("on it".into()),
                            Block::Call {
                                id: id.clone(),
                                tool: "delegate".into(),
                                args: Json("{}".into()),
                                item_id: None,
                            },
                        ],
                        end: Some(Stop::Calls),
                        native_stop: Some("tool_use".into()),
                    },
                }));
                events.push(Some(Entry::ChildStarted(ChildStarted {
                    route: None,
                    call_id: id.clone(),
                    child: key(NAMES[*other]),
                    grant: grant(&folder),
                    carry: None,
                    brief: None,
                })));
                events.push(Some(Entry::ChildSettled(ChildSettled {
                    call_id: id,
                    how: ChildHow::Done,
                    result: "found it".into(),
                })));
            }
            Turn::Gap => events.push(None),
        }
    }
    let count = events.len() as u64;
    let run = |seq: u64| RunId(1 + seq / 5);
    let mut lines: Vec<_> = (1..)
        .zip(events)
        .map(|(seq, event)| match event {
            None => json!({"note": "raw"}),
            Some(event) => json!({"item": crate::codec::encode(&Item {
                seq,
                revision: 1,
                at: At(seq * 10),
                run: run(seq),
                event,
            }).unwrap()}),
        })
        .collect();
    let mut origins = Vec::new();
    let mut end = 0;
    for (more, other) in &plan.copied {
        end += more;
        if end <= count {
            origins.push(json!([end, NAMES[*other]]));
        }
    }
    if !origins.is_empty() {
        lines[0]["origins"] = json!(origins);
    }
    lines.into_iter().map(|l| Json(l.to_string())).collect()
}

struct Folder(PathBuf);
impl Drop for Folder {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn save(plans: &[Written]) -> (Folder, Sessions) {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let next = NEXT.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!("overview-{}-{next}", std::process::id()));
    let db = Sessions::at(&root);
    fs::create_dir_all(root.join(owner_id(&owner()))).unwrap();
    for (name, plan) in NAMES.iter().zip(plans) {
        let key = key(name);
        let lines = lines(name, plan);
        let mut bytes = Vec::new();
        for (at, batch) in lines.chunks(plan.split).enumerate() {
            let after = (at * plan.split) as u64;
            bytes.extend(crate::file::encode_batch(&key, after, batch).unwrap());
        }
        match plan.damage {
            Damage::None => {}
            Damage::Torn => bytes.extend(b"{\"v\":1,\"seq\""),
            Damage::Unreadable => bytes.extend(b"broken\nlines\n"),
        }
        let path = db.path(&key);
        fs::write(&path, bytes).unwrap();
        if let Some(title) = plan.title {
            fs::write(path.with_extension("title"), title).unwrap();
        }
    }
    (Folder(root), db)
}

/// What the session list did before the single pass existed.
fn oracle(db: &Sessions) -> Vec<Overview> {
    let mut hidden = HashSet::new();
    let mut found = HashMap::new();
    let rows = db.list(&owner()).unwrap();
    for info in &rows {
        let Ok(entries) = db.entries(&info.key) else {
            continue;
        };
        let folder = match entries.items.first().map(|item| &item.event) {
            Some(Entry::Opened(opening)) => {
                if opening.parent.is_some() {
                    hidden.insert(info.key.name.clone());
                }
                Some(opening.grant.folder.clone())
            }
            _ => None,
        };
        let about = entries.items.iter().find_map(|item| match &item.event {
            Entry::Words(m) if !entries.withdrawn.contains(&item.seq) => m
                .text
                .lines()
                .map(str::trim)
                .find(|line| !line.is_empty())
                .map(|line| line.chars().take(100).collect::<String>()),
            _ => None,
        });
        found.insert(info.key.name.clone(), (folder, about));
        for item in entries.items {
            if let Entry::ChildStarted(start) = item.event {
                hidden.insert(start.child.name);
            }
        }
    }
    rows.into_iter()
        .filter(|info| !hidden.contains(&info.key.name))
        .map(|info| {
            let (folder, about) = found.remove(&info.key.name).unwrap_or_default();
            Overview {
                info,
                folder,
                about,
            }
        })
        .collect()
}

/// Everything a caller of `current` may rely on, whatever other sessions
/// withdrew: settings, usage, family ties, calls and the place of each line.
fn facts(entries: Entries) -> impl PartialEq + std::fmt::Debug {
    let items = entries.items.into_iter().map(|item| {
        let place = (item.seq, item.revision, item.at, item.run);
        let kind = std::mem::discriminant(&item.event);
        let kept = match item.event {
            Entry::Answer { answer, .. } => {
                let calls = answer.blocks.into_iter();
                let calls = calls.filter(|block| matches!(block, Block::Call { .. }));
                format!(
                    "{:?}",
                    (answer.end, answer.native_stop, calls.collect::<Vec<_>>())
                )
            }
            Entry::ChildSettled(end) => format!("{:?}", (end.call_id, end.how)),
            Entry::Words(words) => format!("{:?}", words.id),
            event @ (Entry::Opened(_)
            | Entry::Used(_)
            | Entry::ChildStarted(_)
            | Entry::ModelChanged { .. }) => format!("{event:?}"),
            _ => String::new(),
        };
        (place, kind, kept)
    });
    (
        items.collect::<Vec<_>>(),
        entries.origins,
        entries.utc_offsets,
    )
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn one_pass_agrees_with_asking_each_session(plans in vec(written(), 0..5)) {
        let (_folder, db) = save(&plans);
        prop_assert_eq!(db.overview(&owner()).unwrap(), oracle(&db));
    }

    #[test]
    fn the_first_batch_names_the_folder_of_every_readable_session(
        plans in vec(written(), 1..5),
    ) {
        let (_folder, db) = save(&plans);
        for key in db.keys(&owner()).unwrap() {
            let Ok(items) = db.items(&key) else { continue };
            let folder = match items.into_iter().next().map(|item| item.event) {
                Some(Entry::Opened(opening)) => Some(opening.grant.folder),
                _ => None,
            };
            prop_assert_eq!(db.folder(&key).unwrap(), folder);
        }
    }

    #[test]
    fn a_withdrawal_elsewhere_changes_no_fact_that_current_serves(
        plans in vec(written(), 1..5),
    ) {
        let (_folder, db) = save(&plans);
        for key in db.keys(&owner()).unwrap() {
            match (db.current(&key), db.entries(&key)) {
                (Ok(current), Ok(entries)) => {
                    prop_assert_eq!(facts(current), facts(entries));
                }
                (current, entries) => prop_assert_eq!(current.err(), entries.err()),
            }
        }
    }

    /// The other side of the last one: whoever shows words has to ask
    /// `entries`, which knows every readable withdrawal.
    #[test]
    fn no_withdrawn_line_is_ever_shown(plans in vec(written(), 1..5)) {
        let (_folder, db) = save(&plans);
        let mut fallen = HashSet::new();
        for key in db.keys(&owner()).unwrap() {
            fallen.extend(db.items(&key).iter().flat_map(|items| withdrawals(items)));
        }
        for key in db.keys(&owner()).unwrap() {
            let Ok(entries) = db.entries(&key) else { continue };
            for item in &entries.items {
                let Entry::Words(words) = &item.event else { continue };
                let at = entries.origins.partition_point(|(end, _)| *end < item.seq);
                let origin = entries.origins.get(at).map_or(&key, |(_, origin)| origin);
                if fallen.contains(&line(&origin.name, item.seq)) {
                    prop_assert!(words.text.is_empty());
                    prop_assert!(entries.withdrawn.contains(&item.seq));
                }
            }
        }
    }
}

#[test]
fn a_withdrawal_in_another_session_hides_the_line_before_any_sweep() {
    let plan = |turns| Written {
        delegated: false,
        copied: vec![],
        turns,
        split: 1,
        damage: Damage::None,
        title: None,
    };
    let (_folder, db) = save(&[
        plan(vec![Turn::Words(0), Turn::Words(3)]),
        plan(vec![Turn::Withdraw(0, 2)]),
    ]);
    let about: Vec<_> = db.overview(&owner()).unwrap();
    assert_eq!(about[0].about.as_deref(), Some("second line"));
    // `current` may still hold the words, so it must not feed a screen.
    assert!(db.entries(&key("a")).unwrap().withdrawn.contains(&2));
    assert!(db.current(&key("a")).unwrap().withdrawn.is_empty());
}

#[test]
fn damage_behind_the_first_batch_does_not_hide_the_folder() {
    let plan = Written {
        delegated: false,
        copied: vec![],
        turns: vec![Turn::Words(0)],
        split: 1,
        damage: Damage::Unreadable,
        title: None,
    };
    let (_folder, db) = save(&[plan]);
    assert!(db.items(&key("a")).is_err());
    assert_eq!(db.folder(&key("a")).unwrap().as_deref(), Some("/work/a"));
    fs::write(db.path(&key("a")), b"broken\n").unwrap();
    assert!(db.folder(&key("a")).is_err());
    fs::write(db.path(&key("a")), b"").unwrap();
    assert_eq!(db.folder(&key("a")).unwrap(), None);
}
