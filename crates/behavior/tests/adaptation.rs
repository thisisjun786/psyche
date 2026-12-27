// SPDX-License-Identifier: MIT
use psyche_behavior::adaptation::{
    Case, Content, Core, Correction, Kind, Material, Mood, Origin, Phrasing, Rule, Scope, Status,
    worker_input,
};
use psyche_outlets::{Owner, outlets::SourceRef};

fn owner() -> Owner {
    Owner::new("product", "account", "agent").unwrap()
}

fn rule(owner: &Owner) -> Rule<'_> {
    Rule {
        scope: Scope {
            owner,
            recipient: "r1",
            task_class: "statement",
        },
        kind: Kind::Method,
        change: "Group by date",
    }
}

fn source(id: &str) -> SourceRef {
    SourceRef {
        id: id.into(),
        revision: 1,
    }
}

fn direct<'a>(rule: Rule<'a>, id: &str) -> Correction<'a> {
    Correction {
        rule,
        source: source(id),
        origin: Origin::Direct,
    }
}

fn snapshot<'a>(corrections: &'a [Correction<'a>]) -> Core<'a> {
    Core {
        corrections,
        decisions: &[],
        repetitions: 2,
        original_case: &|_, src| match src.id.as_str() {
            "a" | "a-again" => Some("first"),
            "b" => Some("second"),
            "c" => Some("third"),
            _ => None,
        },
    }
}

#[test]
fn only_distinct_direct_cases_and_original_identities_count() {
    let owner = owner();
    let rule = rule(&owner);
    let first = Case {
        scope: rule.scope,
        id: "first",
    };
    let other = Case {
        id: "second",
        ..first
    };
    let mut records = vec![direct(rule, "a"), direct(rule, "a-again")];
    let mut revision = direct(rule, "a");
    revision.source.revision += 1;
    records.push(revision);
    for origin in [Origin::Copy, Origin::Quote, Origin::Relay, Origin::Summary] {
        records.push(Correction {
            origin,
            ..direct(rule, "b")
        });
    }
    let core = Core {
        decisions: &[(rule, Status::Approved)],
        repetitions: 1,
        ..snapshot(&records)
    };
    let here = core.evaluate(first, rule);
    assert!(here.apply);
    assert_eq!(here.basis.len(), 1);
    let there = core.evaluate(other, rule);
    assert!(!there.apply && !there.propose);
    assert_eq!(there.basis.len(), 1);

    // A changed revision cannot count as a second independent correction,
    // even if a restored index places it under another case.
    let revisions = [direct(rule, "a"), records[2].clone()];
    let core = Core {
        original_case: &|_, src| Some(if src.revision == 1 { "first" } else { "second" }),
        ..snapshot(&revisions)
    };
    assert_eq!(core.evaluate(other, rule).basis, [&revisions[1].source]);
}

#[test]
fn a_proposal_cannot_grant_itself_or_another_change_permission() {
    let owner = owner();
    let rule = rule(&owner);
    let next = Case {
        scope: rule.scope,
        id: "third",
    };
    let records = [direct(rule, "a"), direct(rule, "b")];
    let mut core = snapshot(&records);
    core.repetitions = 3;
    let below = core.evaluate(next, rule);
    assert!(!below.apply && !below.propose);
    core.repetitions = 2;
    let pending = core.evaluate(next, rule);
    assert!(pending.propose && !pending.apply);
    assert_eq!(pending.basis, [&source("a"), &source("b")]);
    assert!(
        core.evaluate(
            Case {
                id: "first",
                ..next
            },
            rule
        )
        .apply
    );
    let changed = Rule {
        change: "Group by amount",
        ..rule
    };
    let wrong = [(changed, Status::Approved)];
    core.decisions = &wrong;
    assert!(!core.evaluate(next, rule).apply);
    let approved = [(rule, Status::Approved)];
    core.decisions = &approved;
    let result = core.evaluate(next, rule);
    assert!(result.apply && !result.propose);
}

#[test]
fn no_evidence_or_approval_crosses_owner_recipient_or_task_class() {
    let owner = owner();
    let colleague = Owner::new("product", "account", "colleague").unwrap();
    for kind in [
        Kind::Method,
        Kind::Greeting,
        Kind::Personal,
        Kind::Promise,
        Kind::Ambiguous,
    ] {
        let rule = Rule {
            kind,
            ..rule(&owner)
        };
        let here = Case {
            scope: rule.scope,
            id: "third",
        };
        for scope in [
            Scope {
                owner: &colleague,
                ..rule.scope
            },
            Scope {
                recipient: "r2",
                ..rule.scope
            },
            Scope {
                task_class: "letter",
                ..rule.scope
            },
        ] {
            let foreign = Rule { scope, ..rule };
            let records = [direct(rule, "a"), direct(rule, "b"), direct(foreign, "c")];
            let core = Core {
                decisions: &[(rule, Status::Approved)],
                ..snapshot(&records)
            };
            assert!(core.evaluate(here, rule).apply);
            let elsewhere = Case { scope, id: "first" };
            let result = core.evaluate(elsewhere, rule);
            assert!(!result.apply && !result.propose && result.basis.is_empty());
            let separate = core.evaluate(elsewhere, foreign);
            assert_eq!(separate.basis, [&source("c")]);
            assert!(!separate.apply && !separate.propose);
            let wrong = Core {
                decisions: &[(foreign, Status::Approved)],
                ..core
            };
            assert!(!wrong.evaluate(here, rule).apply);
        }
    }
}

#[test]
fn restored_summaries_cannot_revive_blocked_rules_or_missing_revisions() {
    let owner = owner();
    let rule = rule(&owner);
    let next = Case {
        scope: rule.scope,
        id: "third",
    };
    let records = [
        direct(rule, "a"),
        direct(rule, "b"),
        Correction {
            origin: Origin::Summary,
            ..direct(rule, "c")
        },
    ];
    for current in [&records[..2], &records[..]] {
        let core = Core {
            decisions: &[(rule, Status::Approved)],
            ..snapshot(current)
        };
        assert!(core.evaluate(next, rule).apply);
        for status in [Status::Conflict, Status::Withdrawn] {
            let blocked = Core {
                decisions: &[(rule, status), (rule, Status::Approved)],
                ..snapshot(current)
            };
            for id in ["first", "third"] {
                let result = blocked.evaluate(Case { id, ..next }, rule);
                assert!(!result.apply && !result.propose);
            }
        }
        let resumed = Core {
            original_case: &|_, src| (src == &source("a")).then_some("first"),
            ..core
        };
        let result = resumed.evaluate(next, rule);
        assert_eq!(result.basis, [&source("a")]);
        assert!(!result.apply && !result.propose);
        let denied = Core {
            decisions: &[],
            ..core
        };
        assert!(!denied.evaluate(next, rule).apply);
    }
}

#[test]
fn mood_only_changes_owner_phrasing_and_workers_receive_approved_essentials() {
    let owner = owner();
    let rule = rule(&owner);
    let case = Case {
        scope: rule.scope,
        id: "third",
    };
    let records = [direct(rule, "a"), direct(rule, "b")];
    let core = Core {
        decisions: &[(rule, Status::Approved)],
        ..snapshot(&records)
    };
    let item = |id, content| Material {
        case,
        source: source(id),
        content,
    };
    let materials = [
        item("a", Content::RequiredTask("verify totals by noon")),
        Material {
            source: SourceRef {
                id: "a".into(),
                revision: 2,
            },
            ..item("a", Content::RequiredTask("new unapproved revision"))
        },
        item("b", Content::RequiredTask("restricted rows")),
        item("c", Content::OptionalTask("background")),
        item("d", Content::Private("relationship and private memory")),
        Material {
            case: Case {
                id: "other",
                ..case
            },
            ..item("e", Content::RequiredTask("other case"))
        },
    ];
    let run = |mood| {
        let phrasing = Phrasing {
            owner: &owner,
            voice: "private voice",
            mood,
        };
        let work = core.evaluate(case, rule);
        let inputs = ["w1", "w2", "w3"].map(|worker| {
            worker_input(case, worker, &materials, |target, who, src| {
                case == target && who == worker && who != "w3" && src.revision == 1 && src.id != "b"
            })
        });
        let stranger = Owner::new("product", "other", "agent").unwrap();
        assert!(phrasing.render(&stranger).is_none());
        (phrasing.render(&owner).unwrap(), work, inputs)
    };
    let (warm, work, inputs) = run(Mood::Cheerful);
    let (quiet, same_work, same_inputs) = run(Mood::Subdued);
    assert_ne!(warm, quiet);
    assert!(warm.contains("private voice") && quiet.contains("private voice"));
    assert!(work.apply);
    assert_eq!(work, same_work);
    assert_eq!(inputs, same_inputs);
    assert_eq!(
        inputs,
        [
            vec!["verify totals by noon"],
            vec!["verify totals by noon"],
            vec![]
        ]
    );
}

#[test]
fn only_a_method_can_reach_another_explicitly_approved_audience() {
    let owner = owner();
    for kind in [
        Kind::Method,
        Kind::Greeting,
        Kind::Personal,
        Kind::Promise,
        Kind::Ambiguous,
    ] {
        let original = Rule {
            kind,
            ..rule(&owner)
        };
        let target = Rule {
            scope: Scope {
                recipient: "r2",
                ..original.scope
            },
            ..original
        };
        let case = Case {
            scope: target.scope,
            id: "first",
        };
        let records = [direct(original, "a"), direct(original, "b")];
        let core = Core {
            decisions: &[(original, Status::Approved), (target, Status::Approved)],
            original_case: &|for_rule, src| {
                assert_eq!(for_rule, target);
                Some(if src.id == "a" { "first" } else { "second" })
            },
            ..snapshot(&records)
        };
        let evaluation = core.evaluate(case, original);
        assert_eq!(evaluation.apply, kind == Kind::Method);
        assert!(!evaluation.propose);
        let denied = Core {
            original_case: &|_, src| (src.id == "a").then_some("first"),
            ..core
        };
        assert!(!denied.evaluate(case, original).apply);
    }
}

#[test]
fn rejected_or_changed_latest_revision_never_falls_back_to_an_older_correction() {
    let owner = owner();
    let rule = rule(&owner);
    let here = Case {
        scope: rule.scope,
        id: "first",
    };
    let later = Case {
        id: "third",
        ..here
    };
    let mut newest = direct(rule, "a");
    newest.source.revision = 2;
    for changed in [false, true] {
        if changed {
            newest.rule.change = "Group by amount";
        }
        let mut records = [direct(rule, "a"), newest.clone(), direct(rule, "b")];
        for _ in 0..2 {
            let pending = Core {
                original_case: &|_, source| match (source.id.as_str(), source.revision) {
                    ("a", 1) => Some("first"),
                    ("b", 1) => Some("second"),
                    _ => None,
                },
                ..snapshot(&records)
            };
            let result = pending.evaluate(here, rule);
            assert_eq!(result.basis, [&source("b")]);
            assert!(!result.apply && !result.propose);
            let approved = Core {
                decisions: &[(rule, Status::Approved)],
                ..pending
            };
            assert!(!approved.evaluate(later, rule).apply);
            records.reverse();
        }
    }
}
