// SPDX-License-Identifier: AGPL-3.0-only
use super::*;

fn pair() -> Vec<Proposal> {
    vec![
        says("first", &[src("s", 1)]),
        says("second", &[src("t", 1)]),
    ]
}

fn replay(c: &Claim) -> Claim {
    Claim::issue(c.step().clone(), c.generation(), c.fence())
}

fn done(b: &impl Bench) -> Vec<(u64, StepKey)> {
    b.block(b.seat().done("e", &who("p"), 0, 99)).unwrap()
}

fn complete(b: &impl Bench) -> bool {
    let rows = all(b, &who("p"));
    let [first, second] = rows.as_slice() else {
        return false;
    };
    let key = StepKey("pair".into());
    first.seq == 1
        && second.seq == 2
        && first.key == key
        && second.key == key
        && rows.into_iter().map(|r| r.proposal).eq(pair())
        && done(b) == [(2, key)]
}

pub(super) fn withdraw(b: &mut impl Bench) -> Option<bool> {
    let c = yours(b, step("pair", &[]), 0)?;
    let again = replay(&c);
    if b.block(b.seat().commit(c, pair())).ok()? != Committed::Written(vec![1, 2]) || !complete(b) {
        return None;
    }
    b.withdraw("s");
    b.reopen();
    b.withdraw("s");
    let rows = all(b, &who("p"));
    let [second] = rows.as_slice() else {
        return None;
    };
    Some(
        second.seq == 2
            && second.proposal == says("second", &[src("t", 1)])
            && b.block(b.seat().fallen_since(0, 1)).ok()? == [(1, src("s", 1))]
            && b.block(b.seat().fallen_since(1, 9)).ok()? == [(2, src("record:1", 1))]
            && b.block(b.seat().commit(again, pair())).ok()? == Committed::Already(vec![1, 2])
            && done(b) == [(2, StepKey("pair".into()))],
    )
}

pub(super) fn diamond(b: &mut impl Bench) -> Option<bool> {
    let record = |n| src(&format!("record:{n}"), 1);
    let parent = says("parent", &[src("t", 7)]);
    let sibling = says("sibling", &[record(1), src("u", 3)]);
    let branches = vec![
        says("left", &[src("s", 1), record(1)]),
        sibling.clone(),
        says("right", &[src("s", 1)]),
    ];
    let join = says("join", &[record(2), record(4), record(1)]);
    let c = yours(b, step("parent", &[]), 0)?;
    if commit(b, c, parent.clone()) != Committed::Written(vec![1]) {
        return None;
    }
    let c = yours(b, step("branches", &[]), 1)?;
    let branches_again = replay(&c);
    if b.block(b.seat().commit(c, branches.clone())).ok()? != Committed::Written(vec![2, 3, 4]) {
        return None;
    }
    let c = yours(b, step("join", &[]), 2)?;
    let join_again = replay(&c);
    let keys = [
        (1, StepKey("parent".into())),
        (4, StepKey("branches".into())),
        (5, StepKey("join".into())),
    ];
    if commit(b, c, join.clone()) != Committed::Written(vec![5])
        || all(b, &who("p")).len() != 5
        || done(b) != keys
    {
        return None;
    }

    b.withdraw("s");
    let page = b.block(b.seat().fallen_since(0, 99)).ok()?;
    // The two branches need not fall in any particular order.
    let mut fallen: Vec<_> = page.iter().map(|(_, source)| source.clone()).collect();
    fallen.sort();
    if !page.iter().map(|(n, _)| *n).eq(1..=4)
        || fallen != [record(2), record(4), record(5), src("s", 1)]
    {
        return None;
    }
    b.reopen();
    b.withdraw("s");
    let rows = all(b, &who("p"));
    let [first, third] = rows.as_slice() else {
        return None;
    };
    let standing = [src("t", 7), src("u", 3), record(1), record(3)];
    Some(
        first.seq == 1
            && first.proposal == parent
            && third.seq == 3
            && third.proposal == sibling
            && b.block(b.seat().fallen(&standing)).ok()?.is_empty()
            && b.block(b.seat().fallen(&fallen)).ok()? == fallen
            && b.block(b.seat().fallen_since(0, 99)).ok()? == page
            && b.block(b.seat().fallen_since(2, 99)).ok()? == page[2..]
            && b.block(b.seat().commit(branches_again, branches)).ok()?
                == Committed::Already(vec![2, 3, 4])
            && commit(b, join_again, join) == Committed::Already(vec![5])
            && done(b) == keys
            && b.block(b.seat().done("e", &who("p"), 4, 1)).ok()? == keys[2..],
    )
}

pub(super) fn refuse(b: &mut impl Bench) -> Option<bool> {
    let c = yours(b, step("pair", &[]), 0)?;
    b.withdraw("t");
    let result = b.block(b.seat().commit(c, pair())).ok()?;
    b.reopen();
    Some(
        result == Committed::Refused(Refusal::Withdrawn)
            && all(b, &who("p")).is_empty()
            && done(b).is_empty()
            && yours(b, step("pair", &[]), HOLD).is_some(),
    )
}

pub(super) fn interrupt(b: &mut impl Bench) -> Option<bool> {
    let s = step("pair", &[]);
    let c = yours(b, s.clone(), 0)?;
    let outcome = b.interrupt(c, pair());
    b.reopen();
    if done(b).is_empty() {
        if outcome.is_ok() || !all(b, &who("p")).is_empty() {
            return None;
        }
        let retry = yours(b, s.clone(), HOLD)?;
        if b.block(b.seat().commit(retry, pair())).ok()? != Committed::Written(vec![1, 2]) {
            return None;
        }
    } else if outcome.is_ok_and(|r| r != Committed::Written(vec![1, 2])) {
        return None;
    }
    Some(complete(b) && claim(b, s, HOLD) == Claimed::Already)
}

pub(super) fn empty(b: &mut impl Bench) -> Option<bool> {
    let at = |key, seen| Step {
        seen: Some(seen),
        ..step(key, &[])
    };
    let stale = yours(b, at("stale", 0), 0)?;
    let c = yours(b, at("empty", 0), 0)?;
    let again = replay(&c);
    if b.block(b.seat().commit(c, vec![])).ok()? != Committed::Written(vec![]) {
        return None;
    }
    b.reopen();
    if claim(b, at("empty", 0), HOLD) != Claimed::Already
        || b.block(b.seat().commit(again, vec![])).ok()? != Committed::Already(vec![])
        || commit(b, stale, says("late", &[])) != Committed::Refused(Refusal::Changed)
        || !all(b, &who("p")).is_empty()
        || done(b) != [(1, StepKey("empty".into()))]
    {
        return None;
    }
    let other = Step {
        owner: who("q"),
        ..step("other", &[])
    };
    let q = yours(b, other, HOLD)?;
    let next = yours(b, at("next", 1), HOLD)?;
    Some(
        commit(b, q, says("other", &[])) == Committed::Written(vec![2])
            && commit(b, next, says("next", &[])) == Committed::Written(vec![3])
            && done(b) == [(1, StepKey("empty".into())), (3, StepKey("next".into()))],
    )
}
