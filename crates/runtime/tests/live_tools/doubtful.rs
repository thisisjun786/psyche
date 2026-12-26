// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use super::interruptions::{scenarios::scenario, settings};
use super::*;

fn die_before_settlement(path: &Path) {
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "doubtful::only_a_later_repeat_asks_for_unknown_outcome_consent",
        ])
        .env("PSYCHE_EXIT_AFTER_TAIL_REPAIR", path)
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(86));
}

async fn unknowns(path: &Path) -> Vec<String> {
    let file = FileStore::open(path).unwrap();
    let lines = file.open(key()).await.unwrap().lines;
    let mut result = vec![];
    let mut markers = 0;
    for line in lines {
        let record: serde_json::Value = serde_json::from_str(&line.0).unwrap();
        if record.get("settled_tail").is_some() {
            markers += 1;
        }
        let item = &record["item"];
        if matches!(item["kind"].as_str(), Some("tool_result" | "late_tool"))
            && item["data"]["how"] == "unknown"
        {
            assert_eq!(markers, 0);
            result.push(item["data"]["id"].as_str().unwrap().to_owned());
        }
    }
    assert_eq!(markers, 1);
    result
}

// Leave a complete, newline-terminated batch with a bad checksum. The
// process may have acted on the original contents before the damage.
pub(super) fn damage(path: &Path, marker: &str) {
    let journal = fs::read_to_string(path).unwrap();
    let mut prefix = String::new();
    for line in journal.split_inclusive('\n') {
        prefix.push_str(line);
        if line.contains(marker) {
            break;
        }
    }
    assert!(prefix.lines().last().unwrap().contains(marker));
    assert!(prefix.ends_with('\n'));
    let mut bytes = prefix.into_bytes();
    let last_hex = bytes.len() - 4;
    bytes[last_hex] = if bytes[last_hex] == b'0' { b'1' } else { b'0' };
    fs::write(path, bytes).unwrap();
}

async fn damaged_launch(tool: &'static str, expected: Outcome) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chat");
    run(&path, tool, false, How::Create).await;
    damage(&path, r#"\"launched\":"#);
    // Resume the model after its first proposal. A repeated read returns
    // the normal sample data, while the outward result must be unknown.
    let script = Script {
        tool,
        sends: AtomicUsize::new(1),
        recovering: expected == Outcome::Unknown,
    };
    let (parts, model, counts) = fixture(&path, script, false);
    let app = Icarus::new(parts);
    let live = app
        .open(key(), opening(tool), How::Resume, None)
        .await
        .unwrap();
    let mut events = live.events();
    if expected == Outcome::Done {
        assert!(matches!(
            next_action(&mut events).await,
            EventKind::ToolStarted { .. }
        ));
    }
    assert_eq!(
        next_action(&mut events).await,
        EventKind::ToolEnded {
            call_id: "call_1".into(),
            how: expected,
        }
    );
    assert_eq!(
        next_action(&mut events).await,
        EventKind::Ended {
            why: "Answer".into(),
            answer: Some("finished".into()),
        }
    );
    live.close().await.unwrap();
    let again = app
        .open(key(), opening(tool), How::Resume, None)
        .await
        .unwrap();
    again.close().await.unwrap();
    assert_eq!(
        counts.launches.load(SeqCst),
        usize::from(expected == Outcome::Done)
    );
    assert_eq!(
        counts.releases.load(SeqCst),
        usize::from(expected == Outcome::Done)
    );
    assert_eq!(model.sends.load(SeqCst), 2);
    let journal = fs::read_to_string(&path).unwrap();
    assert_eq!(journal.matches("settled_tail").count(), 1);
    if expected == Outcome::Unknown {
        assert_eq!(unknowns(&path).await, ["call_1"]);
        let batch = journal
            .lines()
            .find(|line| line.contains("settled_tail"))
            .unwrap();
        assert!(batch.contains(r#"\"kind\":\"tool_result\""#));
    }
}

#[tokio::test]
async fn a_damaged_launch_receipt_is_unknown_and_not_a_permission_question() {
    timeout(
        Duration::from_secs(5),
        damaged_launch("send", Outcome::Unknown),
    )
    .await
    .unwrap();
    timeout(
        Duration::from_secs(5),
        batch_recovery(&[&["send", "notify"]], false),
    )
    .await
    .unwrap();
}

struct AskNotify;
impl Rules for AskNotify {
    fn may(&self, _: &SessionKey, call: &Call, yes: bool) -> Option<bool> {
        (call.tool != "notify" || yes).then_some(true)
    }
}

async fn batch_recovery(turns: &'static [&'static [&'static str]], die: bool) {
    let batch = turns[0];
    let ask = batch[0] == "notify";
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chat");
    let (mut parts, original) = scenario(&path, turns, false);
    if ask {
        parts.gate = Gate::new(Box::new(AskNotify));
    }
    let live = Icarus::new(parts)
        .open(
            key(),
            settings(batch),
            How::Create,
            Some(("go".into(), Delivery::Immediate)),
        )
        .await
        .unwrap();
    let mut events = live.events();
    let mut question = None;
    loop {
        match next_action(&mut events).await {
            event @ EventKind::Question { .. } => {
                assert!(ask);
                question = Some(event);
            }
            EventKind::ToolEnded { call_id, .. } if ask && call_id == "c_0" => break,
            EventKind::Ended { .. } => break,
            _ => {}
        }
    }
    live.close().await.unwrap();
    assert_eq!(question.is_some(), ask);
    damage(&path, r#"\"launched\":"#);
    if die {
        die_before_settlement(&path);
    }
    let (mut parts, recovered) = scenario(&path, &[], false);
    if ask {
        parts.gate = Gate::new(Box::new(AskNotify));
    }
    let resumed = Icarus::new(parts)
        .open(key(), settings(batch), How::Resume, None)
        .await
        .unwrap();
    let mut events = resumed.events();
    let mut ended = vec![];
    loop {
        match next_action(&mut events).await {
            event @ EventKind::Question { .. } => assert_eq!(Some(event), question.take()),
            EventKind::ToolEnded {
                call_id,
                how: Outcome::Unknown,
            } => ended.push(call_id),
            EventKind::ToolStarted { call, .. } => assert_eq!(call.act.kind, Kind::Read),
            EventKind::ToolEnded {
                call_id,
                how: Outcome::Done,
            } if ask => {
                assert_eq!(call_id, "b_0");
                break;
            }
            EventKind::ToolEnded {
                call_id,
                how: Outcome::Done,
            } => assert_eq!(call_id, "a_0"),
            EventKind::Ended { .. } if !ask => break,
            event => panic!("unexpected recovery event {event:?}"),
        }
    }
    assert!(question.is_none());
    resumed.close().await.unwrap();
    let expected: &[&str] = match batch {
        ["notify", "read", "send"] => &["c_0"],
        ["read", "send"] => &["b_0"],
        ["send", "notify"] => &["a_0", "b_0"],
        _ => unreachable!(),
    };
    assert_eq!(unknowns(&path).await, expected);
    assert_eq!(ended, expected);
    assert!(
        !fs::read_to_string(&path)
            .unwrap()
            .contains("question_closed")
    );
    let ran = if ask { &batch[1..] } else { batch };
    assert_eq!(*original.ledger.lock().unwrap(), ran);
    let repeated: Vec<_> = batch.iter().copied().filter(|t| *t == "read").collect();
    assert_eq!(*recovered.ledger.lock().unwrap(), repeated);
    assert_eq!(recovered.launches.load(SeqCst), repeated.len());
}

#[tokio::test]
async fn doubtful_read_and_action_keep_an_open_outward_question() {
    for die in [false, true] {
        timeout(
            Duration::from_secs(5),
            batch_recovery(&[&["notify", "read", "send"]], die),
        )
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn doubtful_read_and_action_only_restart_the_read() {
    for die in [false, true] {
        timeout(
            Duration::from_secs(5),
            batch_recovery(&[&["read", "send"]], die),
        )
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn a_read_runs_again_after_a_doubtful_tail() {
    timeout(
        Duration::from_secs(5),
        damaged_launch("read", Outcome::Done),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn only_a_later_repeat_asks_for_unknown_outcome_consent() {
    const CHILD: &str = "PSYCHE_EXIT_AFTER_TAIL_REPAIR";
    if let Some(path) = std::env::var_os(CHILD) {
        let file = FileStore::open(path).unwrap();
        let opened = file.open(key()).await.unwrap();
        assert!(opened.torn);
        assert!(opened.writer.doubtful_tail().is_some());
        // Terminate with the repaired file still locked and no settlement.
        std::process::exit(86);
    }
    timeout(Duration::from_secs(5), async {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chat");
        let (parts, _, _) = fixture(&path, Script::new("notify", How::Create), false);
        let first = Some(("go".into(), Delivery::Immediate));
        let live = Icarus::new(parts)
            .open(key(), opening("notify"), How::Create, first)
            .await
            .unwrap();
        let mut events = live.events();
        assert!(matches!(
            next_action(&mut events).await,
            EventKind::ToolStarted { .. }
        ));
        assert!(matches!(
            next_action(&mut events).await,
            EventKind::ToolEnded { .. }
        ));
        live.close().await.unwrap();

        let crash = path.with_extension("crash");
        damage(&crash, r#"\"launched\":"#);
        // The first opener repairs the file and dies before settling it.
        die_before_settlement(&crash);
        let script = Script {
            tool: "notify",
            sends: AtomicUsize::new(1),
            recovering: false,
        };
        let (parts, _, counts) = fixture(&crash, script, false);
        let live = Icarus::new(parts)
            .open(key(), opening("notify"), How::Resume, None)
            .await
            .unwrap();
        let mut events = live.events();
        assert_eq!(
            next_action(&mut events).await,
            EventKind::ToolEnded {
                call_id: "call_1".into(),
                how: Outcome::Unknown,
            }
        );
        let EventKind::Question {
            id,
            call_id,
            reason,
            ..
        } = next_action(&mut events).await
        else {
            panic!("a new proposal must ask about the earlier outcome");
        };
        assert_eq!(call_id, "call_2");
        assert_eq!(reason, Reason::Unknown);
        assert_eq!(live.answer(id, Decision::No).await, Ok(Status::Taken));
        assert_eq!(
            next_action(&mut events).await,
            EventKind::QuestionClosed { id, yes: false }
        );
        assert_eq!(
            next_action(&mut events).await,
            EventKind::ToolEnded {
                call_id,
                how: Outcome::Unknown,
            }
        );
        assert!(matches!(
            next_action(&mut events).await,
            EventKind::Ended {
                answer: Some(_),
                ..
            }
        ));
        live.close().await.unwrap();
        assert_eq!(counts.launches.load(SeqCst), 0);
        assert_eq!(counts.releases.load(SeqCst), 0);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn doubtful_stop_preserves_the_question_until_terminal_closure() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chat");
    let (parts, _, counts) = fixture(&path, Script::new("send", How::Create), true);
    let app = Icarus::new(parts);
    let live = app
        .open(
            key(),
            opening("send"),
            How::Create,
            Some(("go".into(), Delivery::Immediate)),
        )
        .await
        .unwrap();
    let EventKind::Question { id, .. } = next_action(&mut live.events()).await else {
        panic!("expected a permission question");
    };
    live.stop().await.unwrap();
    live.close().await.unwrap();
    damage(&path, r#"\"kind\":\"question_closed\""#);
    let resumed = app
        .open(key(), opening("send"), How::Resume, None)
        .await
        .unwrap();
    resumed.close().await.unwrap();
    let lines = FileStore::open(&path)
        .unwrap()
        .open(key())
        .await
        .unwrap()
        .lines;
    let records: Vec<serde_json::Value> = lines
        .iter()
        .map(|line| serde_json::from_str(&line.0).unwrap())
        .collect();
    let closed = records
        .iter()
        .position(|r| r["item"]["kind"] == "question_closed")
        .unwrap();
    let result = records
        .iter()
        .position(|r| r["item"]["kind"] == "tool_result")
        .unwrap();
    assert!(
        closed < result,
        "question {id:?} still open when its result was written"
    );
    assert!(lines[result].0.contains(r#""how":"blocked""#));
    assert_eq!(counts.launches.load(SeqCst), 0);
}

#[tokio::test]
async fn an_open_permission_question_survives_a_doubtful_tail() {
    timeout(Duration::from_secs(5), async {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chat");
        let (parts, _, counts) = fixture(&path, Script::new("send", How::Create), true);
        let app = Icarus::new(parts);
        let first = Some(("go".into(), Delivery::Immediate));
        let live = app
            .open(key(), opening("send"), How::Create, first)
            .await
            .unwrap();
        let question = next_action(&mut live.events()).await;
        assert!(matches!(
            question,
            EventKind::Question {
                reason: Reason::Permission,
                ..
            }
        ));
        live.close().await.unwrap();
        damage(&path, "parked");
        let resumed = app
            .open(key(), opening("send"), How::Resume, None)
            .await
            .unwrap();
        assert_eq!(next_action(&mut resumed.events()).await, question);
        resumed.close().await.unwrap();
        assert_eq!(counts.launches.load(SeqCst), 0);
        assert_eq!(counts.releases.load(SeqCst), 0);
    })
    .await
    .unwrap();
}
