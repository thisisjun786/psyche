// SPDX-License-Identifier: AGPL-3.0-only
use psys_behavior::adaptation::{
    Case, Core, Correction, Generalization, Kind, Origin, Rule, Scope, Status, Verdict,
};
use psys_outlets::{
    At, BoxFuture, Cancel, Owner, judgment::*, outlets::SourceRef, seat_test::block,
};
use std::sync::Mutex;

const DATE: &str = "Group by date";
const AMOUNT: &str = "Group by amount";
const ROUND: &str = "Round to cents";

/// Conflict answers are looked up by the other correction's text.
struct Judge {
    general: JudgmentOutcome,
    conflict: fn(&str) -> JudgmentOutcome,
    batches: Mutex<Vec<Vec<JudgmentQuestion>>>,
}

impl Judge {
    fn new(general: JudgmentOutcome, conflict: fn(&str) -> JudgmentOutcome) -> Self {
        Self {
            general,
            conflict,
            batches: Mutex::default(),
        }
    }
    fn calls(&self) -> usize {
        self.batches.lock().unwrap().len()
    }
}

impl JudgmentOutlet for Judge {
    fn judge<'a>(
        &'a self,
        request: JudgmentBatchRequest,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<JudgmentOutcome>, JudgmentError>> {
        request.validate().unwrap();
        let answers = request
            .questions
            .iter()
            .map(|q| {
                assert_eq!(q.primitive, Primitive::Noul);
                if q.prompt.contains("conflict") {
                    (self.conflict)(&q.prompt)
                } else {
                    self.general.clone()
                }
            })
            .collect();
        self.batches.lock().unwrap().push(request.questions);
        Box::pin(async { Ok(answers) })
    }
}

fn yes(yes: f32) -> JudgmentOutcome {
    Ok(Judgment::Noul { yes })
}

fn owner() -> Owner {
    Owner::new("product", "account", "agent").unwrap()
}

fn rule<'a>(owner: &'a Owner, change: &'a str) -> Rule<'a> {
    Rule {
        scope: Scope {
            owner,
            recipient: "r1",
            task_class: "statement",
        },
        kind: Kind::Method,
        change,
    }
}

fn direct<'a>(rule: Rule<'a>, id: &str) -> Correction<'a> {
    Correction {
        rule,
        source: SourceRef {
            id: id.into(),
            revision: 1,
        },
        origin: Origin::Direct,
        lasting: false,
    }
}

fn core<'a>(corrections: &'a [Correction<'a>], decisions: &'a [(Rule<'a>, Status)]) -> Core<'a> {
    Core {
        corrections,
        decisions,
        repetitions: 2,
        original_case: &|_, src| match src.id.as_str() {
            "a" => Some("first"),
            "b" => Some("second"),
            "c" => Some("third"),
            _ => None,
        },
    }
}

fn scope(owner: &Owner) -> JudgmentScope {
    JudgmentScope {
        owner: owner.clone(),
        visibility_scope: "r1".into(),
        reference_timestamp: At(0),
        source_revision: 1,
        model_path: "judge".into(),
        deadline: At(u64::MAX),
    }
}

fn check<'a>(core: &Core<'a>, rule: Rule<'_>, judge: &Judge) -> Generalization<'a> {
    let case = Case {
        scope: rule.scope,
        id: "next",
    };
    let bound = scope(rule.scope.owner);
    block(core.generalize(case, rule, judge, bound, 0.8, &Cancel::default())).unwrap()
}

#[test]
fn a_repeated_general_correction_without_conflict_is_supported() {
    let owner = owner();
    let date = rule(&owner, DATE);
    let records = [
        direct(date, "a"),
        direct(date, "b"),
        direct(rule(&owner, ROUND), "c"),
    ];
    let core = core(&records, &[]);
    let judge = Judge::new(yes(0.95), |_| yes(0.05));
    let result = check(&core, date, &judge);
    assert_eq!(result.verdict, Verdict::Supported);
    assert_eq!(result.basis, [&records[0].source, &records[1].source]);
    assert!(result.conflicts.is_empty());
    assert_eq!(judge.calls(), 1);
    let sent = judge.batches.lock().unwrap();
    assert_eq!(sent[0].len(), 2);
    assert!(sent[0].iter().all(|q| q.depends_on.is_none()));

    // Advice is not a decision: only the core's approval applies the rule.
    let next = Case {
        scope: date.scope,
        id: "next",
    };
    assert!(!core.evaluate(next, date).apply);
}

#[test]
fn a_judged_conflict_vetoes_however_general_the_rule_looks() {
    let owner = owner();
    let date = rule(&owner, DATE);
    let records = [
        direct(date, "a"),
        direct(date, "b"),
        direct(rule(&owner, AMOUNT), "c"),
    ];
    let judge = || Judge::new(yes(1.), |prompt| yes(f32::from(prompt.contains(AMOUNT))));
    for decisions in [&[][..], &[(date, Status::Approved)]] {
        let result = check(&core(&records, decisions), date, &judge());
        assert_eq!(result.verdict, Verdict::Conflict);
        assert_eq!(result.conflicts, [AMOUNT]);
    }
    // An approved rule in this scope counts without its original correction.
    let approved = [(rule(&owner, AMOUNT), Status::Approved)];
    let result = check(&core(&records[..2], &approved), date, &judge());
    assert_eq!(result.verdict, Verdict::Conflict);
}

#[test]
fn an_explicit_conflict_or_withdrawal_vetoes_without_asking() {
    let owner = owner();
    let date = rule(&owner, DATE);
    let records = [direct(date, "a"), direct(date, "b")];
    for (status, verdict) in [
        (Status::Conflict, Verdict::Conflict),
        (Status::Withdrawn, Verdict::Hold),
    ] {
        let judge = Judge::new(yes(1.), |_| yes(0.));
        for decisions in [
            [(date, status), (date, Status::Approved)],
            [(date, Status::Approved), (date, status)],
        ] {
            let result = check(&core(&records, &decisions), date, &judge);
            assert_eq!(result.verdict, verdict);
            assert!(result.basis.is_empty());
        }
        assert_eq!(judge.calls(), 0);
    }
}

#[test]
fn doubt_about_either_question_holds() {
    let owner = owner();
    let date = rule(&owner, DATE);
    let records = [
        direct(date, "a"),
        direct(date, "b"),
        direct(rule(&owner, AMOUNT), "c"),
    ];
    let core = core(&records, &[]);
    for judge in [
        Judge::new(yes(0.02), |_| yes(0.)),
        Judge::new(yes(0.7), |_| yes(0.)),
        Judge::new(Err(FallbackReason::LowConfidence), |_| yes(0.)),
        Judge::new(yes(1.), |_| Err(FallbackReason::TimedOut)),
        Judge::new(yes(1.), |_| Err(FallbackReason::Unconfigured)),
        Judge::new(yes(1.), |_| yes(0.4)),
        Judge::new(yes(1.), |_| yes(0.6)),
        Judge::new(yes(1.), |_| yes(f32::NAN)),
    ] {
        assert_eq!(check(&core, date, &judge).verdict, Verdict::Hold);
    }
}

#[test]
fn a_one_off_is_never_promoted_and_costs_nothing() {
    let owner = owner();
    let date = rule(&owner, DATE);
    let records = [direct(date, "a")];
    let judge = Judge::new(yes(1.), |_| yes(0.));
    let result = check(&core(&records, &[]), date, &judge);
    assert_eq!(result.verdict, Verdict::Hold);
    assert_eq!(judge.calls(), 0);
}

#[test]
fn only_current_visible_corrections_for_the_same_work_are_compared() {
    let owner = owner();
    let colleague = Owner::new("product", "account", "colleague").unwrap();
    let date = rule(&owner, DATE);
    let amount = rule(&owner, AMOUNT);
    let elsewhere = |scope| Rule { scope, ..amount };
    let mut revised = direct(rule(&owner, ROUND), "c");
    revised.source.revision = 2;
    let unrelated = [
        direct(rule(&colleague, AMOUNT), "c"),
        direct(
            elsewhere(Scope {
                task_class: "letter",
                ..date.scope
            }),
            "c",
        ),
        // The core cannot resolve this original for the target audience.
        direct(amount, "hidden"),
        Correction {
            origin: Origin::Summary,
            ..direct(amount, "b")
        },
        // Superseded by the newer revision of the same source.
        direct(amount, "c"),
        // Private to another recipient.
        Correction {
            rule: Rule {
                kind: Kind::Personal,
                change: "Private preference",
                ..elsewhere(Scope {
                    recipient: "r2",
                    ..date.scope
                })
            },
            ..revised.clone()
        },
    ];
    let mut records = vec![direct(date, "a"), direct(date, "b"), revised];
    records.extend(unrelated);
    let judge = Judge::new(yes(1.), |prompt| {
        assert!(!prompt.contains(AMOUNT) && !prompt.contains("Private"));
        yes(0.)
    });
    let result = check(&core(&records, &[]), date, &judge);
    assert_eq!(result.verdict, Verdict::Supported);
    assert_eq!(judge.batches.lock().unwrap()[0].len(), 2);

    // A withdrawn correction no longer objects.
    let records = [direct(date, "a"), direct(date, "b"), direct(amount, "c")];
    let judge = Judge::new(yes(1.), |_| yes(1.));
    let withdrawn = [(amount, Status::Withdrawn)];
    let result = check(&core(&records, &withdrawn), date, &judge);
    assert_eq!(result.verdict, Verdict::Supported);
}

#[test]
fn too_many_corrections_to_compare_hold_instead_of_dropping_some() {
    let owner = owner();
    let date = rule(&owner, DATE);
    let changes: Vec<String> = (0..=psys_behavior::CANDIDATE_LIMIT)
        .map(|i| format!("Change {i}"))
        .collect();
    let mut records = vec![direct(date, "a"), direct(date, "b")];
    records.extend(changes.iter().map(|c| direct(rule(&owner, c), c)));
    let core = Core {
        original_case: &|_, src| Some(if src.id == "a" { "first" } else { "second" }),
        ..core(&records, &[])
    };
    let judge = Judge::new(yes(1.), |_| yes(0.));
    assert_eq!(check(&core, date, &judge).verdict, Verdict::Hold);
    assert_eq!(judge.calls(), 0);
}

#[test]
fn a_foreign_snapshot_or_cancelled_turn_is_an_error() {
    let owner = owner();
    let colleague = Owner::new("product", "account", "colleague").unwrap();
    let date = rule(&owner, DATE);
    let records = [direct(date, "a"), direct(date, "b")];
    let core = core(&records, &[]);
    let judge = Judge::new(yes(1.), |_| yes(0.));
    let case = Case {
        scope: date.scope,
        id: "next",
    };
    let cancelled = Cancel::default();
    cancelled.cancel();
    for (bound, cancel, error) in [
        (
            scope(&colleague),
            Cancel::default(),
            JudgmentError::InvalidRequest,
        ),
        (scope(&owner), cancelled, JudgmentError::Cancelled),
    ] {
        let result = block(core.generalize(case, date, &judge, bound, 0.8, &cancel));
        assert_eq!(result.unwrap_err(), error);
    }
    assert_eq!(judge.calls(), 0);
}

#[test]
fn hosts_can_spawn_the_check() {
    fn send<T: Send>(_: T) {}
    let owner = owner();
    let date = rule(&owner, DATE);
    let records = [direct(date, "a"), direct(date, "b")];
    let judge = Judge::new(yes(1.), |_| yes(0.));
    let case = Case {
        scope: date.scope,
        id: "next",
    };
    let cancel = Cancel::default();
    send(core(&records, &[]).generalize(case, date, &judge, scope(&owner), 0.8, &cancel));
}

#[test]
fn decisions_count_only_for_the_audience_they_name() {
    let owner = owner();
    let date = rule(&owner, DATE);
    let amount = rule(&owner, AMOUNT);
    let elsewhere = Scope {
        recipient: "r2",
        ..date.scope
    };
    let moved = |rule| Rule {
        scope: elsewhere,
        ..rule
    };
    let next = Case {
        scope: elsewhere,
        id: "next",
    };
    let ask = |core: &Core<'_>, judge: &Judge| {
        let bound = scope(&owner);
        block(core.generalize(next, date, judge, bound, 0.8, &Cancel::default()))
            .unwrap()
            .verdict
    };
    let records = [direct(date, "a"), direct(date, "b"), direct(amount, "c")];
    let approved = [(date, Status::Approved), (moved(date), Status::Approved)];
    let objects = || Judge::new(yes(1.), |_| yes(1.));

    // Recorded only for the audience in question.
    let recorded = [approved[0], approved[1], (moved(date), Status::Conflict)];
    let judge = objects();
    assert_eq!(ask(&core(&records, &recorded), &judge), Verdict::Conflict);
    assert_eq!(judge.calls(), 0);

    // The other correction objects until it is withdrawn for this audience.
    assert_eq!(
        ask(&core(&records, &approved), &objects()),
        Verdict::Conflict
    );
    let withdrawn = [approved[0], approved[1], (moved(amount), Status::Withdrawn)];
    assert_eq!(
        ask(&core(&records, &withdrawn), &objects()),
        Verdict::Supported
    );

    // An approval for someone else is not visible here without its original.
    let foreign = [(moved(amount), Status::Approved)];
    let result = check(&core(&records[..2], &foreign), date, &objects());
    assert_eq!(result.verdict, Verdict::Supported);
}
