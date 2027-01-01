// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::children::Children;
use psys_types::{events::Event, *};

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
fn later_answer_can_start_first_and_settle_on_either_side_of_a_late_result() {
    let root = Sandbox::new();
    let g = grant(&root.0);
    let mut items = deferred(&g, &["a"], true);
    let mut next = calls(&["b"]);
    let Entry::Answer { request, .. } = &mut next else {
        unreachable!()
    };
    *request = 2;
    push(&mut items, next);
    push(&mut items, Entry::ChildStarted(start("b", g.clone())));
    pending(&items, &["b"]);
    push(&mut items, Entry::ChildStarted(start("a", g.clone())));
    pending(&items, &["b", "a"]);
    for (first, last) in [("a", "b"), ("b", "a")] {
        let mut branch = items.clone();
        push(&mut branch, settled(first));
        pending(&branch, &[last]);
        reject(&branch, Entry::ChildStarted(start(first, g.clone())));
        push(&mut branch, settled(last));
        pending(&branch, &[]);
        push(&mut branch, calls(&["c"]));
        pending(&branch, &[]);
    }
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
            from: vec![],
            gaps: Vec::new(),
            repeats: Vec::new(),
            files: Vec::new(),
        },
    );
    pending(&items, &[]);
    reject(&items, Entry::ChildStarted(start("a", g.clone())));
    push(&mut items, calls(&["a"]));
    push(&mut items, Entry::ChildStarted(start("a", g)));
    pending(&items, &["a"]);
}

#[test]
fn deferred_delegates_can_start_and_finish_in_either_order() {
    let root = Sandbox::new();
    let g = grant(&root.0);
    let mut items = deferred(&g, &["z", "a"], true);
    let first = Entry::ChildStarted(start("z", g.clone()));
    let second = Entry::ChildStarted(start("a", g));
    let mut reversed = items.clone();
    push(&mut reversed, second.clone());
    push(&mut reversed, first.clone());
    pending(&reversed, &["a", "z"]);
    push(&mut reversed, settled("z"));
    pending(&reversed, &["a"]);
    push(&mut reversed, settled("a"));
    pending(&reversed, &[]);

    push(&mut items, first);
    push(&mut items, second);
    pending(&items, &["z", "a"]);
    push(&mut items, settled("a"));
    pending(&items, &["z"]);
    push(&mut items, settled("z"));
    pending(&items, &[]);
}

#[test]
fn reverse_starts_still_advance_in_provider_order() {
    let root = Sandbox::new();
    let g = grant(&root.0);
    let mut items = vec![];
    push(&mut items, opening("p", g.clone(), None));
    push(&mut items, calls(&["z", "a", "b"]));
    let mut book = Children::replay(&key("p"), RUN, &items).unwrap();
    let mut append = |event| {
        push(&mut items, event);
        Ok(items.last().unwrap().clone())
    };
    for id in ["b", "a", "z"] {
        book.start(start(id, g.clone()), &mut append).unwrap();
    }
    book.advance(append).unwrap();
    let slots: Vec<_> = items
        .iter()
        .filter_map(|item| match &item.event {
            Entry::Pending { id } => Some(id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(slots, ["z", "a", "b"]);
    pending(&items, &["b", "a", "z"]);
    for id in ["b", "a", "z"] {
        push(&mut items, settled(id));
    }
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
            from: vec![],
            gaps: Vec::new(),
            repeats: Vec::new(),
            files: Vec::new(),
        },
    );
    push(&mut items, settled("a"));
    push(&mut items, calls(&["a"]));
    pending(&items, &[]);
}

#[test]
fn a_program_is_no_worker_and_cannot_be_continued() {
    use crate::children::receipt::{WorkerReceipt, find};
    let root = Sandbox::new();
    for (tool, workers) in [("delegate", 1), (crate::CODE_TOOL, 0)] {
        let mut items = vec![];
        push(&mut items, opening("p", grant(&root.0), None));
        let mut answer = calls(&["a"]);
        let Entry::Answer { answer: said, .. } = &mut answer else {
            unreachable!()
        };
        let Some(Block::Call { tool: called, .. }) = said.blocks.first_mut() else {
            unreachable!()
        };
        *called = tool.into();
        push(&mut items, answer);
        let start = start("a", grant(&root.0));
        let session = start.child.name.clone();
        push(&mut items, Entry::ChildStarted(start));
        push(&mut items, settled("a"));
        assert_eq!(WorkerReceipt::started(&items).count(), workers);
        assert_eq!(find(&items, &session).len(), workers);
    }
}
