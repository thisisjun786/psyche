use psyche_compact::{
    Budget, Error, Group, Protect, Summary, Trigger, fork, plan_groups, retained,
};

const SMALL: Budget = Budget {
    window: 100,
    reserve: 20,
    recent: 20,
};

fn history() -> Vec<Group<u64>> {
    (1..=10)
        .map(|id| Group {
            id,
            tokens: 10,
            protect: match id {
                2 => Some(Protect::Question),
                4 => Some(Protect::UnknownOutcome),
                6 => Some(Protect::OpenCall),
                _ => None,
            },
        })
        .collect()
}

#[test]
fn replay_after_two_cuts_preserves_unresolved_originals_and_later_appends() {
    let mut journal = history();
    let trigger = Trigger::Automatic { used: 100 };
    assert_eq!(
        plan_groups(&journal, SMALL, trigger),
        Err(Error::IncompleteBatch)
    );
    journal[5].protect = Some(Protect::Pending(vec!["call-6".into()]));
    let first = plan_groups(&journal, SMALL, trigger).unwrap().unwrap();
    let (cut, anchors, _) = first.finish(Some("first handoff".into())).unwrap();
    assert_eq!((cut, anchors.as_slice()), (9, &[2, 4, 6][..]));
    journal.extend((11..=18).map(|id| Group {
        id,
        tokens: 10,
        protect: None,
    }));
    let visible: Vec<_> = retained(&journal, &cut, &anchors)
        .unwrap()
        .into_iter()
        .cloned()
        .collect();
    let second = plan_groups(&visible, SMALL, trigger).unwrap().unwrap();
    let (cut, anchors, summary) = second.finish(Some("second handoff".into())).unwrap();
    assert!(summary.contains("call-6"));
    journal.push(Group {
        id: 19,
        tokens: 2,
        protect: None,
    });
    let restored = retained(&journal, &cut, &anchors).unwrap();
    assert_eq!(
        restored.iter().map(|g| g.id).collect::<Vec<_>>(),
        [2, 4, 6, 17, 18, 19]
    );
    assert_eq!(
        journal.iter().map(|g| g.id).collect::<Vec<_>>(),
        (1..=19).collect::<Vec<_>>()
    );
}

#[test]
fn invalid_frontiers_cannot_drop_a_pending_exchange() {
    let journal = history();
    for ids in [&[2, 6][..], &[2, 4, 6, 6], &[4, 2, 6], &[2, 4, 6, 9]] {
        assert!(matches!(
            retained(&journal, &9, ids),
            Err(Error::InvalidHistory)
        ));
    }
    assert!(matches!(fork(&journal, 6), Err(Error::InvalidHistory)));
    assert_eq!(
        fork(&journal, 5)
            .unwrap()
            .iter()
            .map(|g| g.id)
            .collect::<Vec<_>>(),
        [1, 2, 3, 4, 5]
    );
}

#[test]
fn manual_focus_reaches_summary_even_below_trigger_and_partial_answers_fail() {
    let journal = history();
    let groups = &journal[..5];
    assert!(
        plan_groups(groups, SMALL, Trigger::Automatic { used: 80 })
            .unwrap()
            .is_none()
    );
    let manual = Trigger::Manual {
        focus: "keep Ω-714",
    };
    let pending = plan_groups(groups, SMALL, manual).unwrap().unwrap();
    assert!(matches!(&pending.summary, Summary::Append(s) if s.contains("Ω-714")));
    assert_eq!(pending.finish(None), Err(Error::EmptySummary));
    let complete = plan_groups(groups, SMALL, manual).unwrap().unwrap();
    assert_eq!(
        complete.finish(Some("fixed Ω-714".into())).unwrap(),
        (4, vec![2], "fixed Ω-714".into())
    );
}

#[test]
fn rejection_recovers_locally_once_even_when_estimate_is_low() {
    let journal = history();
    let groups = &journal[..2];
    let first = Trigger::TooLong {
        already_reduced: false,
        previous: "",
    };
    let next = Trigger::TooLong {
        already_reduced: true,
        previous: "",
    };
    let recovery = plan_groups(groups, SMALL, first).unwrap().unwrap();
    assert_eq!(recovery.finish(None).unwrap().0, 2);
    assert_eq!(plan_groups(groups, SMALL, next), Err(Error::StillTooLong));
    assert_eq!(
        plan_groups(&groups[1..], SMALL, first),
        Err(Error::StillTooLong)
    );
}
