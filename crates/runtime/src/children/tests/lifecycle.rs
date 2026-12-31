// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::children::{Action, Children};
use psys_types::{events::Event, *};
use std::{fs, io, path::Path};

fn item(seq: u64, event: Entry) -> Item {
    Item {
        seq,
        revision: 1,
        run: RUN,
        at: At(0),
        event,
    }
}

fn fixture(grant: &ChildGrant) -> Vec<Item> {
    vec![
        item(1, opening("p", grant.clone(), None)),
        item(2, calls(&["a", "b", "c", "d"])),
    ]
}

fn book(items: &[Item]) -> Children {
    Children::replay(&key("p"), RUN, items).unwrap()
}
fn reject<T>(_: T) -> io::Result<Item> {
    panic!("unexpected write")
}
fn capture(items: &mut Vec<Item>) -> impl FnMut(Entry) -> io::Result<Item> {
    |event| {
        let saved = item(items.len() as u64 + 1, event);
        items.push(saved.clone());
        Ok(saved)
    }
}

fn launch(parent: &mut Vec<Item>, id: &str) -> Vec<Item> {
    let Entry::Opened(open) = &parent[0].event else {
        panic!()
    };
    let start = start(id, open.grant.clone());
    let mut children = book(parent);
    children.start(start.clone(), capture(parent)).unwrap();
    let mut log = vec![];
    let action = children
        .revive(
            id,
            &key(id),
            &[],
            |first| {
                assert_eq!(first, start.first(&key("p")));
                capture(&mut log)(opening(id, first.grant.clone(), Some(first)))
            },
            reject,
        )
        .unwrap();
    assert!(action.notification(&key("p"), &start).is_none());
    assert_eq!(action, Action::Run(start));
    log
}

fn end(log: &mut Vec<Item>, why: &str, text: &str) {
    capture(log)(Entry::Ended {
        why: why.into(),
        answer: Some(text.into()),
    })
    .unwrap();
}

#[test]
fn a_failing_plug_after_the_end_hides_no_result() {
    let g = grant(Path::new("."));
    let mut parent = vec![item(1, opening("p", g, None)), item(2, calls(&["a"]))];
    let mut child = launch(&mut parent, "a");
    book(&parent).advance(capture(&mut parent)).unwrap();
    end(&mut child, "done", "clear");
    let failure = Entry::PlugFailed {
        plug: "audit".into(),
        outlet: "act.uncertain".into(),
        why: "TimedOut".into(),
    };
    capture(&mut child)(failure).unwrap();
    let late = child.clone();
    let action = book(&parent)
        .revive("a", &key("a"), &child, reject, capture(&mut parent))
        .unwrap();
    assert!(
        matches!(action, Action::Delivered(end) if end.how == ChildHow::Done && end.result == "clear")
    );
    // Nothing else may follow an end.
    let mut child = late;
    end(&mut child, "done", "again");
    assert!(
        book(&parent[..parent.len() - 1])
            .revive("a", &key("a"), &child, reject, reject)
            .is_err()
    );
}

#[test]
fn every_projection_checks_the_run_that_owns_the_child() {
    let g = grant(Path::new("."));
    let mut parent = vec![item(1, opening("p", g, None)), item(2, calls(&["a"]))];
    let mut child = launch(&mut parent, "a");
    book(&parent).advance(capture(&mut parent)).unwrap();
    end(&mut child, "unknown", "");
    let mut foreign = Children::replay(&key("p"), RunId(2), &parent).unwrap();
    assert_eq!(foreign.pending().count(), 0);
    assert!(
        foreign
            .revive("a", &key("a"), &child, reject, reject)
            .is_err()
    );
    assert_eq!(book(&parent).pending().count(), 1);
    let mut premature = parent.clone();
    end(&mut premature, "keeps dying", "");
    let mut wrong = parent.clone();
    capture(&mut wrong)(Entry::ChildSettled(ChildSettled {
        call_id: "a".into(),
        how: ChildHow::Unknown,
        result: String::new(),
    }))
    .unwrap();
    wrong.last_mut().unwrap().run = RunId(2);
    for run in [RUN, RunId(2), RunId(3)] {
        assert!(Children::replay(&key("p"), run, &premature).is_err());
        assert!(Children::replay(&key("p"), run, &wrong).is_err());
    }
    let delivered = book(&parent)
        .revive("a", &key("a"), &child, reject, capture(&mut parent))
        .unwrap();
    assert!(matches!(delivered, Action::Delivered(end) if end.how == ChildHow::Unknown));
    end(&mut parent, "keeps dying", "");
    for run in [RUN, RunId(2), RunId(3)] {
        assert_eq!(
            Children::replay(&key("p"), run, &parent)
                .unwrap()
                .pending()
                .count(),
            0
        );
    }
}

#[test]
fn a_reused_id_revives_only_the_new_session() {
    let g = grant(Path::new("."));
    let mut parent = vec![
        item(1, opening("p", g.clone(), None)),
        item(2, calls(&["a"])),
    ];
    let mut first = launch(&mut parent, "a");
    end(&mut first, "done", "old");
    let delivered = book(&parent)
        .revive("a", &key("a"), &first, reject, capture(&mut parent))
        .unwrap();
    assert!(matches!(delivered, Action::Delivered(end) if end.result == "old"));
    capture(&mut parent)(calls(&["a"])).unwrap();
    let mut next = start("a", g.clone());
    next.child = key("fresh");
    let mut children = book(&parent);
    children.start(next.clone(), capture(&mut parent)).unwrap();
    let mut children = book(&parent);
    assert_eq!(children.pending().collect::<Vec<_>>(), [&next]);
    assert!(
        children
            .revive("a", &key("a"), &first, reject, reject)
            .is_err()
    );
    let mut second = vec![item(1, opening("fresh", g, Some(next.first(&key("p")))))];
    assert_eq!(
        children
            .revive("a", &key("fresh"), &second, reject, reject)
            .unwrap(),
        Action::Run(next)
    );
    end(&mut second, "done", "new");
    assert_eq!(
        book(&parent)
            .revive("a", &key("fresh"), &second, reject, capture(&mut parent))
            .unwrap(),
        Action::Delivered(ChildSettled {
            call_id: "a".into(),
            how: ChildHow::Done,
            result: "new".into()
        })
    );
    assert_eq!(book(&parent).pending().count(), 0);
    assert!(
        book(&parent)
            .revive("a", &key("fresh"), &second, reject, reject)
            .is_err()
    );
}

/// Entries that a continued child writes in the run of its next call.
fn append(log: &mut Vec<Item>, run: u64, event: Entry) {
    let mut entry = item(log.len() as u64 + 1, event);
    entry.run = RunId(run);
    log.push(entry);
}

fn ended(why: &str, answer: &str) -> Entry {
    Entry::Ended {
        why: why.into(),
        answer: Some(answer.into()),
    }
}

#[test]
fn a_continued_child_never_passes_its_earlier_end_off_as_the_new_one() {
    let g = grant(Path::new("."));
    let mut parent = fixture(&g);
    let mut child = launch(&mut parent, "a");
    end(&mut child, "done", "first");
    let _ = book(&parent)
        .revive("a", &key("a"), &child, reject, capture(&mut parent))
        .unwrap();
    let mut again = start("b", g);
    again.child = key("a");
    book(&parent)
        .start(again.clone(), capture(&mut parent))
        .unwrap();
    // Nobody else can have it meanwhile.
    let mut third = again.clone();
    third.call_id = "c".into();
    assert!(book(&parent).start(third.clone(), reject).is_err());

    // The parent stopped here, before the child read its next task.
    let action = book(&parent)
        .revive("b", &key("a"), &child, reject, reject)
        .unwrap();
    assert_eq!(action, Action::Run(again.clone()));
    // An empty journal cannot belong to a child that already worked.
    assert!(
        book(&parent)
            .revive("b", &key("a"), &[], reject, reject)
            .is_err()
    );
    let finished = child.clone();
    append(&mut child, 2, Entry::Loop(Event::Go));
    let action = book(&parent)
        .revive("b", &key("a"), &child, reject, reject)
        .unwrap();
    assert_eq!(action, Action::Run(again));
    append(&mut child, 2, ended("done", "second"));
    let before = parent.clone();
    let action = book(&parent)
        .revive("b", &key("a"), &child, reject, capture(&mut parent))
        .unwrap();
    assert!(matches!(action, Action::Delivered(end) if end.result == "second"));

    // A run that was skipped, left open or never asked for is damage.
    let reads = |log: &[Item]| {
        book(&before)
            .revive("b", &key("a"), log, reject, reject)
            .is_ok()
    };
    let mut skipped = finished.clone();
    append(&mut skipped, 3, Entry::Loop(Event::Go));
    let mut open = finished[..finished.len() - 1].to_vec();
    append(&mut open, 2, Entry::Loop(Event::Go));
    let mut extra = child.clone();
    append(&mut extra, 3, Entry::Loop(Event::Go));
    for log in [&skipped, &open, &extra] {
        assert!(!reads(log));
    }

    // It can go on again, and a stop reaches the run at work.
    book(&parent)
        .start(third.clone(), capture(&mut parent))
        .unwrap();
    let mut saved = None;
    book(&parent)
        .cancel(
            "c",
            &key("a"),
            &extra,
            |event| {
                append(&mut child, 3, event);
                saved.clone_from(&child.last().cloned());
                Ok(saved.clone().unwrap())
            },
            |_| {},
        )
        .unwrap();
    assert!(saved.is_some());
}

#[test]
fn only_a_complete_recorded_nonblank_tool_call_can_delegate() {
    let grant = grant(Path::new("."));
    let mut parent = fixture(&grant);
    assert!(
        book(&parent)
            .start(start("missing", grant.clone()), reject)
            .is_err()
    );
    assert!(
        Children::replay(&key("p"), RunId(2), &parent)
            .unwrap()
            .start(start("a", grant.clone()), reject)
            .is_err()
    );
    let Entry::Answer { answer, .. } = &mut parent[1].event else {
        panic!()
    };
    answer.end = Some(Stop::CutOff);
    assert!(
        book(&parent)
            .start(start("a", grant.clone()), reject)
            .is_err()
    );
    let Entry::Answer { answer, .. } = &mut parent[1].event else {
        panic!()
    };
    answer.end = Some(Stop::Calls);
    let Block::Call { tool, .. } = &mut answer.blocks[0] else {
        panic!()
    };
    *tool = " \t".into();
    assert!(Children::replay(&key("p"), RUN, &parent).is_err());
}

#[test]
fn duplicate_or_foreign_calls_and_mismatched_child_headers_are_refused() {
    let grant = grant(Path::new("."));
    let mut parent = fixture(&grant);
    let mut a = launch(&mut parent, "a");
    let b = launch(&mut parent, "b");
    let mut children = book(&parent);
    for (call, name) in [("a", "other"), ("c", "b"), ("c", "p")] {
        let mut s = start(call, grant.clone());
        s.child = key(name);
        assert!(children.start(s, reject).is_err());
    }
    let mut foreign = start("c", grant.clone());
    foreign.child.owner = Owner::new("editor", "other", "assistant").unwrap();
    assert!(children.start(foreign, reject).is_err());
    assert!(children.revive("a", &key("b"), &a, reject, reject).is_err());
    assert!(children.revive("a", &key("a"), &b, reject, reject).is_err());
    let Entry::Opened(open) = &mut a[0].event else {
        panic!()
    };
    open.grant.tools.push("write".into());
    assert!(children.revive("a", &key("a"), &a, reject, reject).is_err());
    let Entry::ChildStarted(s) = &mut parent[2].event else {
        panic!()
    };
    s.grant.tools.push("write".into());
    assert!(Children::replay(&key("p"), RUN, &parent).is_err());
}

#[test]
fn ready_calls_inline_then_advance_then_late_in_reverse_once() {
    let mut parent = fixture(&grant(Path::new(".")));
    let logs = ["a", "b", "c", "d"].map(|id| launch(&mut parent, id));
    for index in [0, 1, 3, 2] {
        let id = ["a", "b", "c", "d"][index];
        let mut log = logs[index].clone();
        end(&mut log, "done", "one \"x\"\nλ");
        let mut children = book(&parent);
        if index == 3 {
            assert_eq!(parent.len(), 8);
            children.advance(capture(&mut parent)).unwrap();
            for (n, call) in [(8, "c"), (9, "d")] {
                assert_eq!(parent[n].event, Entry::Pending { id: call.into() });
            }
            let mut bad = parent.clone();
            bad[8].event = bad[9].event.clone();
            assert!(Children::replay(&key("p"), RUN, &bad).is_err());
            let mut bad = parent.clone();
            bad[9].event = bad[8].event.clone();
            assert!(Children::replay(&key("p"), RUN, &bad).is_err());
            children = book(&parent);
        }
        if index >= 2 {
            children.advance(reject).unwrap();
        }
        let prefix = parent.clone();
        let start = children
            .pending()
            .find(|s| s.call_id == id)
            .unwrap()
            .clone();
        let action = children
            .revive(id, &key(id), &log, reject, capture(&mut parent))
            .unwrap();
        let notice = action.notification(&key("p"), &start).unwrap();
        assert_eq!((notice.child, notice.how), (id.into(), How::Done));
        let Action::Delivered(receipt) = action else {
            panic!()
        };
        assert_eq!(receipt.call_id, id);
        assert_eq!(receipt.result, "one \"x\"\nλ");
        assert_eq!(parent.last().unwrap().event, Entry::ChildSettled(receipt));
        assert!(parent.starts_with(&prefix));
        assert!(
            book(&parent)
                .revive(id, &key(id), &log, reject, reject)
                .is_err()
        );
    }
    assert_eq!(book(&parent).pending().count(), 0);
    let dup = parent.last().unwrap().event.clone();
    capture(&mut parent)(dup).unwrap();
    assert!(Children::replay(&key("p"), RUN, &parent).is_err());
}

#[test]
fn later_child_settles_immediately_and_returns_records_masked_text() {
    let mut parent = fixture(&grant(Path::new(".")));
    launch(&mut parent, "a");
    let mut b = launch(&mut parent, "b");
    end(&mut b, "done", "private");
    let mut children = book(&parent);
    let action = children
        .revive("b", &key("b"), &b, reject, |event| {
            let Entry::ChildSettled(mut s) = event else {
                panic!()
            };
            assert_eq!(s.result, "private");
            s.result = "masked".into();
            Ok(item(6, Entry::ChildSettled(s)))
        })
        .unwrap();
    assert!(matches!(action,Action::Delivered(s) if s.result=="masked"));
    children.advance(reject).unwrap();
    assert_eq!(children.pending().next().unwrap().call_id, "a");
}

#[test]
fn child_and_parent_stop_survive_reopen_and_require_confirmation() {
    let mut parent = fixture(&grant(Path::new(".")));
    let mut a = launch(&mut parent, "a");
    let mut b = launch(&mut parent, "b");
    let token = Cancel::default();
    let snapshot = a.clone();
    book(&parent)
        .cancel("a", &key("a"), &snapshot, capture(&mut a), |_| {
            token.cancel()
        })
        .unwrap();
    assert!(token.is_cancelled());
    assert_eq!(a[1].event, Entry::Loop(Event::Stop));
    let mut children = book(&parent);
    assert!(matches!(
        children.revive("a", &key("a"), &a, reject, reject).unwrap(),
        Action::Stop(_)
    ));
    assert!(matches!(
        children.revive("b", &key("b"), &b, reject, reject).unwrap(),
        Action::Run(_)
    ));
    let mut signals = vec![];
    children
        .stop(capture(&mut parent), |s| signals.push(s.call_id.clone()))
        .unwrap();
    assert_eq!(signals, ["a", "b"]);
    let mut children = book(&parent);
    assert!(children.stopped());
    assert!(
        children
            .start(start("c", grant(Path::new("."))), reject)
            .is_err()
    );
    assert!(matches!(
        children.revive("b", &key("b"), &b, reject, reject).unwrap(),
        Action::Stop(_)
    ));
    assert_eq!(children.pending().count(), 2);
    for (id, log, why, how) in [
        ("a", &mut a, "done", ChildHow::Cut),
        ("b", &mut b, "unknown", ChildHow::Unknown),
    ] {
        end(log, why, "too late");
        assert_eq!(
            children
                .revive(id, &key(id), log, reject, capture(&mut parent))
                .unwrap(),
            Action::Delivered(ChildSettled {
                call_id: id.into(),
                how,
                result: String::new()
            })
        );
    }
    assert_eq!(book(&parent).pending().count(), 0);
    assert!(
        !Children::replay(&key("p"), RunId(2), &parent)
            .unwrap()
            .stopped()
    );
}

#[test]
fn uncertain_open_pending_or_settlement_fences_until_replay() {
    let grant = grant(Path::new("."));
    let mut parent = fixture(&grant);
    let mut children = book(&parent);
    children
        .start(start("a", grant.clone()), capture(&mut parent))
        .unwrap();
    let mut a = vec![];
    assert!(
        children
            .revive(
                "a",
                &key("a"),
                &[],
                |first| {
                    capture(&mut a)(opening("a", grant.clone(), Some(first)))?;
                    Err(io::Error::other("unsure"))
                },
                reject
            )
            .is_err()
    );
    assert!(children.revive("a", &key("a"), &a, reject, reject).is_err());
    let mut children = book(&parent);
    assert!(
        children
            .advance(|e| {
                capture(&mut parent)(e)?;
                Err(io::Error::other("unsure"))
            })
            .is_err()
    );
    assert!(children.advance(reject).is_err());
    end(&mut a, "done", "once");
    assert!(children.revive("a", &key("a"), &a, reject, reject).is_err());
    let mut children = book(&parent);
    children.advance(reject).unwrap();
    assert!(
        children
            .revive("a", &key("a"), &a, reject, |e| {
                capture(&mut parent)(e)?;
                Err(io::Error::other("unsure"))
            })
            .is_err()
    );
    assert!(children.start(start("b", grant), reject).is_err());
    assert!(
        book(&parent)
            .revive("a", &key("a"), &a, reject, reject)
            .is_err()
    );
}

#[test]
fn tools_folders_and_all_five_limits_are_monotone() {
    let tmp = Sandbox::new();
    let root = tmp.0.join("root");
    let nested = root.join("nested");
    fs::create_dir_all(&nested).unwrap();
    fs::create_dir(tmp.0.join("root-other")).unwrap();
    let mut parent = fixture(&grant(&root));
    let mut children = book(&parent);
    let fields: [fn(&mut Limits) -> &mut u64; 5] = [
        |l| &mut l.turns,
        |l| &mut l.retries,
        |l| &mut l.deaths,
        |l| &mut l.all_deaths,
        |l| &mut l.ms,
    ];
    for field in fields {
        let mut g = grant(&nested);
        *field(&mut g.limits) += 1;
        assert!(children.start(start("a", g), reject).is_err());
    }
    let mut g = grant(&nested);
    g.tools.push("write".into());
    assert!(children.start(start("a", g), reject).is_err());
    for folder in [
        root.join("../root-other"),
        root.join(".."),
        tmp.0.join("root-other"),
    ] {
        let mut g = grant(&nested);
        g.folder = folder.to_str().unwrap().into();
        assert!(children.start(start("a", g), reject).is_err());
    }
    let mut g = grant(&nested);
    g.limits.turns = 1;
    assert!(!grant(&root).is_subset_of(&g));
    children.start(start("a", g), capture(&mut parent)).unwrap();
}

#[cfg(unix)]
#[test]
fn symlink_escape_and_replaced_directory_are_refused() {
    use std::os::unix::fs::symlink;
    let tmp = Sandbox::new();
    let root = tmp.0.join("root");
    let child = root.join("nested");
    fs::create_dir_all(&child).unwrap();
    let mut parent = fixture(&grant(&root));
    let mut children = book(&parent);
    symlink(&tmp.0, root.join("escape")).unwrap();
    assert!(
        children
            .start(start("a", grant(&root.join("escape"))), reject)
            .is_err()
    );
    let g = grant(&child);
    children
        .start(start("a", g.clone()), capture(&mut parent))
        .unwrap();
    let a = [item(
        1,
        opening("a", g.clone(), Some(start("a", g).first(&key("p")))),
    )];
    assert!(matches!(
        children.revive("a", &key("a"), &a, reject, reject).unwrap(),
        Action::Run(_)
    ));
    fs::rename(&child, root.join("old")).unwrap();
    symlink(&tmp.0, &child).unwrap();
    assert!(children.revive("a", &key("a"), &a, reject, reject).is_err());
    assert!(
        book(&parent)
            .revive("a", &key("a"), &a, reject, reject)
            .is_err()
    );
    fs::remove_file(&child).unwrap();
    fs::create_dir(&child).unwrap();
    assert!(children.revive("a", &key("a"), &a, reject, reject).is_err());
}
