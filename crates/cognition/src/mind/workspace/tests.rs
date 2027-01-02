// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::mind::{
    claim::{Claim, Kind, Replaces, Why},
    recall::{MemoryView, Query, recall},
};
use psys_outlets::seat_test::block;

const ALPHA: &str = "project_alpha";
const BETA: &str = "project_beta";

/// Line identities start with the folder they were said in.
struct Prefix;

impl Workspaces for Prefix {
    fn of<'a>(
        &'a self,
        _: &'a Owner,
        lines: &'a [String],
    ) -> BoxFuture<'a, Result<Vec<Option<Workspace>>, Unsure>> {
        let of = |line: &String| Workspace::from_id(line.split_once('/')?.0);
        Box::pin(async move { Ok(lines.iter().map(of).collect()) })
    }
}

fn scope(here: &str) -> WorkspaceScope {
    WorkspaceScope::new(Workspace::from_id(here).unwrap(), Arc::new(Prefix))
}

fn owner() -> Owner {
    Owner::new("product", "Ada", "agent").unwrap()
}

fn reference(id: impl Into<String>) -> Ref {
    Ref {
        id: id.into(),
        revision: 1,
    }
}

fn record(seq: u64) -> Ref {
    reference(format!("record:{seq}"))
}

fn said(folder: &str, place: u64, text: &str) -> Said {
    Said {
        source: reference(format!("{folder}/{place}")),
        of: None,
        session: format!("session-{folder}"),
        place,
        speaker: "Ada".into(),
        person: true,
        other: false,
        at: Moment(5),
        utc_offset_min: None,
        text: text.into(),
    }
}

/// A verbatim statement cites its words, a paraphrase the whole line.
fn claim(line: &Said, text: &str, layer: Layer) -> Claim {
    let start = line.text.find(text);
    let range = start.map_or(0..line.text.len(), |at| at..at + text.len());
    Claim {
        kind: Kind::Opinion,
        confidence: None,
        other: false,
        visibility: Default::default(),
        layer,
        revision_state: None,
        holder: line.speaker.clone(),
        origin: None,
        text: text.into(),
        relation: None,
        about: vec![],
        held: Span::default(),
        said_at: Some(line.at),
        utc_offset_min: None,
        held_utc_offset_min: None,
        learned_at: Moment(6),
        fiction: false,
        evidence: vec![Quote {
            line: line.source.clone(),
            start: range.start as u32,
            end: range.end as u32,
        }],
        derived_from: vec![],
        replaces: None,
    }
}

fn index(said: &[Said], claims: Vec<Claim>, verdicts: Vec<(u64, Verdict)>) -> Arc<MemoryView> {
    let view = Arc::new(MemoryView::default());
    let last = claims.len() as u64 + verdicts.len() as u64;
    let batch = Batch {
        said: said.iter().map(|line| (line.clone(), vec![])).collect(),
        claims: (1..).zip(claims).map(|(n, c)| (n, c, vec![])).collect(),
        verdicts,
        upto: Mark {
            record: last.max(1),
            withdrawal: 0,
        },
        ..Batch::default()
    };
    block(view.apply(&owner(), &batch)).unwrap();
    view
}

fn ask(view: &dyn View, question: &str) -> String {
    let owner = owner();
    let query = Query::new(&owner, question, Moment(10));
    let note = block(recall(view, &query)).unwrap().note;
    note.map(|note| note.text).unwrap_or_default()
}

#[test]
fn a_habit_crosses_folders_and_the_rest_of_its_line_does_not() {
    let mixed = said(
        ALPHA,
        1,
        "I like terse replies. The ledger listens on port 4711.",
    );
    let near = said(ALPHA, 2, "The ledger retries replies nine times.");
    let loose = said(ALPHA, 3, "tabs pls, unlike the vendored parser");
    let view = index(
        &[mixed.clone(), near.clone(), loose.clone()],
        vec![
            claim(&mixed, "I like terse replies.", Layer::Personal),
            claim(&mixed, "The ledger listens on port 4711.", Layer::Workspace),
            // A paraphrase cites the whole line, which must not come along.
            claim(&loose, "Ada indents replies with tabs.", Layer::Personal),
        ],
        vec![],
    );
    let question = "How should replies look, and where does the ledger with tabs listen?";

    let there = ask(&*scope(BETA).view(view.clone()), question);
    assert!(there.contains("I like terse replies."), "{there}");
    assert!(there.contains("Ada indents replies with tabs."), "{there}");
    for secret in ["4711", "ledger", "nine", "vendored"] {
        assert!(!there.contains(secret), "{secret} leaked: {there}");
    }

    let here = ask(&*scope(ALPHA).view(view.clone()), question);
    for kept in ["I like terse replies.", "4711", "tabs"] {
        assert!(here.contains(kept), "{kept} is missing: {here}");
    }
    // Where nothing is hidden, recall is what it is without a scope.
    assert_eq!(here, ask(&*view, question));
}

#[test]
fn lines_of_another_folder_do_not_use_up_a_search() {
    let mut lines: Vec<_> = (1..=300)
        .map(|n| said(ALPHA, n, "ledger ledger port"))
        .collect();
    lines.push(said(BETA, 1, "The long story of how a ledger was chosen."));
    let view = scope(BETA).view(index(&lines, vec![], vec![]));
    let words = block(view.by_words(&owner(), "ledger port", Scope::default(), 2)).unwrap();
    let day = Span {
        from: Some(Moment(4)),
        to: Some(Moment(6)),
    };
    let time = block(view.by_time(&owner(), day, Scope::default(), 2)).unwrap();
    for hits in [words, time] {
        let items: Vec<_> = hits.into_iter().map(|hit| hit.item).collect();
        assert_eq!(items, [Item::Said(lines[300].source.clone())]);
    }
}

#[test]
fn a_decision_in_another_folder_does_not_retire_what_holds_here() {
    let old = said(ALPHA, 1, "The store is Postgres.");
    let new = said(BETA, 1, "The store is SQLite.");
    let habit = said(ALPHA, 2, "I read diffs before prose.");
    let moved = said(BETA, 2, "I read prose before diffs.");
    let replaced = |seq, earlier, later| {
        let verdict = Verdict {
            earlier: record(earlier),
            later: record(later),
            standing: Standing::Replaces(Why::Corrected),
            boundary: None,
            learned_at: Moment(7),
        };
        (seq, verdict)
    };
    let view = index(
        &[old.clone(), new.clone(), habit.clone(), moved.clone()],
        vec![
            claim(&old, &old.text, Layer::Workspace),
            claim(&new, &new.text, Layer::Workspace),
            claim(&habit, &habit.text, Layer::Personal),
            claim(&moved, &moved.text, Layer::Personal),
        ],
        vec![replaced(5, 1, 2), replaced(6, 3, 4)],
    );
    let read = |here| {
        let view = scope(here).view(view.clone());
        let rows = block(view.claims(&owner(), &[1, 2, 3, 4])).unwrap();
        let verdicts = block(view.verdicts(&owner(), &[1, 2, 3, 4])).unwrap();
        (
            rows.iter()
                .map(|r| (r.seq, r.replaced_by))
                .collect::<Vec<_>>(),
            verdicts.iter().map(|(seq, _)| *seq).collect::<Vec<_>>(),
        )
    };
    assert_eq!(
        read(ALPHA),
        (vec![(1, None), (3, Some(4)), (4, None)], vec![6])
    );
    assert_eq!(
        read(BETA),
        (vec![(2, None), (3, Some(4)), (4, None)], vec![6])
    );

    // A search for what is current settles that by the same decisions.
    let current = |here, known_by| {
        let view = scope(here).view(view.clone());
        let when = Scope {
            known_by,
            ..Scope::default()
        };
        let hits = block(view.by_words(&owner(), "store diffs", when, 9)).unwrap();
        let mut ids: Vec<_> = hits
            .into_iter()
            .filter_map(|hit| match hit.item {
                Item::Claim(id) => Some(id),
                Item::Said(_) => None,
            })
            .collect();
        ids.sort_unstable();
        ids
    };
    assert_eq!(current(ALPHA, None), [1, 4]);
    assert_eq!(current(BETA, None), [2, 4]);
    assert_eq!(current(ALPHA, Some(Moment(6))), [1, 3, 4]);
}

#[test]
fn a_conclusion_needs_every_basis_and_an_unknown_origin_stays_hidden() {
    let habit = said(ALPHA, 1, "I like short names.");
    let fact = said(ALPHA, 2, "The parser is vendored.");
    let stray = said(BETA, 1, "Somebody said this somewhere.");
    let stray = Said {
        source: reference("unknown"),
        ..stray
    };
    let made = |from: &[u64], evidence: &[&Said]| Claim {
        kind: Kind::Page,
        evidence: evidence
            .iter()
            .flat_map(|line| claim(line, &line.text, Layer::Workspace).evidence)
            .collect(),
        derived_from: from.iter().copied().map(record).collect(),
        // A label cannot widen what a conclusion rests on.
        ..claim(&habit, "A conclusion.", Layer::Personal)
    };
    let view = index(
        &[habit.clone(), fact.clone(), stray.clone()],
        vec![
            claim(&habit, &habit.text, Layer::Personal),
            claim(&fact, &fact.text, Layer::Workspace),
            claim(&stray, &stray.text, Layer::Workspace),
            made(&[1], &[&habit]),
            made(&[1, 2], &[]),
            made(&[1], &[&fact]),
            made(&[4], &[]),
        ],
        vec![],
    );
    let read = |here| {
        let view = scope(here).view(view.clone());
        // Bases read before a conclusion must not change the answer.
        let _ = block(view.claims(&owner(), &[1])).unwrap();
        let rows = block(view.claims(&owner(), &[1, 2, 3, 4, 5, 6, 7])).unwrap();
        rows.iter().map(|row| row.seq).collect::<Vec<_>>()
    };
    assert_eq!(read(BETA), [1, 4, 7]);
    assert_eq!(read(ALPHA), [1, 2, 4, 5, 6, 7]);
}

#[test]
fn a_folder_has_one_identity_and_a_subfolder_another() {
    let root = std::env::temp_dir().canonicalize().unwrap();
    let name = format!("moirai-workspace-{}", std::process::id());
    let folder = root.join(name);
    std::fs::create_dir_all(folder.join("inner")).unwrap();
    let same = Workspace::folder(&folder.join("inner/..")).unwrap();
    let inner = Workspace::folder(&folder.join("inner")).unwrap();
    assert_eq!(same, Workspace::folder(&folder).unwrap());
    assert_eq!(same.id(), folder.to_str().unwrap());
    assert_ne!(same, inner);
    std::fs::remove_dir_all(&folder).unwrap();
    assert!(Workspace::folder(&folder).is_err());
    assert_eq!(Workspace::from_id(" "), None);
}

#[test]
fn a_change_in_another_folder_does_not_end_a_period_here() {
    let lines = [
        said(ALPHA, 1, "The ledger runs on Postgres."),
        said(BETA, 1, "The ledger runs on SQLite."),
        said(ALPHA, 2, "The ledger runs on two nodes."),
    ];
    let mut claims: Vec<_> = lines
        .iter()
        .map(|line| claim(line, &line.text, Layer::Workspace))
        .collect();
    claims[0].held.from = Some(Moment(10));
    claims[1].held.from = Some(Moment(20));
    // Stated to end between the foreign boundary and the time asked about.
    claims[2].held = Span {
        from: Some(Moment(10)),
        to: Some(Moment(25)),
    };
    let ended = Verdict {
        earlier: record(1),
        later: record(2),
        standing: Standing::Replaces(Why::Changed),
        boundary: Some(Moment(20)),
        learned_at: Moment(7),
    };
    let view = index(&lines, claims, vec![(4, ended.clone())]);
    let later = Span {
        from: Some(Moment(30)),
        to: Some(Moment(40)),
    };
    let ids = |hits: Vec<Hit>| -> Vec<_> {
        hits.into_iter()
            .filter_map(|hit| match hit.item {
                Item::Claim(id) => Some(id),
                Item::Said(_) => None,
            })
            .collect()
    };
    let history = Scope {
        replaced: true,
        ..Scope::default()
    };
    for (scoped, held) in [
        (scope(ALPHA).view(view.clone()), 1),
        (scope(BETA).view(view.clone()), 2),
    ] {
        let window = Scope {
            within: Some(later),
            ..history
        };
        let found = block(scoped.by_words(&owner(), "ledger", window, 9)).unwrap();
        assert_eq!(ids(found), [held]);
        let nearest = block(scoped.by_time(&owner(), later, history, 1)).unwrap();
        assert_eq!(nearest[0].score, 1.0);
        assert_eq!(ids(nearest), [held]);
    }

    // The same change made here does end it, and the order follows.
    let everywhere = WorkspaceScope::new(Workspace::from_id("one").unwrap(), Arc::new(One));
    let scoped = everywhere.view(view.clone());
    for limit in [1, 2, 3, 9] {
        let ranked = block(scoped.by_time(&owner(), later, history, limit)).unwrap();
        let plain = block(view.by_time(&owner(), later, history, limit)).unwrap();
        assert_eq!(ranked, plain);
    }

    // Without dates it was a point, and its end opens the time before.
    let undated: Vec<_> = lines[..2]
        .iter()
        .map(|line| claim(line, &line.text, Layer::Workspace))
        .collect();
    let view = index(&lines[..2], undated, vec![(4, ended)]);
    let before = Scope {
        within: Some(Span {
            from: Some(Moment(12)),
            to: Some(Moment(15)),
        }),
        ..history
    };
    let search = |view: &dyn View| {
        let words = block(view.by_words(&owner(), "ledger", before, 9)).unwrap();
        let time = block(view.by_time(&owner(), before.within.unwrap(), history, 1)).unwrap();
        (ids(words), ids(time))
    };
    let scoped = everywhere.view(view.clone());
    assert_eq!(search(&*scoped), search(&*view));
    assert_eq!(search(&*scoped), (vec![1], vec![1]));
    // The end is not known in the first folder, so it stays a point there.
    assert!(search(&*scope(ALPHA).view(view)).0.is_empty());
}

struct One;

impl Workspaces for One {
    fn of<'a>(
        &'a self,
        _: &'a Owner,
        lines: &'a [String],
    ) -> BoxFuture<'a, Result<Vec<Option<Workspace>>, Unsure>> {
        Box::pin(async move { Ok(vec![Workspace::from_id("one"); lines.len()]) })
    }
}

#[test]
fn a_page_about_a_change_is_readable_where_both_sides_are() {
    let old = said(ALPHA, 1, "The store is Postgres.");
    let page = |new: &Said| {
        let mut page = claim(&old, "The store moved to SQLite.", Layer::Workspace);
        page.kind = Kind::Page;
        page.derived_from = [1, 2, 3].map(record).into();
        let mut short = page.clone();
        // It can name the verdict and only one of its claims.
        short.derived_from = [1, 3].map(record).into();
        let changed = Verdict {
            earlier: record(1),
            later: record(2),
            standing: Standing::Replaces(Why::Changed),
            boundary: None,
            learned_at: Moment(7),
        };
        let view = Arc::new(MemoryView::default());
        let batch = Batch {
            said: vec![(old.clone(), vec![]), (new.clone(), vec![])],
            claims: vec![
                (1, claim(&old, &old.text, Layer::Workspace), vec![]),
                (2, claim(new, &new.text, Layer::Workspace), vec![]),
                (4, page, vec![]),
                (5, short, vec![]),
            ],
            verdicts: vec![(3, changed)],
            upto: Mark {
                record: 5,
                withdrawal: 0,
            },
            ..Batch::default()
        };
        block(view.apply(&owner(), &batch)).unwrap();
        let read = |here| {
            // What was read before must not change what can be read now.
            let orders: [&[&[u64]]; 5] = [
                &[&[4, 5]],
                &[&[1], &[2], &[4, 5]],
                &[&[3], &[4, 5]],
                &[&[5], &[1], &[4, 5]],
                &[&[1, 2, 3], &[5], &[4], &[4, 5]],
            ];
            let answers = orders.map(|order| {
                let view = scope(here).view(view.clone());
                let mut last = vec![];
                for ids in order {
                    last = block(view.claims(&owner(), ids)).unwrap();
                }
                last.iter().map(|row| row.seq).collect::<Vec<_>>()
            });
            let [first, rest @ ..] = answers;
            assert!(rest.iter().all(|answer| *answer == first), "{rest:?}");
            first
        };
        (read(ALPHA), read(BETA))
    };
    let text = "The store is SQLite.";
    assert_eq!(page(&said(ALPHA, 2, text)), (vec![4, 5], vec![]));
    assert_eq!(page(&said(BETA, 1, text)), (vec![], vec![]));
}

#[test]
fn an_approval_stands_until_one_readable_here_replaces_it() {
    let lines = [
        said(ALPHA, 1, "The policy allows two reviewers."),
        said(BETA, 1, "The policy allows three reviewers."),
        said(ALPHA, 2, "The policy allows four reviewers."),
    ];
    let approved = |count: usize| {
        let mut claims: Vec<_> = lines[..count]
            .iter()
            .map(|line| claim(line, &line.text, Layer::Workspace))
            .collect();
        for claim in &mut claims {
            claim.revision_state = Some(RevisionState::Approved);
        }
        let verdicts = (1..count as u64)
            .map(|n| {
                let verdict = Verdict {
                    earlier: record(n),
                    later: record(n + 1),
                    standing: Standing::Replaces(Why::Corrected),
                    boundary: None,
                    learned_at: Moment(7),
                };
                (count as u64 + n, verdict)
            })
            .collect();
        index(&lines[..count], claims, verdicts)
    };
    let found = |view: &Arc<MemoryView>, here, edition| -> Vec<_> {
        let edition = Scope {
            edition: Some(edition),
            ..Scope::default()
        };
        let view = scope(here).view(view.clone());
        let hits = block(view.by_words(&owner(), "policy", edition, 9)).unwrap();
        hits.into_iter().map(|hit| hit.item).collect()
    };
    for edition in [Edition::Approved, Edition::Latest] {
        let two = approved(2);
        assert_eq!(found(&two, ALPHA, edition), [Item::Claim(1)]);
        assert_eq!(found(&two, BETA, edition), [Item::Claim(2)]);
    }
    // A later approval here retires the first through the edit elsewhere.
    let three = approved(3);
    assert_eq!(found(&three, ALPHA, Edition::Approved), [Item::Claim(3)]);
    assert_eq!(found(&three, BETA, Edition::Approved), [Item::Claim(2)]);
}

#[test]
fn a_rereading_made_here_counts_beside_one_made_elsewhere() {
    let lines = [
        said(ALPHA, 1, "The store is Postgres."),
        said(BETA, 1, "The store is SQLite."),
    ];
    let parents = [
        claim(&lines[0], &lines[0].text, Layer::Workspace),
        claim(&lines[1], &lines[1].text, Layer::Workspace),
    ];
    let page = |line: usize, old: Option<u64>| Claim {
        kind: Kind::Page,
        text: "About the store.".into(),
        revision_state: Some(RevisionState::Approved),
        derived_from: vec![record(line as u64 + 1)],
        replaces: old.map(|old| Replaces {
            claim: record(old),
            why: Why::Reread,
        }),
        ..parents[line].clone()
    };
    // The page of the first folder is reread in both, elsewhere first.
    let claims = |readers: &[usize]| {
        let next = readers.iter().map(|&line| page(line, Some(3)));
        let all = parents.iter().cloned().chain([page(0, None)]).chain(next);
        index(&lines, all.collect(), vec![])
    };
    let read = |view: Arc<MemoryView>, edition| {
        let view = scope(ALPHA).view(view);
        let rows = block(view.claims(&owner(), &[3])).unwrap();
        let when = Scope {
            edition,
            ..Scope::default()
        };
        let hits = block(view.by_words(&owner(), "about", when, 9)).unwrap();
        let items: Vec<_> = hits.into_iter().map(|hit| hit.item).collect();
        (rows[0].replaced_by, items)
    };
    for edition in [None, Some(Edition::Latest), Some(Edition::Approved)] {
        let both = read(claims(&[1, 0]), edition);
        assert_eq!(both, (Some(5), vec![Item::Claim(5)]), "{edition:?}");
        let elsewhere = read(claims(&[1]), edition);
        assert_eq!(elsewhere, (None, vec![Item::Claim(3)]), "{edition:?}");
    }
}

#[test]
fn a_page_that_ends_another_ends_it_only_where_it_can_be_read() {
    let lines = [
        said(ALPHA, 1, "The store is Postgres."),
        said(BETA, 1, "The store is SQLite."),
    ];
    let parents = [0, 1].map(|n: usize| claim(&lines[n], &lines[n].text, Layer::Workspace));
    let from = |at| Span {
        from: Some(Moment(at)),
        to: None,
    };
    let old = Claim {
        kind: Kind::Page,
        text: "About the store.".into(),
        held: from(10),
        derived_from: vec![record(1)],
        ..parents[0].clone()
    };
    let history = Scope {
        replaced: true,
        within: Some(Span {
            from: Some(Moment(30)),
            to: Some(Moment(40)),
        }),
        ..Scope::default()
    };
    for (reader, expected) in [(0, vec![]), (1, vec![3])] {
        let new = Claim {
            held: from(20),
            text: "A later account.".into(),
            derived_from: vec![record(reader as u64 + 1)],
            evidence: parents[reader].evidence.clone(),
            replaces: Some(Replaces {
                claim: record(3),
                why: Why::Changed,
            }),
            ..old.clone()
        };
        let claims = parents.iter().cloned().chain([old.clone(), new]);
        let view = index(&lines, claims.collect(), vec![]);
        let scoped = scope(ALPHA).view(view);
        let hits = block(scoped.by_words(&owner(), "about", history, 9)).unwrap();
        let ids: Vec<_> = hits.into_iter().map(|hit| hit.item).collect();
        let expected: Vec<_> = expected.into_iter().map(Item::Claim).collect();
        assert_eq!(ids, expected, "reader {reader}");
    }
}
