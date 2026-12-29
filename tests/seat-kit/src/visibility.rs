// SPDX-License-Identifier: AGPL-3.0-only
use super::*;

const ROOT: &str = "journal";

fn record(seq: u64) -> SourceRef {
    source(&format!("record:{seq}"))
}

fn append(b: &impl Bench, key: &str, from: &[SourceRef]) -> SourceRef {
    let c = acquire(b, step(key, from), 0);
    let body = format!("{key} {}", "x".repeat(16384));
    record(submit(b, c, note(&body, from)).unwrap())
}

pub(super) fn fill(b: &impl Bench) {
    start(b);
    let mut parent = source(ROOT);
    for key in ["line", "copy", "summary"] {
        parent = append(b, key, &[parent]);
    }
    append(b, "independent", &[]);
    assert_eq!(rows(b, 0).len(), 4);
}

fn check_hidden(b: &impl Bench, chain: &[SourceRef], expected: &[Record]) {
    assert!(rows(b, 0) == expected, "withdrawn content readable");
    let fallen = b.block(b.seat().fallen(chain)).unwrap();
    assert_eq!(fallen.len(), chain.len());
    assert!(chain.iter().all(|s| fallen.contains(s)));
    for s in chain {
        assert_eq!(
            claim(b, step("reuse", std::slice::from_ref(s)), 101),
            Claimed::No(Refusal::Withdrawn)
        );
    }
}

/// Crash during withdrawal, retry an uncertain withdrawal and check later writes.
pub fn withdrawal<B: Bench>(open: impl Fn(&Path) -> B) {
    if let Some(dir) = process::child_dir() {
        let b = open(&dir);
        process::operation(|| {
            b.withdraw(ROOT);
            "withdrawn".into()
        });
    }
    process::sweep(
        "withdraw",
        |dir| {
            let b = open(dir);
            fill(&b);
            rows(&b, 0)
        },
        |dir, outcome, original| {
            let b = open(dir);
            let chain = settle(&b, outcome, &original);
            assert_eq!(
                done(&b),
                original.iter().map(|r| r.key.clone()).collect::<Vec<_>>()
            );
            append(&b, "later", &[]);
            let expected = rows(&b, 0);
            assert_eq!(expected.len(), 2);
            assert!(expected[0] == original[3] && expected[1].key.0 == "later");
            drop(b);
            check_hidden(&open(dir), &chain, &expected);
        },
    );
}

pub(super) fn settle(
    b: &impl Bench,
    outcome: process::Outcome,
    original: &[Record],
) -> Vec<SourceRef> {
    let mut chain = vec![source(ROOT)];
    chain.extend(original[..3].iter().map(|r| record(r.seq)));
    if outcome.receipt.is_none() {
        if outcome.phase == "returned" {
            check_hidden(b, &chain, &original[3..]);
        }
        b.withdraw(ROOT);
    }
    check_hidden(b, &chain, &original[3..]);
    chain
}

fn catch_up(b: &impl Bench, index: &mut impl Index) {
    let after = index.cursor();
    index.follow(after, &rows(b, after));
}

/// Apply the last visibility check even when the projection is behind.
pub fn visible(b: &impl Bench, index: &impl Index, query: &str) -> Vec<u64> {
    let hits = index.search(query);
    let refs: Vec<_> = hits.iter().copied().map(record).collect();
    let fallen = b.block(b.seat().fallen(&refs)).unwrap();
    hits.into_iter()
        .filter(|&n| !fallen.contains(&record(n)))
        .collect()
}

/// Resume the interrupted projection, compare with a rebuild, then make it stale.
pub fn index<B: Bench, I: Index>(open: impl Fn(&Path) -> B, project: impl Fn(&Path) -> I) {
    if let Some(dir) = process::child_dir() {
        let b = open(&dir);
        let mut index = project(&dir.join("index"));
        let after = index.cursor();
        let pending = rows(&b, after);
        process::operation(|| {
            index.follow(after, &pending);
            index.cursor().to_string()
        });
    }
    process::sweep(
        "follow",
        |dir| fill(&open(dir)),
        |dir, outcome, ()| {
            let b = open(dir);
            let all = rows(&b, 0);
            let mut resumed = project(&dir.join("index"));
            eprintln!(
                "follow {} recovered cursor={}",
                outcome.phase,
                resumed.cursor()
            );
            if let Some(cursor) = outcome.receipt {
                assert_eq!(cursor, resumed.cursor().to_string());
            }
            catch_up(&b, &mut resumed);
            let mut built = project(&dir.join("rebuilt"));
            catch_up(&b, &mut built);
            assert_eq!(resumed.cursor(), all.last().unwrap().seq);
            for query in ["", "line", "copy", "summary", "independent", "missing"] {
                let expected: Vec<_> = all
                    .iter()
                    .filter(|r| r.proposal.body.0.contains(query))
                    .map(|r| r.seq)
                    .collect();
                assert_eq!(resumed.search(query), expected, "index lost a record");
                assert_eq!(resumed.search(query), built.search(query));
            }
            b.withdraw(ROOT);
            drop(b);
            let reopened = open(dir);
            assert_eq!(resumed.search("summary"), [all[2].seq]);
            assert_eq!(
                visible(&reopened, &resumed, ""),
                [all[3].seq],
                "stale search hit"
            );
            assert!(visible(&reopened, &resumed, "summary").is_empty());
        },
    );
}
