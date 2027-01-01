// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use psys_permission::Decision;
use psys_session_journal::{MASKED_ARGUMENTS, Refused, Store, WITHDRAWN};

const OLD: &str = "old-green-fern";
const KEEP: &str = "no calls before ten";

struct Permit;
impl Rules for Permit {
    fn may(&self, _: &SessionKey, _: &Call, _: bool) -> Option<bool> {
        Some(true)
    }
}

#[tokio::test]
async fn erasure_preserves_identity_approval_and_the_live_writer_across_replacement() {
    let dir = Folder::new("purge");
    let db = Sessions::at(&dir.0);
    let gate = Gate::new(Box::new(Permit));
    let run = RunId(1);
    let mut s = Session::open(key(), run, &gate, db.create(&key()).unwrap())
        .await
        .unwrap();
    let path = dir.journal();
    let stale_handle = db.resume(&key()).unwrap();
    s.record(Entry::Opened(Box::new(settings(Format::Responses))))
        .await
        .unwrap();
    let cut = say(&mut s, 1, OLD).await;
    let source = s.line_source(&s.items().unwrap()[1], 0);
    let derived = Note {
        text: "earlier interpretation".into(),
        seen: Seen::Everyone,
        from: vec![source.clone()],
    };
    s.record(Entry::Note("recall".into(), derived.clone()))
        .await
        .unwrap();
    let args = format!(r#"{{"q":"{OLD}"}}"#);
    let call = Call {
        act: Act {
            id: 0,
            rev: 1,
            kind: Kind::Read,
        },
        tool: "read".into(),
        args: args.clone(),
    };
    let grant = || {
        let Decision::Allowed(token) = gate.decide(&key(), run, call.clone(), None) else {
            panic!()
        };
        token
    };
    let question = QuestionId(2);
    s.record_batch(vec![
        Entry::Answer {
            request: 1,
            attempt: 1,
            answer: Answer {
                blocks: vec![
                    Block::Text(format!("You said “{OLD}”. {KEEP}")),
                    Block::Opaque {
                        provider: Format::Responses.name().into(),
                        model: "model".into(),
                        raw: Json(r#"{"type":"reasoning","note":"old-green-\u0066ern"}"#.into()),
                    },
                    Block::Call {
                        id: "read".into(),
                        item_id: None,
                        tool: "read".into(),
                        args: Json(args),
                    },
                ],
                end: Some(Stop::Calls),
                native_stop: None,
            },
        },
        Entry::Question {
            id: question,
            call_id: "read".into(),
            call: call.clone(),
            why: QuestionWhy::Permission,
        },
        Entry::QuestionClosed {
            id: question,
            yes: true,
        },
    ])
    .await
    .unwrap();
    s.begin(vec![grant()]).await.unwrap();
    let result = s
        .record(Entry::ToolResult {
            id: "read".into(),
            text: format!("{KEEP} {OLD}"),
            how: How::Done,
            view: 0..KEEP.len(),
            from: vec![],
            gaps: Vec::new(),
            repeats: Vec::new(),
            files: Vec::new(),
        })
        .await
        .unwrap();
    s.record(Entry::RebuildProgress {
        target: cut,
        upto: cut,
        summary: "stale checkpoint".into(),
        from: vec![],
    })
    .await
    .unwrap();
    s.record(Entry::Shortened(Shortened {
        cut: result.seq,
        summary: "stale interpretation".into(),
        from: vec![],
        notes: vec![derived],
        views: vec![(result.seq, 0..KEEP.len())],
        anchors: Anchors::default(),
        reason: "budget".into(),
        marked: false,
    }))
    .await
    .unwrap();
    s.record(Entry::Ended {
        why: "done".into(),
        answer: Some(format!("{OLD}, {KEEP}")),
    })
    .await
    .unwrap();
    s.record(Entry::Withdrawn {
        source: source.clone(),
    })
    .await
    .unwrap();
    let identity = |s: &Session<SessionStore>| {
        s.items()
            .unwrap()
            .iter()
            .map(|i| (i.seq, i.run, i.at, i.revision))
            .collect::<Vec<_>>()
    };
    let before = identity(&s);
    let raw = fs::read_to_string(&path).unwrap();
    assert!(raw.matches(OLD).count() >= 6);
    assert!(raw.contains("earlier interpretation") && raw.contains("stale checkpoint"));
    s.purge_withdrawals(std::slice::from_ref(&source))
        .await
        .unwrap();
    assert_eq!(identity(&s), before);
    assert!(matches!(
        stale_handle.open(key()).await,
        Err(StoreError::Unsure(_))
    ));
    assert!(matches!(
        db.resume(&key()).unwrap().open(key()).await,
        Err(StoreError::Taken)
    ));
    assert!(matches!(
        s.begin(vec![grant()]).await,
        Err(Refused::Duplicate)
    ));
    let once = fs::read(&path).unwrap();
    s.purge_withdrawals(std::slice::from_ref(&source))
        .await
        .unwrap();
    assert_eq!(fs::read(&path).unwrap(), once);
    drop(s);
    let mut reopened = Session::open(key(), run, &gate, db.resume(&key()).unwrap())
        .await
        .unwrap();
    assert_eq!(identity(&reopened), before);
    assert!(reopened.rebuild_progress(cut).is_none());
    assert!(reopened.items().unwrap().iter().any(
        |i| matches!(&i.event, Entry::ToolResult { text, view, .. } if &text[view.clone()] == KEEP)
    ));
    assert!(reopened.items().unwrap().iter().any(
        |i| matches!(&i.event, Entry::Shortened(s) if s.views == [(result.seq, 0..KEEP.len())])
    ));
    assert!(
        reopened.items().unwrap().iter().any(
            |i| matches!(&i.event, Entry::QuestionClosed { id, yes: true } if *id == question)
        )
    );
    assert!(
        reopened
            .read()
            .iter()
            .any(|l| l.0.contains("allowed") && l.0.contains("_psyche_masked"))
    );
    assert!(reopened.items().unwrap().iter().any(
        |i| matches!(&i.event, Entry::Question { call, .. } if call.args == MASKED_ARGUMENTS)
    ));
    assert!(
        db.entries(&key())
            .unwrap()
            .summary_trace()
            .latest()
            .unwrap()
            .text
            .is_empty()
    );
    reopened.note(&format!("late echo {OLD}")).await.unwrap();
    reopened
        .record(Entry::Note(
            "recall".into(),
            Note {
                text: "late derivative".into(),
                from: vec![source],
                seen: Seen::Everyone,
            },
        ))
        .await
        .unwrap();
    say(&mut reopened, 2, KEEP).await;
    drop(reopened);
    let raw = fs::read_to_string(&path).unwrap();
    assert!(raw.contains(KEEP) && raw.contains(WITHDRAWN));
    for text in [
        OLD,
        "stale interpretation",
        "stale checkpoint",
        "earlier interpretation",
        "late derivative",
        "old-green-",
    ] {
        assert!(!raw.contains(text), "surviving text: {text}");
        assert!(!format!("{:?}", db.history(&key()).unwrap()).contains(text));
    }
}

#[tokio::test]
async fn a_busy_fork_stops_erasure_until_the_writer_reopens() {
    let dir = Folder::new("purge-busy");
    let db = Sessions::at(&dir.0);
    let mut s = start(&db).await;
    let source = s.line_source(&s.items().unwrap()[1], 0);
    let fork = db.fork(&key(), 11, "busy").await.unwrap();
    let busy = resume(&db, &fork).await;
    let original = busy.read().to_vec();
    s.record(Entry::Withdrawn {
        source: source.clone(),
    })
    .await
    .unwrap();
    assert_eq!(
        s.purge_withdrawals(std::slice::from_ref(&source)).await,
        Err(StoreError::Taken)
    );
    assert!(s.note("cannot continue").await.is_err());
    assert_eq!(busy.read(), original);
    drop((busy, s));
    let mut retry = resume(&db, &key()).await;
    retry.purge_withdrawals(&[source]).await.unwrap();
    drop(retry);
    for k in [key(), fork] {
        let reopened = resume(&db, &k).await;
        assert!(reopened.read().iter().all(|l| !l.0.contains("original")));
    }
}

#[tokio::test]
async fn saved_evidence_with_a_copy_cannot_be_silently_lost_or_ignored() {
    let dir = Folder::new("purge-tail");
    let db = Sessions::at(&dir.0);
    let mut s = start(&db).await;
    let source = s.line_source(&s.items().unwrap()[1], 0);
    let path = dir.journal();
    let tail = path.with_extension("jsonl.torn.0");
    fs::write(&tail, "possibly confirmed original\n").unwrap();
    s.record(Entry::Withdrawn {
        source: source.clone(),
    })
    .await
    .unwrap();
    let before = fs::read(&path).unwrap();
    assert!(matches!(
        s.purge_withdrawals(&[source]).await,
        Err(StoreError::Unsure(_))
    ));
    assert_eq!(fs::read(&path).unwrap(), before);
    assert_eq!(
        fs::read_to_string(&tail).unwrap(),
        "possibly confirmed original\n"
    );
    drop(s);
    assert_eq!(resume(&db, &key()).await.doubtful_tail(), Some(0));
}

#[tokio::test]
async fn opening_notes_follow_sources_across_sessions_and_stop_at_the_owner_boundary() {
    let dir = Folder::new("purge-other");
    let db = Sessions::at(&dir.0);
    let mut original = start(&db).await;
    let source = original.line_source(&original.items().unwrap()[1], 0);
    let affected = SessionKey {
        name: "second".into(),
        ..key()
    };
    let unrelated = SessionKey {
        name: "third".into(),
        ..key()
    };
    let other = SessionKey {
        owner: Owner::new("desk", "another", "agent").unwrap(),
        ..key()
    };
    let mut snapshots = Vec::new();
    for target in [&affected, &unrelated, &other] {
        let gate = Gate::new(Box::new(Deny));
        let mut s = Session::open(target.clone(), RunId(1), &gate, db.create(target).unwrap())
            .await
            .unwrap();
        let mut opening = settings(Format::Messages);
        opening.affinity = target.clone();
        let note = Note {
            text: if target == &unrelated {
                KEEP.into()
            } else {
                "a dependent observation".into()
            },
            seen: Seen::ModelOnly,
            from: if target == &unrelated {
                vec![]
            } else {
                vec![source.clone()]
            },
        };
        s.record_batch(vec![
            Entry::Opened(Box::new(opening)),
            Entry::Note("recall".into(), note),
        ])
        .await
        .unwrap();
        say(&mut s, 1, KEEP).await;
        snapshots.push(s.read().to_vec());
    }
    original
        .record(Entry::Withdrawn {
            source: source.clone(),
        })
        .await
        .unwrap();
    original.purge_withdrawals(&[source]).await.unwrap();
    let reopened = resume(&db, &affected).await;
    assert!(
        reopened
            .read()
            .iter()
            .all(|l| !l.0.contains("dependent observation"))
    );
    assert!(reopened.read().iter().any(|l| l.0.contains(KEEP)));
    assert_eq!(resume(&db, &unrelated).await.read(), snapshots[1]);
    assert_eq!(resume(&db, &other).await.read(), snapshots[2]);
}

#[tokio::test]
async fn a_later_instruction_can_independently_establish_a_discarded_inference() {
    let dir = Folder::new("purge-independent");
    let db = Sessions::at(&dir.0);
    let mut s = start(&db).await;
    let lost = s.line_source(&s.items().unwrap()[1], 0);
    let note = |from| {
        Entry::Note(
            "recall".into(),
            Note {
                text: KEEP.into(),
                from: vec![from],
                seen: Seen::Everyone,
            },
        )
    };
    let derived = s.record(note(lost.clone())).await.unwrap().seq;
    let later = say(&mut s, 2, KEEP).await;
    let separate = s.record(note(source(9))).await.unwrap().seq;
    s.record(Entry::Withdrawn {
        source: lost.clone(),
    })
    .await
    .unwrap();
    s.purge_withdrawals(&[lost]).await.unwrap();
    drop(s);
    let history = db.history(&key()).unwrap();
    assert!(!history.iter().any(|item| item.seq == derived));
    assert!(
        history
            .iter()
            .any(|i| i.seq == later - 1 && matches!(&i.event, Entry::Words(m) if m.text == KEEP))
    );
    assert!(history.iter().any(|i| i.seq == separate
        && matches!(&i.event, Entry::Note(_, n) if n.text == KEEP && n.from == [source(9)])));
}

#[tokio::test]
async fn forgetting_a_fork_only_line_protects_late_replies_in_the_requesting_session() {
    let dir = Folder::new("purge-requester");
    let db = Sessions::at(&dir.0);
    let mut root = start(&db).await;
    let fork = db.fork(&key(), 11, "branch").await.unwrap();
    let mut branch = resume(&db, &fork).await;
    let placed = say(&mut branch, 2, OLD).await;
    let source = branch.line_source(
        branch
            .items()
            .unwrap()
            .iter()
            .find(|i| i.seq == placed - 1)
            .unwrap(),
        0,
    );
    drop(branch);
    root.record(Entry::Withdrawn {
        source: source.clone(),
    })
    .await
    .unwrap();
    root.purge_withdrawals(&[source]).await.unwrap();
    drop(root);
    let mut reopened = resume(&db, &key()).await;
    reopened.note(&format!("echo {OLD}")).await.unwrap();
    assert!(reopened.read().iter().all(|l| !l.0.contains(OLD)));
    assert!(
        resume(&db, &fork)
            .await
            .read()
            .iter()
            .all(|l| !l.0.contains(OLD))
    );
}

#[tokio::test]
async fn a_split_echo_is_erased_without_changing_user_words_or_recovery_state() {
    let dir = Folder::new("purge-split");
    let db = Sessions::at(&dir.0);
    let mut s = start(&db).await;
    let seq = say(&mut s, 2, "StillRunning").await - 1;
    let source = s.line_source(s.items().unwrap().iter().find(|i| i.seq == seq).unwrap(), 0);
    let later = say(&mut s, 3, "Explain StillRunning tomorrow").await - 1;
    s.record(Entry::Answer {
        request: 2,
        attempt: 1,
        answer: Answer {
            blocks: vec![
                Block::Text("It said Still".into()),
                Block::Text("Running.".into()),
            ],
            end: Some(Stop::Done),
            native_stop: None,
        },
    })
    .await
    .unwrap();
    s.record(Entry::Ended {
        why: "StillRunning".into(),
        answer: Some("It said StillRunning.".into()),
    })
    .await
    .unwrap();
    s.record(Entry::Withdrawn {
        source: source.clone(),
    })
    .await
    .unwrap();
    s.purge_withdrawals(&[source]).await.unwrap();
    drop(s);
    let reopened = resume(&db, &key()).await;
    let items = reopened.items().unwrap();
    assert!(items.iter().any(|i| i.seq == later
        && matches!(&i.event,
        Entry::Words(m) if m.text == "Explain StillRunning tomorrow")));
    assert!(items.iter().any(|i| matches!(&i.event,
        Entry::Ended { why, answer: Some(a) } if why == "StillRunning" && !a.contains("StillRunning"))));
    let answer = items
        .iter()
        .find_map(|i| match &i.event {
            Entry::Answer {
                request: 2, answer, ..
            } => Some(answer),
            _ => None,
        })
        .unwrap();
    let visible: String = answer
        .blocks
        .iter()
        .filter_map(|b| match b {
            Block::Text(t) => Some(t.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(visible, format!("It said {WITHDRAWN}."));
}

const TEST_CALL: &str = r#"{"command":"cargo test -p login"}"#;

async fn withdraw(s: &mut Session<SessionStore>, seq: u64) {
    let item = s.items().unwrap().iter().find(|i| i.seq == seq).unwrap();
    let source = s.line_source(item, 0);
    s.record(Entry::Withdrawn {
        source: source.clone(),
    })
    .await
    .unwrap();
    s.purge_withdrawals(&[source]).await.unwrap();
}

/// What the tool would receive for the given arguments.
fn passed(s: &Session<SessionStore>, args: &str) -> String {
    let mut call = Call {
        act: Act {
            id: 0,
            rev: 1,
            kind: Kind::Outward,
        },
        tool: "shell".into(),
        args: args.into(),
    };
    s.redact_call(&mut call);
    call.args
}

#[tokio::test]
async fn a_restated_phrase_runs_again_now_and_after_every_restart() {
    let dir = Folder::new("purge-restate");
    let db = Sessions::at(&dir.0);
    let mut s = start(&db).await;
    let first = say(&mut s, 2, "Fix the login bug.\ncargo test").await - 1;
    withdraw(&mut s, first).await;
    assert_eq!(passed(&s, TEST_CALL), MASKED_ARGUMENTS);
    drop(s);
    let mut s = resume(&db, &key()).await;
    assert_eq!(passed(&s, TEST_CALL), MASKED_ARGUMENTS);

    let again = say(&mut s, 3, "Please run cargo test again").await - 1;
    assert_eq!(passed(&s, TEST_CALL), TEST_CALL);
    // The rest of the withdrawn message stays withdrawn.
    let other = r#"{"task":"Fix the login bug"}"#;
    assert_eq!(passed(&s, other), MASKED_ARGUMENTS);
    let ran = s
        .record(Entry::Answer {
            request: 2,
            attempt: 1,
            answer: Answer {
                blocks: vec![Block::Text("I ran cargo test.".into())],
                end: Some(Stop::Done),
                native_stop: None,
            },
        })
        .await
        .unwrap()
        .seq;
    drop(s);
    let mut s = resume(&db, &key()).await;
    assert_eq!(passed(&s, TEST_CALL), TEST_CALL);
    assert_eq!(passed(&s, other), MASKED_ARGUMENTS);

    // Another withdrawal sweeps the whole journal, and keeps the phrase.
    let unrelated = say(&mut s, 4, OLD).await - 1;
    withdraw(&mut s, unrelated).await;
    let kept = |s: &Session<SessionStore>| {
        s.items().unwrap().iter().any(|i| {
            i.seq == ran
                && matches!(&i.event, Entry::Answer { answer, .. }
                    if answer.blocks == [Block::Text("I ran cargo test.".into())])
        })
    };
    assert!(kept(&s));
    assert_eq!(passed(&s, TEST_CALL), TEST_CALL);
    drop(s);
    let mut s = resume(&db, &key()).await;
    assert!(kept(&s));
    assert_eq!(passed(&s, TEST_CALL), TEST_CALL);
    assert_eq!(passed(&s, &format!(r#"{{"q":"{OLD}"}}"#)), MASKED_ARGUMENTS);

    // Without the message that restated it, the phrase is withdrawn again.
    withdraw(&mut s, again).await;
    assert!(!kept(&s));
    assert_eq!(passed(&s, TEST_CALL), MASKED_ARGUMENTS);
    drop(s);
    assert_eq!(
        passed(&resume(&db, &key()).await, TEST_CALL),
        MASKED_ARGUMENTS
    );
}

#[tokio::test]
async fn a_fork_from_before_the_restatement_restates_the_phrase_itself() {
    let dir = Folder::new("purge-restate-fork");
    let db = Sessions::at(&dir.0);
    let mut s = start(&db).await;
    let first = say(&mut s, 2, "Fix the login bug.\ncargo test").await - 1;
    withdraw(&mut s, first).await;
    say(&mut s, 3, "Please run cargo test again").await;
    let fork = db.fork(&key(), 11, "early").await.unwrap();
    let mut early = resume(&db, &fork).await;
    assert_eq!(passed(&early, TEST_CALL), MASKED_ARGUMENTS);
    say(&mut early, 4, "Run cargo test here too").await;
    drop(early);
    assert_eq!(passed(&resume(&db, &fork).await, TEST_CALL), TEST_CALL);
}
