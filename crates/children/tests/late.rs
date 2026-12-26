// SPDX-License-Identifier: MIT
mod common;
use common::*;
use psyche_children::Children;
use psyche_types::{events::Event, *};

fn push(items: &mut Vec<Item>, event: Entry) {
    items.push(Item {
        seq: items.len() as u64 + 1,
        revision: 1,
        run: RUN,
        at: At(0),
        event,
    });
}

fn deferred(grant: &ChildGrant, ids: &[&str], yes: bool) -> Vec<Item> {
    let mut items = vec![];
    push(&mut items, opening("p", grant.clone(), None));
    push(&mut items, calls(ids));
    for (index, &id) in ids.iter().enumerate() {
        push(
            &mut items,
            Entry::Question {
                why: QuestionWhy::Permission,
                id: QuestionId(index as u64 + 1),
                call_id: id.into(),
                call: Call {
                    act: Act {
                        id: index as u64,
                        rev: 0,
                        kind: Kind::Child,
                    },
                    tool: format!("review_{id}"),
                    args: "{}".into(),
                },
            },
        );
        push(&mut items, Entry::Pending { id: id.into() });
    }
    for id in 1..=ids.len() as u64 {
        push(
            &mut items,
            Entry::QuestionClosed {
                id: QuestionId(id),
                yes,
            },
        );
    }
    items
}

fn settled(id: &str) -> Entry {
    Entry::ChildSettled(ChildSettled {
        call_id: id.into(),
        how: ChildHow::Done,
        result: format!("review {id}"),
    })
}

fn pending(items: &[Item], expected: &[&str]) {
    let book = Children::replay(&key("p"), RUN, items).unwrap();
    let ids: Vec<_> = book.pending().map(|s| s.call_id.as_str()).collect();
    assert_eq!(ids, expected);
}

fn reject(items: &[Item], event: Entry) {
    Children::replay(&key("p"), RUN, items).unwrap();
    let mut invalid = items.to_vec();
    push(&mut invalid, event);
    assert!(Children::replay(&key("p"), RUN, &invalid).is_err());
}

#[test]
fn pending_call_can_start_and_settle_with_the_next_answer_open() {
    let root = Sandbox::new();
    let g = grant(&root.0);
    let mut items = deferred(&g, &["a"], true);
    let mut next = calls(&["b"]);
    let Entry::Answer { request, .. } = &mut next else {
        unreachable!()
    };
    *request = 2;
    push(&mut items, next);
    pending(&items, &[]);
    push(&mut items, Entry::ChildStarted(start("a", g.clone())));
    pending(&items, &["a"]);
    push(&mut items, settled("a"));
    push(&mut items, Entry::ChildStarted(start("b", g)));
    pending(&items, &["b"]);
    push(&mut items, settled("b"));
    pending(&items, &[]);
}

#[test]
fn late_refusal_closes_the_call_without_starting_a_child() {
    let root = Sandbox::new();
    let g = grant(&root.0);
    let mut items = deferred(&g, &["a"], false);
    push(
        &mut items,
        Entry::LateTool {
            id: "a".into(),
            text: "denied".into(),
            how: How::Blocked,
            view: 0..6,
        },
    );
    pending(&items, &[]);
    reject(&items, Entry::ChildStarted(start("a", g.clone())));
    push(&mut items, calls(&["a"]));
    push(&mut items, Entry::ChildStarted(start("a", g)));
    pending(&items, &["a"]);
}

#[test]
fn deferred_delegates_start_in_call_order_but_can_finish_in_reverse() {
    let root = Sandbox::new();
    let g = grant(&root.0);
    let mut items = deferred(&g, &["z", "a"], true);
    let first = Entry::ChildStarted(start("z", g.clone()));
    let second = Entry::ChildStarted(start("a", g));
    let mut reversed = items.clone();
    push(&mut reversed, second.clone());
    push(&mut reversed, first.clone());
    assert!(Children::replay(&key("p"), RUN, &reversed).is_err());

    push(&mut items, first);
    push(&mut items, second);
    pending(&items, &["z", "a"]);
    push(&mut items, settled("a"));
    pending(&items, &["z"]);
    push(&mut items, settled("z"));
    pending(&items, &[]);
}

#[test]
fn pending_preserves_only_one_start_for_the_recorded_call() {
    let root = Sandbox::new();
    let g = grant(&root.0);
    let mut items = deferred(&g, &["a"], true);
    reject(&items, Entry::ChildStarted(start("missing", g.clone())));
    reject(&items, Entry::Pending { id: "a".into() });
    push(&mut items, Entry::ChildStarted(start("a", g.clone())));
    let mut duplicate = start("a", g);
    duplicate.child = key("fresh");
    reject(&items, Entry::ChildStarted(duplicate.clone()));
    push(&mut items, settled("a"));
    reject(&items, Entry::ChildStarted(duplicate));
    reject(&items, settled("a"));
}

#[test]
fn deferred_start_requires_the_original_running_parent() {
    let root = Sandbox::new();
    let g = grant(&root.0);
    let mut items = deferred(&g, &["a"], true);
    let launch = Entry::ChildStarted(start("a", g));
    let mut foreign = items.clone();
    push(&mut foreign, launch.clone());
    foreign.last_mut().unwrap().run = RunId(2);
    for run in [RUN, RunId(2)] {
        assert!(Children::replay(&key("p"), run, &foreign).is_err());
    }
    push(&mut items, Entry::Loop(Event::Stop));
    reject(&items, launch.clone());
    push(&mut items, launch);
    assert!(Children::replay(&key("p"), RunId(2), &items).is_err());
}

#[test]
fn only_unfilled_slots_block_the_next_answer() {
    let root = Sandbox::new();
    let g = grant(&root.0);
    let mut items = vec![];
    push(&mut items, opening("p", g.clone(), None));
    push(&mut items, calls(&["a", "b"]));
    push(&mut items, Entry::Pending { id: "a".into() });
    reject(&items, calls(&["c"]));
    push(&mut items, Entry::Pending { id: "b".into() });
    reject(&items, calls(&["a"]));
    push(&mut items, Entry::ChildStarted(start("a", g)));
    reject(
        &items,
        Entry::LateTool {
            id: "a".into(),
            how: How::Blocked,
            text: String::new(),
            view: 0..0,
        },
    );
    push(&mut items, settled("a"));
    push(&mut items, calls(&["a"]));
    pending(&items, &[]);
}
