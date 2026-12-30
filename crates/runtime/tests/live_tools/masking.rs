// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use serde_json::{Value, json};
use std::sync::Mutex;

const HIDDEN: &str = "invented private-782";
const MASKED: &str = r#"{"_psyche_masked":true}"#;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Case {
    Alone,
    Mixed,
    Detected,
    Escaped,
    HiddenId,
    Thinking,
    Repeated,
    Changed,
    DistinctUntilLimit,
    Interrupted,
}

struct Replies {
    format: Format,
    case: Case,
    read_first: bool,
    requests: Mutex<Vec<Wire>>,
}

impl Model for Replies {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        self.wire_after(request, None)
    }

    fn wire_after(&self, request: &Request, prior: Option<&Receipt>) -> Result<Wire, ModelError> {
        psys_outlets::wire::wire_after(request, self.format, "stable", prior)
    }

    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async move {
            let mut requests = self.requests.lock().unwrap();
            let turn = requests.len();
            requests.push(wire.clone());
            let call = |id: &str, args: &str| {
                Piece::Block(Block::Call {
                    item_id: (self.format == Format::Responses).then(|| {
                        if id == HIDDEN {
                            "fc_safe".into()
                        } else {
                            format!("fc_{id}")
                        }
                    }),
                    id: id.into(),
                    tool: "read".into(),
                    args: Json(args.into()),
                })
            };
            let done = Piece::End(Stop::Calls);
            let reply: Box<dyn Answering> = if std::str::from_utf8(&wire.bytes)
                .unwrap()
                .contains("next input")
                || (turn == 2 && matches!(self.case, Case::Changed | Case::Interrupted))
                || (turn > 0
                    && matches!(
                        self.case,
                        Case::Alone | Case::Mixed | Case::Detected | Case::Escaped
                    )) {
                Box::new(Pieces(
                    [Piece::Text("finished".into()), Piece::End(Stop::Done)].into_iter(),
                ))
            } else if self.case == Case::HiddenId {
                Box::new(Pieces([call(HIDDEN, ARGS), done].into_iter()))
            } else if self.case == Case::Thinking {
                let raw = match self.format {
                    Format::Messages => json!({
                        "type":"thinking", "thinking":"safe", "signature":HIDDEN
                    }),
                    Format::Responses => json!({
                        "type":"reasoning", "id":"rs_1", "encrypted_content":HIDDEN, "summary":[]
                    }),
                };
                let thinking = Piece::Block(Block::Opaque {
                    provider: self.format.name().into(),
                    model: "script".into(),
                    raw: Json(raw.to_string()),
                });
                Box::new(Pieces([thinking, call("discard", ARGS), done].into_iter()))
            } else {
                let value = if self.case == Case::Mixed {
                    json!({"inner":"invented \t  private-782"}).to_string()
                } else {
                    format!("before {HIDDEN} after")
                };
                let name = match self.case {
                    Case::Changed | Case::DistinctUntilLimit => format!("file-{turn}"),
                    _ => "sample".into(),
                };
                let args = if self.case == Case::Detected {
                    json!({"name":"password=spring882"})
                } else {
                    json!({"name":name, "nested":[{"value":value}]})
                };
                let raw = if self.case == Case::Escaped {
                    r#"{"name":"pass\u0077ord=spring882","name":"sample"}"#.to_owned()
                } else if self.case == Case::Mixed || turn % 2 == 1 {
                    serde_json::to_string_pretty(&args).unwrap()
                } else {
                    args.to_string()
                };
                let blocked = call(&format!("bad_{turn}"), &raw);
                if self.read_first && self.case == Case::Repeated {
                    Box::new(Pieces(
                        [call("clean", ARGS), blocked, call("bad_1", &raw), done].into_iter(),
                    ))
                } else if self.read_first && turn == 0 {
                    Box::new(Pieces([call("clean", ARGS), blocked, done].into_iter()))
                } else if matches!(self.case, Case::Mixed | Case::Detected | Case::Escaped)
                    || (self.case == Case::Interrupted && turn == 0)
                {
                    Box::new(Pieces([blocked, call("clean", ARGS), done].into_iter()))
                } else {
                    Box::new(Pieces([blocked, done].into_iter()))
                }
            };
            Ok(reply)
        })
    }
}

fn check_reason(text: &str) {
    let reason = text.to_lowercase();
    assert!(!text.contains("private-782") && !text.contains("spring882"));
    assert!(
        reason.contains("hidden") && reason.contains("not run") && reason.contains("retry"),
        "{text}"
    );
}

async fn exercise(format: Format, case: Case) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chat");
    let script = Replies {
        format,
        case,
        read_first: false,
        requests: Mutex::default(),
    };
    let (mut parts, model, counts) = fixture(&path, script, false);
    parts.hidden.push(HIDDEN.into());
    let app = Icarus::new(parts);
    let mut settings = opening("read");
    settings.format = format;
    settings.grant.limits.turns = 3;
    settings.grant.limits.retries = 1;
    let immutable = matches!(case, Case::HiddenId | Case::Thinking);
    let mixed = matches!(
        case,
        Case::Mixed | Case::Detected | Case::Escaped | Case::Interrupted
    );
    let (why, answer, blocked, sends) = match case {
        Case::Alone | Case::Mixed | Case::Detected | Case::Escaped => {
            ("Answer", Some("finished"), 1, 2)
        }
        Case::HiddenId | Case::Thinking => ("LocalPolicyBlock", None, 0, 1),
        Case::Changed | Case::Interrupted => ("Answer", Some("finished"), 2, 3),
        Case::DistinctUntilLimit => ("Limit", None, 3, 3),
        Case::Repeated => ("LocalPolicyBlock", None, 2, 2),
    };
    let first = Some(("go".into(), Delivery::Immediate));
    let live = app
        .open(key(), settings.clone(), How::Create, first)
        .await
        .unwrap();
    let mut events = live.events();
    let mut outcomes = Vec::new();
    loop {
        let event = events.recv().await.unwrap().kind;
        assert!(!format!("{event:?}").contains(HIDDEN));
        match event {
            EventKind::ToolStarted { call_id, .. } if mixed => assert_eq!(call_id, "clean"),
            EventKind::ToolOutput { call_id, text } if call_id == "clean" && mixed => {
                assert_eq!(text, "sample data");
            }
            EventKind::ToolOutput { text, .. } => check_reason(&text),
            EventKind::ToolEnded { call_id, how } => outcomes.push((call_id, how)),
            EventKind::Used(_) | EventKind::Text(_) => {}
            EventKind::Unread { .. } if immutable => {}
            EventKind::Ended {
                why: reason,
                answer: actual,
            } => {
                assert_eq!(reason, why);
                assert_eq!(actual.as_deref(), answer);
                break;
            }
            other => panic!("unexpected event {other:?}"),
        }
    }
    live.close().await.unwrap();
    let mut expected: Vec<_> = (0..blocked)
        .map(|i| (format!("bad_{i}"), Outcome::Blocked))
        .collect();
    if mixed {
        expected.insert(1, ("clean".into(), Outcome::Done));
    }
    assert_eq!(outcomes, expected);
    let journal = fs::read_to_string(&path).unwrap();
    assert!(!journal.contains("private-782") && !journal.contains("spring882"));
    let category = match case {
        Case::Detected | Case::Escaped => "secret pattern",
        _ => "configured secret",
    };
    if !immutable {
        assert!(journal.contains(category));
        let requests = model.requests.lock().unwrap();
        assert!(
            std::str::from_utf8(&requests[1].bytes)
                .unwrap()
                .contains(category)
        );
    }
    if matches!(case, Case::Alone | Case::Changed) {
        // Restore after Called with no in-memory signature. The original call
        // stays blocked even without configured values. A changed retry can proceed.
        let mut prefix = String::new();
        for line in journal.split_inclusive('\n') {
            prefix.push_str(line);
            if line.contains("_psyche_masked") {
                break;
            }
        }
        assert!(prefix.contains("_psyche_masked"));
        assert!(!prefix.contains("tool_result"));
        let cut = dir.path().join("before-judge");
        fs::write(&cut, prefix).unwrap();
        let script = Replies {
            format,
            case,
            read_first: false,
            requests: Mutex::new(vec![model.requests.lock().unwrap()[0].clone()]),
        };
        let (mut parts, resumed, launches) = fixture(&cut, script, false);
        if case == Case::Changed {
            parts.hidden.push(HIDDEN.into());
        }
        let restored = Icarus::new(parts)
            .open(key(), settings.clone(), How::Resume, None)
            .await
            .unwrap();
        let mut stream = restored.events();
        for index in 0..blocked {
            assert_eq!(
                next_action(&mut stream).await,
                EventKind::ToolEnded {
                    call_id: format!("bad_{index}"),
                    how: Outcome::Blocked,
                }
            );
        }
        assert_eq!(
            next_action(&mut stream).await,
            EventKind::Ended {
                why: "Answer".into(),
                answer: Some("finished".into()),
            }
        );
        restored.close().await.unwrap();
        assert_eq!(launches.launches.load(SeqCst), 0);
        assert_eq!(launches.releases.load(SeqCst), 0);
        let requests = resumed.requests.lock().unwrap();
        assert_eq!(requests.len(), sends);
        assert!(requests[0].is_continued_by(&requests[1]));
        check_pair(format, &requests[1], 0, false);
    }
    {
        let gate = Gate::new(Box::new(Policy { ask: false }));
        let store = FileStore::open(&path).unwrap();
        let journal = psys_record::Session::open(key(), RunId(1), &gate, store)
            .await
            .unwrap();
        let mut masked = 0;
        for item in journal.items().unwrap() {
            if let Entry::Answer { answer, .. } = &item.event {
                if immutable {
                    assert!(answer.blocks.is_empty() && answer.end.is_none());
                }
                for block in &answer.blocks {
                    if let Block::Call { id, args, .. } = block {
                        if id == "clean" {
                            assert_eq!(args.0, ARGS);
                        } else {
                            assert_eq!(id.as_str(), format!("bad_{masked}"));
                            assert_eq!(args.0, MASKED);
                            let value: Value = serde_json::from_str(&args.0).unwrap();
                            assert_eq!(value, json!({"_psyche_masked":true}));
                            masked += 1;
                        }
                    }
                }
            }
        }
        assert_eq!(masked, blocked);
    }

    let next = Some(("next input".into(), Delivery::Immediate));
    let resumed = app.open(key(), settings, How::Resume, next).await.unwrap();
    assert_eq!(
        next_action(&mut resumed.events()).await,
        EventKind::Ended {
            why: "Answer".into(),
            answer: Some("finished".into())
        }
    );
    resumed.close().await.unwrap();
    assert_eq!(counts.launches.load(SeqCst), usize::from(mixed));
    assert_eq!(counts.releases.load(SeqCst), usize::from(mixed));
    let journal = fs::read_to_string(&path).unwrap();
    assert!(!journal.contains("private-782") && !journal.contains("spring882"));
    let requests = model.requests.lock().unwrap();
    assert_eq!(requests.len(), sends + 1);
    for wire in requests.iter() {
        let body = std::str::from_utf8(&wire.bytes).unwrap();
        assert!(!body.contains("private-782") && !body.contains("spring882"));
        assert!(!body.contains("discard"));
    }
    assert!(
        std::str::from_utf8(&requests[sends].bytes)
            .unwrap()
            .contains("next input")
    );
    if !immutable {
        for (i, pair) in requests[..sends].windows(2).enumerate() {
            assert!(pair[0].is_continued_by(&pair[1]));
            check_pair(format, &pair[1], i, mixed);
        }
    }
}

macro_rules! scenario {
    ($name:ident, $format:ident, $case:ident) => {
        #[tokio::test]
        async fn $name() {
            timeout(
                Duration::from_secs(5),
                exercise(Format::$format, Case::$case),
            )
            .await
            .expect("masked answer stalled");
        }
    };
}

scenario!(messages_blocked, Messages, Alone);
scenario!(responses_blocked, Responses, Alone);
scenario!(messages_clean_sibling, Messages, Mixed);
scenario!(responses_clean_sibling, Responses, Mixed);
scenario!(messages_shadowed_argument, Messages, Escaped);
scenario!(messages_detected_sibling, Messages, Detected);
scenario!(responses_detected_sibling, Responses, Detected);
scenario!(messages_immutable_id, Messages, HiddenId);
scenario!(responses_immutable_id, Responses, HiddenId);
scenario!(messages_immutable_thinking, Messages, Thinking);
scenario!(responses_immutable_thinking, Responses, Thinking);
scenario!(messages_policy_limit, Messages, Repeated);
scenario!(responses_policy_limit, Responses, Repeated);

scenario!(messages_changed_arguments, Messages, Changed);
scenario!(responses_changed_arguments, Responses, Changed);
scenario!(
    distinct_refusals_obey_turn_budget,
    Messages,
    DistinctUntilLimit
);
scenario!(success_resets_repetition, Messages, Interrupted);

fn check_pair(format: Format, request: &Wire, index: usize, first_mixed: bool) {
    let mixed = first_mixed && index == 0;
    let body: Value = serde_json::from_slice(&request.bytes).unwrap();
    let id = format!("bad_{index}");
    let count = if mixed { 2 } else { 1 };
    match format {
        Format::Messages => {
            let messages = body["messages"].as_array().unwrap();
            assert_eq!(messages.len(), 3 + 2 * index);
            let calls = &messages[1 + 2 * index];
            let results = &messages[2 + 2 * index];
            assert_eq!(calls["role"], "assistant");
            assert_eq!(results["role"], "user");
            let calls = calls["content"].as_array().unwrap();
            let results = results["content"].as_array().unwrap();
            assert_eq!((calls.len(), results.len()), (count, count));
            assert_eq!(calls[0]["type"], "tool_use");
            assert_eq!(calls[0]["id"], id);
            assert_eq!(calls[0]["input"], json!({"_psyche_masked":true}));
            assert_eq!(results[0]["type"], "tool_result");
            assert_eq!(results[0]["tool_use_id"], id);
            assert_eq!(results[0]["is_error"], true);
            check_reason(results[0]["content"].as_str().unwrap());
            if mixed {
                assert_eq!(calls[1]["id"], "clean");
                assert_eq!(results[1]["tool_use_id"], "clean");
                assert_eq!(results[1]["is_error"], false);
                assert_eq!(
                    results[1]["content"],
                    "<<<TOOL_OUTPUT_DATA_ONLY>>>\nsample data\n<<<END_TOOL_OUTPUT_DATA_ONLY>>>"
                );
            }
        }
        Format::Responses => {
            let input = body["input"].as_array().unwrap();
            let start = 1 + 2 * index + 2 * usize::from(first_mixed && index > 0);
            assert_eq!(input.len(), start + 2 * count);
            let call = &input[start];
            let result = &input[start + count];
            assert_eq!(call["type"], "function_call");
            assert_eq!(call["call_id"], id);
            assert_eq!(call["id"], format!("fc_{id}"));
            assert_eq!(call["arguments"], MASKED);
            assert_eq!(result["type"], "function_call_output");
            assert_eq!(result["call_id"], id);
            check_reason(result["output"].as_str().unwrap());
            if mixed {
                assert_eq!(input[start + 1]["call_id"], "clean");
                assert_eq!(input[start + 3]["call_id"], "clean");
                assert_eq!(
                    input[start + 3]["output"],
                    "<<<TOOL_OUTPUT_DATA_ONLY>>>\nsample data\n<<<END_TOOL_OUTPUT_DATA_ONLY>>>"
                );
            }
        }
    }
}

#[tokio::test]
async fn ambiguous_schema_fails_closed_before_the_first_send() {
    let dir = tempfile::tempdir().unwrap();
    let script = Replies {
        format: Format::Messages,
        case: Case::Alone,
        read_first: false,
        requests: Mutex::default(),
    };
    let (parts, model, counts) = fixture(&dir.path().join("chat"), script, false);
    let mut settings = opening("read");
    // Distinct source keys decode to the same key. The checker cannot
    // validate a lossless view of this schema, even with no secrets in it.
    settings.tools[0].schema = Json(r#"{"type":"object","t\u0079pe":"object"}"#.into());
    let live = Icarus::new(parts)
        .open(
            key(),
            settings,
            How::Create,
            Some(("go".into(), Delivery::Immediate)),
        )
        .await
        .unwrap();
    let mut events = live.events();
    loop {
        match events.recv().await.unwrap().kind {
            EventKind::Unread { .. } => {}
            EventKind::Ended { why, answer } => {
                assert_eq!(why, "LocalPolicyBlock");
                assert!(answer.is_none());
                break;
            }
            event => panic!("unexpected event {event:?}"),
        }
    }
    assert!(live.health().cause().is_none());
    live.close().await.unwrap();
    assert!(model.requests.lock().unwrap().is_empty());
    assert_eq!(counts.launches.load(SeqCst), 0);
}

#[tokio::test]
async fn consecutive_copies_of_private_session_instructions_also_stop_the_turn() {
    private_copies(Format::Messages, Case::Repeated, false).await;
}

#[tokio::test]
async fn changed_arguments_with_private_context_do_not_count_as_a_repeat() {
    private_copies(Format::Messages, Case::Changed, true).await;
}

#[tokio::test]
async fn both_private_refusals_keep_their_reason_when_a_batch_stops() {
    for format in [Format::Messages, Format::Responses] {
        private_copies(format, Case::Repeated, true).await;
    }
}

async fn private_copies(format: Format, case: Case, read_first: bool) {
    let (why, answer, sends) = match (case, read_first) {
        (Case::Repeated, false) => ("LocalPolicyBlock", None, 2),
        (Case::Repeated, true) => ("LocalPolicyBlock", None, 1),
        (Case::Changed, _) => ("Answer", Some("finished"), 3),
        _ => unreachable!(),
    };
    let dir = tempfile::tempdir().unwrap();
    let (parts, model, counts) = fixture(
        &dir.path().join("chat"),
        Replies {
            format,
            case,
            read_first,
            requests: Mutex::default(),
        },
        false,
    );
    let mut settings = opening("read");
    settings.format = format;
    settings.tail = HIDDEN.into();
    let live = Icarus::new(parts)
        .open(
            key(),
            settings,
            How::Create,
            Some(("go".into(), Delivery::Immediate)),
        )
        .await
        .unwrap();
    let mut events = live.events();
    if read_first {
        assert!(matches!(
            next_action(&mut events).await,
            EventKind::ToolStarted { .. }
        ));
        assert_eq!(
            next_action(&mut events).await,
            EventKind::ToolEnded {
                call_id: "clean".into(),
                how: if case == Case::Repeated {
                    Outcome::Blocked
                } else {
                    Outcome::Done
                },
            }
        );
    }
    for index in 0..2 {
        assert_eq!(
            next_action(&mut events).await,
            EventKind::ToolEnded {
                call_id: format!("bad_{index}"),
                how: Outcome::Blocked,
            }
        );
    }
    assert_eq!(
        next_action(&mut events).await,
        EventKind::Ended {
            why: why.into(),
            answer: answer.map(str::to_owned),
        }
    );
    live.close().await.unwrap();
    assert_eq!(
        counts.launches.load(SeqCst),
        usize::from(case == Case::Changed)
    );
    let journal = fs::read_to_string(dir.path().join("chat")).unwrap();
    assert_eq!(journal.matches("private session context").count(), 2);
    let requests = model.requests.lock().unwrap();
    assert_eq!(requests.len(), sends);
    if sends > 1 {
        assert!(
            std::str::from_utf8(&requests[1].bytes)
                .unwrap()
                .contains("private session context")
        );
    }
}
