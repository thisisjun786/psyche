use psyche_compact::{Budget, Group, Protect, Summary, Trigger, plan_groups, retained};

#[test]
fn pending_child_survives_a_model_handoff_and_receives_its_late_result() {
    let mut originals = vec![
        "Use invoice VIOLET-59 for reconciliation.",
        "delegate call-71: Not finished. The result comes later as a message.",
        "routine checks complete",
        "continue reconciliation",
    ];
    let mut groups: Vec<_> = (0..originals.len())
        .map(|id| Group {
            id,
            tokens: 50,
            protect: (id == 1).then(|| Protect::Pending(vec!["call-71".into()])),
        })
        .collect();
    let cut = plan_groups(
        &groups,
        Budget {
            window: 220,
            reserve: 30,
            recent: 50,
        },
        Trigger::Automatic { used: 200 },
    )
    .unwrap()
    .unwrap();
    let Summary::Append(instruction) = &cut.summary else {
        panic!("a child with a recorded interim result still needs a model handoff");
    };
    assert!(instruction.contains("call-71"));
    let (first, anchors, summary) = cut.finish(Some("Invoice VIOLET-59.".into())).unwrap();
    assert!(summary.contains("call-71"));
    let before = retained(&groups, &first, &anchors)
        .unwrap()
        .iter()
        .map(|g| originals[g.id])
        .collect::<Vec<_>>();
    assert_eq!(before, [originals[1], originals[3]]);
    originals.push("delegate call-71 done: total 100");
    groups.push(Group {
        id: 4,
        tokens: 10,
        protect: None,
    });
    groups[1].protect = None;
    let restored = retained(&groups, &first, &anchors)
        .unwrap()
        .iter()
        .map(|g| originals[g.id])
        .collect::<Vec<_>>();
    assert!(restored.starts_with(&before));
    assert_eq!(restored[2], "delegate call-71 done: total 100");
    assert!(summary.contains("VIOLET-59"));
    assert_eq!(originals[0], "Use invoice VIOLET-59 for reconciliation.");
}
