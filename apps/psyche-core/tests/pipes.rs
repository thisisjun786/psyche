// SPDX-License-Identifier: AGPL-3.0-only
use psys::cli::Exit;
use psys::protocol::{Event, QuestionReason, Request};
use psys::session::{Input, Mode, drive, read_commands};
use serde_json::{Value, json};
use std::io::{self, Write};
use std::sync::mpsc::{channel, sync_channel};

const PROMPT: &str = "{\"type\":\"prompt\",\"id\":1,\"text\":\"Read the guide.\"}\n";

fn commands(wire: &str) -> impl Iterator<Item = Input> {
    // Reserve one slot per possible line plus EOF, including an incomplete last line.
    let (tx, rx) = sync_channel(wire.lines().count() + 1);
    read_commands(wire.as_bytes(), true, tx, None);
    rx.into_iter()
}

fn accept(request: Request) -> Vec<Event> {
    assert_eq!(
        request,
        Request::Prompt {
            id: 1,
            text: "Read the guide.".into(),
            files: Vec::new(),
            speaker: None,
        }
    );
    vec![Event::Accepted {
        id: 1,
        run: "r1".into(),
        message: "m1".into(),
    }]
}

#[derive(Default)]
struct Output {
    bytes: Vec<u8>,
    flushed: Vec<usize>,
}

impl Write for Output {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.flushed.push(self.bytes.len());
        Ok(())
    }
}

impl Output {
    fn events(&self) -> Vec<Value> {
        let mut end = 0;
        self.bytes
            .split_inclusive(|&byte| byte == b'\n')
            .map(|line| {
                end += line.len();
                assert!(line.ends_with(b"\n") && self.flushed.contains(&end));
                serde_json::from_slice(line).unwrap()
            })
            .collect()
    }
}

fn script(
    mode: Mode,
    inputs: impl IntoIterator<Item = Input>,
    mut runtime: impl FnMut(Request) -> Vec<Event>,
    expected: Exit,
) -> (Output, String) {
    let (tx, rx) = channel();
    tx.send(Input::live(Event::Ready {
        version: 1,
        session: "s1".into(),
        resumed: false,
    }))
    .unwrap();
    for input in inputs {
        tx.send(input).unwrap();
    }
    // A missing terminal event must cause UnexpectedEof instead of blocking.
    drop(tx);
    let mut out = Output::default();
    let mut err = Vec::new();
    let exit = drive(mode, 10, rx, |req| Ok(runtime(req)), &mut out, &mut err).unwrap();
    assert_eq!(exit, expected);
    (out, String::from_utf8(err).unwrap())
}

fn answer() -> [Input; 3] {
    [
        Input::live(Event::Text {
            run: "r1".into(),
            text: "Step 1\n".into(),
        }),
        Input::live(Event::Text {
            run: "r1".into(),
            text: "Go →".into(),
        }),
        Input::live(Event::Done {
            seq: 1,
            run: "r1".into(),
            answer: "Step 1\nGo →".into(),
        }),
    ]
}

#[test]
fn a_question_counts_as_shown_only_once_it_was_written() {
    struct Broken;
    impl Write for Broken {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::ErrorKind::BrokenPipe.into())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let run = |out: &mut dyn Write, read: bool| {
        let (done, mut shown) = tokio::sync::oneshot::channel();
        let question = Event::DecisionQuestion {
            decision: "1f0c".into(),
            text: "Which bank".into(),
            options: vec![],
        };
        let (tx, rx) = channel();
        tx.send(Input::Shown(Box::new(question), done)).unwrap();
        tx.send(Input::Eof).unwrap();
        drop(tx);
        if read {
            let mut out = out;
            let _ = drive(Mode::Chat, 0, rx, |_| Ok(vec![]), &mut out, &mut io::sink());
        } else {
            // The session ends with the question still in its queue.
            drop(rx);
        }
        shown.try_recv().is_ok()
    };
    let mut out = Vec::new();
    assert!(run(&mut out, true));
    assert!(String::from_utf8(out).unwrap().contains("Which bank"));
    assert!(!run(&mut Broken, true));
    assert!(!run(&mut Vec::new(), false));
}

#[test]
fn rpc_flushes_ready_and_streams_accepted_work_past_eof() {
    let inputs = commands(PROMPT).chain(answer());
    let (out, err) = script(Mode::Rpc, inputs, accept, Exit::Success);
    assert!(err.is_empty());
    assert_eq!(
        out.events(),
        [
            json!({"type":"ready","version":1,"session":"s1","resumed":false}),
            json!({"type":"accepted","id":1,"run":"r1","message":"m1"}),
            json!({"type":"text","run":"r1","text":"Step 1\n"}),
            json!({"type":"text","run":"r1","text":"Go →"}),
            json!({"type":"done","seq":1,"run":"r1","answer":"Step 1\nGo →"}),
        ]
    );
}

const RUN: Mode = Mode::Run {
    jsonl: false,
    allow: Vec::new(),
};

#[test]
fn run_prints_only_the_final_answer_once() {
    let inputs = commands(PROMPT).take(1).chain(answer());
    let (out, err) = script(RUN, inputs, accept, Exit::Success);
    assert_eq!(out.bytes, "Step 1\nGo →\n".as_bytes());
    assert_eq!(err, "Session s1 ready\n");
}

#[test]
fn whatever_follows_a_streamed_answer_starts_on_its_own_line() {
    let usage: Event = serde_json::from_value(json!({"type":"usage","seq":2,"run":"r1",
        "request":1,"attempt":1,"rejected":false,"model":"m","used":null,
        "format":"openai-responses","account":null,"sent_ms":1,"first_ms":null,"ended_ms":2,
        "front_length":1,"front":"ab","reset":null,"plain":5,"read":6,"written":7,
        "output":8,"miss":null}))
    .unwrap();
    let [first, second, done] = answer();
    let waiting = Event::ToolProgress {
        run: "r1".into(),
        call: "c1".into(),
        lines: vec!["Waiting for another command in this folder to finish".into()],
        quiet: None,
    };
    let inputs = commands(PROMPT).take(1).chain([
        Input::Line("/help\n".into()),
        first,
        second,
        // Shows nothing, so it breaks no line.
        Input::live(Event::ToolProgress {
            run: "r1".into(),
            call: "c1".into(),
            lines: vec!["12%".into()],
            quiet: None,
        }),
        Input::live(Event::Text {
            run: "r1".into(),
            text: " on".into(),
        }),
        Input::live(usage),
        Input::live(waiting),
        done,
        Input::Eof,
    ]);
    let (out, err) = script(Mode::Chat, inputs, accept, Exit::Success);
    assert!(err.is_empty());
    let shown = String::from_utf8(out.bytes).unwrap();
    let (help, rest) = shown.split_once("Step 1\n").unwrap();
    for command in ["/help", "/stop", "/model NAME", "/exit"] {
        assert!(help.contains(command), "{help}");
    }
    assert!(
        rest.starts_with(
            "Go → on\nRequest 1 attempt 1 tokens: plain 5, cache read 6, written 7, output 8\n\
             [c1] Waiting for another command in this folder to finish\n"
        ),
        "{rest}"
    );
}

fn question() -> Event {
    Event::Permission {
        seq: 22,
        proposed: 11,
        reason: QuestionReason::Permission,
        run: "r1".into(),
        act: 2,
        revision: 1,
        permission: "p1".into(),
        call: "c2".into(),
        tool: "write".into(),
        arguments: r#"{"file":"notes.txt"}"#.into(),
        reversible: false,
    }
}

#[test]
fn bare_decision_needs_exactly_one_live_question() {
    for (line, allow) in [("/yes\n", true), ("/no\n", false)] {
        let mut second = question();
        if let Event::Permission {
            act, permission, ..
        } = &mut second
        {
            *act = 3;
            *permission = "p2".into();
        }
        let inputs = [
            Input::Line(line.into()),
            Input::live(question()),
            Input::live(second),
            Input::Line(line.into()),
            Input::live(Event::PermissionClosed {
                seq: 24,
                run: "r1".into(),
                act: 2,
                revision: 1,
                permission: "p1".into(),
            }),
            Input::Line(line.into()),
        ];
        let (out, _) = script(
            Mode::Chat,
            inputs,
            |request| {
                assert_eq!(
                    request,
                    Request::Decision {
                        id: 3,
                        run: "r1".into(),
                        act: 3,
                        revision: 1,
                        permission: "p2".into(),
                        allow,
                        refusal_reason: None,
                    }
                );
                vec![Event::Closed { id: 3 }]
            },
            Exit::Success,
        );
        let text = String::from_utf8(out.bytes).unwrap();
        assert!(text.contains("No open question"));
        assert!(text.contains("Which question?"));
    }
}

#[test]
fn leaving_right_after_the_answer_waits_for_the_run_to_end() {
    // The answer is on the screen, and the end of its run is still on its way.
    for word in ["/exit\n", "/quit\n", "/close\n"] {
        let [first, rest, done] = answer();
        let prompt = commands(PROMPT).take(1);
        let inputs = prompt.chain([first, rest, Input::Line(word.into()), done]);
        let mut closed = 0;
        let runtime = |request| match request {
            Request::Close { id } => {
                closed += 1;
                vec![Event::Closed { id }]
            }
            request => accept(request),
        };
        let (out, _) = script(Mode::Chat, inputs, runtime, Exit::Success);
        assert_eq!(closed, 1);
        let text = String::from_utf8(out.bytes).unwrap();
        assert!(text.ends_with("Session closed\n"), "{text}");
        assert!(!text.contains("wait for the run"), "{text}");
    }
}

#[test]
fn leaving_is_refused_while_a_question_is_open() {
    let inputs = commands(PROMPT).take(1).chain([
        Input::live(question()),
        Input::Line("/exit\n".into()),
        Input::Eof,
    ]);
    let (out, _) = script(Mode::Chat, inputs, accept, Exit::NeedsAnswer);
    let text = String::from_utf8(out.bytes).unwrap();
    assert!(text.contains("wait for the run to finish"), "{text}");
}

#[test]
fn interactive_eof_keeps_the_unanswered_question_visible() {
    let inputs = commands(PROMPT)
        .take(1)
        .chain([Input::live(question()), Input::Eof]);
    let (out, err) = script(Mode::Chat, inputs, accept, Exit::NeedsAnswer);
    assert!(err.is_empty());
    let shown = String::from_utf8(out.bytes).unwrap();
    assert!(shown.contains(r#"Arguments: {"file":"notes.txt"}"#));
    assert!(shown.contains("/no r1 2 1 p1"));
}

#[test]
fn restored_permission_is_denied_even_when_new_acts_in_the_same_run_are_allowed() {
    for accepted_first in [false, true] {
        let mut restored = question();
        if let Event::Permission { proposed, .. } = &mut restored {
            *proposed = 10;
        }
        let mut inputs = vec![
            Input::live(restored),
            Input::live(Event::Accepted {
                id: 1,
                run: "r1".into(),
                message: "new".into(),
            }),
        ];
        if accepted_first {
            inputs.swap(0, 1);
        }
        let mut fresh = question();
        if let Event::Permission {
            act, permission, ..
        } = &mut fresh
        {
            *act = 3;
            *permission = "p2".into();
        }
        inputs.push(Input::live(fresh));
        let mut decisions = Vec::new();
        let runtime = |request| match request {
            Request::Decision {
                id,
                run,
                act,
                revision: 1,
                permission,
                allow,
                refusal_reason: None,
            } if run == "r1" => {
                assert_ne!(id, 1, "the initial prompt owns ID 1");
                decisions.push((act, permission, allow));
                let mut events = vec![Event::Decision {
                    id,
                    taken: true,
                    refusal_reason: None,
                }];
                if act == 3 {
                    events.push(Event::Done {
                        seq: 26,
                        run,
                        answer: "new answer".into(),
                    });
                }
                events
            }
            other => panic!("unexpected request {other:?}"),
        };
        let mode = Mode::Run {
            jsonl: false,
            allow: vec!["all".into()],
        };
        let (out, err) = script(mode, inputs, runtime, Exit::Refused);
        assert_eq!(decisions, [(2, "p1".into(), false), (3, "p2".into(), true)]);
        assert_eq!(out.bytes, b"new answer\n");
        assert!(err.contains("Refused tool: write"));
    }
}

#[test]
fn even_a_new_unknown_act_never_gets_automatic_approval() {
    for stage in [QuestionReason::Unknown, QuestionReason::RetryPermission] {
        let mut unknown = question();
        if let Event::Permission { reason, .. } = &mut unknown {
            *reason = stage;
        }
        let inputs = commands(PROMPT).take(1).chain([Input::live(unknown)]);
        let runtime = |request| match request {
            Request::Prompt { .. } => accept(request),
            Request::Decision {
                allow: false, run, ..
            } => vec![Event::Done {
                seq: 23,
                run,
                answer: "uncertain".into(),
            }],
            other => panic!("unexpected request {other:?}"),
        };
        let mode = Mode::Run {
            jsonl: false,
            allow: vec!["all".into()],
        };
        let (out, err) = script(mode, inputs, runtime, Exit::Unknown);
        assert_eq!(out.bytes, b"uncertain\n");
        assert!(err.contains("Unknown outcome for tool: write"));
        assert!(!err.contains("Refused tool"));
    }
}

#[test]
fn failure_precedes_unknown_outcome_which_precedes_refusal() {
    use psys::protocol::Outcome;
    for failed in [false, true] {
        let result = if failed {
            Event::Error {
                id: None,
                run: Some("r1".into()),
                code: "model".into(),
                cause: "failed".into(),
            }
        } else {
            Event::Done {
                seq: 4,
                run: "r1".into(),
                answer: "complete".into(),
            }
        };
        let ended = |seq, name: &str, outcome| {
            Input::live(Event::ToolEnded {
                seq,
                run: "r1".into(),
                call: format!("c{seq}"),
                tool: name.into(),
                outcome,
            })
        };
        let inputs = commands(PROMPT).take(1).chain([
            ended(2, "shell", Outcome::Unknown),
            ended(3, "write", Outcome::Blocked),
            Input::live(result),
        ]);
        let expected = if failed { Exit::Failed } else { Exit::Unknown };
        let (out, err) = script(RUN, inputs, accept, expected);
        assert!(err.contains("Unknown outcome for tool: shell"));
        assert!(err.contains("Refused tool: write"));
        assert_eq!(err.contains("Error (model)"), failed);
        assert_eq!(out.bytes, if failed { "" } else { "complete\n" }.as_bytes());
    }
}

#[test]
fn unattended_shell_is_answered_immediately_and_refusals_survive_a_final_answer() {
    for (allow, granted, blocked) in [
        (vec![], false, true),
        (vec!["write".into()], false, true),
        (vec!["shell".into()], true, false),
        (vec!["all".into()], true, true),
    ] {
        let mut shell = question();
        if let Event::Permission { tool, .. } = &mut shell {
            *tool = "shell".into();
        }
        let inputs = commands(PROMPT).take(1).chain([Input::live(shell)]);
        let runtime = |request| match request {
            Request::Prompt { .. } => accept(request),
            Request::Decision {
                id,
                run,
                act: 2,
                revision: 1,
                permission,
                allow,
                refusal_reason: None,
            } if run == "r1" && permission == "p1" => {
                assert_eq!(allow, granted);
                vec![
                    Event::Decision {
                        id,
                        taken: true,
                        refusal_reason: None,
                    },
                    Event::ToolEnded {
                        seq: 23,
                        run: run.clone(),
                        call: "c2".into(),
                        tool: "shell".into(),
                        outcome: if blocked {
                            psys::protocol::Outcome::Blocked
                        } else {
                            psys::protocol::Outcome::Done
                        },
                    },
                    Event::Done {
                        seq: 24,
                        run,
                        answer: "finished".into(),
                    },
                ]
            }
            _ => panic!("unexpected command"),
        };
        let expected = if blocked {
            Exit::Refused
        } else {
            Exit::Success
        };
        let (out, err) = script(
            Mode::Run {
                jsonl: false,
                allow,
            },
            inputs,
            runtime,
            expected,
        );
        assert_eq!(out.bytes, b"finished\n");
        assert_eq!(
            err.matches("Refused tool: shell").count(),
            usize::from(blocked)
        );
        assert!(!err.contains("/yes"));
    }
}

#[test]
fn run_reports_failure_or_stop_without_printing_partial_text() {
    let failure = Event::Error {
        id: None,
        run: Some("r1".into()),
        code: "model".into(),
        cause: "Request failed".into(),
    };
    let stopped = Event::Stopped {
        seq: 1,
        run: "r1".into(),
    };
    for (event, exit, diagnostic) in [
        (failure, Exit::Failed, "Error (model): Request failed"),
        (stopped, Exit::Stopped, "Stopped r1"),
    ] {
        let inputs = commands(PROMPT).take(1).chain([
            Input::live(Event::Text {
                run: "r1".into(),
                text: "Partial".into(),
            }),
            Input::live(event),
        ]);
        let (out, err) = script(RUN, inputs, accept, exit);
        assert!(out.bytes.is_empty());
        assert!(err.contains(diagnostic));
    }
}

#[test]
fn stale_approval_is_rejected_and_only_current_denial_reaches_runtime() {
    let decisions = concat!(
        r#"{"type":"decision","id":2,"run":"r1","act":2,"revision":0,"permission":"p1","allow":true}"#,
        "\n",
        r#"{"type":"decision","id":3,"run":"r1","act":2,"revision":1,"permission":"p1","allow":false}"#,
        "\n",
    );
    let inputs = commands(PROMPT)
        .take(1)
        .chain([Input::live(question())])
        .chain(commands(decisions).take(2))
        .chain([
            Input::live(Event::PermissionClosed {
                seq: 23,
                run: "r1".into(),
                act: 2,
                revision: 1,
                permission: "p1".into(),
            }),
            Input::Eof,
            Input::live(Event::Done {
                seq: 24,
                run: "r1".into(),
                answer: "No changes.".into(),
            }),
        ]);
    let runtime = |request| match request {
        Request::Prompt { .. } => accept(request),
        Request::Decision {
            id: 3,
            run,
            act: 2,
            revision: 1,
            permission,
            allow: false,
            refusal_reason: None,
        } if run == "r1" && permission == "p1" => vec![Event::Decision {
            id: 3,
            taken: true,
            refusal_reason: None,
        }],
        other => panic!("unexpected runtime request {other:?}"),
    };
    let (out, _) = script(Mode::Rpc, inputs, runtime, Exit::Success);
    let events = out.events();
    assert_eq!(events[2], serde_json::to_value(question()).unwrap());
    assert_eq!(events[3]["type"], "error");
    assert_eq!(events[3]["id"], 2);
    assert_eq!(events[3]["code"], "invalid");
    assert_eq!(events[4], json!({"type":"decision","id":3,"taken":true}));
    assert_eq!(events[5]["type"], "permission_closed");
    assert_eq!(events[6]["answer"], "No changes.");
}

#[test]
fn replay_does_not_open_a_permission_even_for_the_active_run() {
    let wire = concat!(
        "{\"type\":\"replay\",\"id\":2,\"after\":21}\n",
        r#"{"type":"decision","id":3,"run":"r1","act":2,"revision":1,"permission":"p1","allow":true}"#,
        "\n",
    );
    let inputs = commands(PROMPT)
        .take(1)
        .chain(commands(wire))
        .chain([Input::live(Event::Done {
            seq: 24,
            run: "r1".into(),
            answer: "Finished.".into(),
        })]);
    let runtime = |request| match request {
        Request::Prompt { .. } => accept(request),
        Request::Replay { id: 2, after: 21 } => vec![question(), Event::Replayed { id: 2 }],
        other => panic!("unexpected runtime request {other:?}"),
    };
    let (out, _) = script(Mode::Rpc, inputs, runtime, Exit::Success);
    let events = out.events();
    assert_eq!(events[2], serde_json::to_value(question()).unwrap());
    assert_eq!(events[3], json!({"type":"replayed","id":2}));
    assert_eq!(events[4]["type"], "error");
    assert_eq!(events[4]["id"], 3);
    assert_eq!(events[4]["code"], "invalid");
    assert_eq!(events[5]["type"], "done");
}

#[test]
fn malformed_input_is_private_and_the_next_line_still_works() {
    let wire = "private malformed data\n{\"type\":\"status\",\"id\":8}\n";
    let runtime = |request| {
        assert_eq!(request, Request::Status { id: 8 });
        vec![Event::Status {
            id: 8,
            run: None,
            model: None,
            effort: None,
            provider: None,
            window: None,
            tally: None,
        }]
    };
    let (out, err) = script(Mode::Rpc, commands(wire), runtime, Exit::Success);
    assert!(err.is_empty());
    assert!(!String::from_utf8_lossy(&out.bytes).contains("private"));
    let events = out.events();
    assert_eq!(events.len(), 3);
    assert_eq!(events[1]["type"], "error");
    assert_eq!(events[1]["code"], "invalid");
    assert_eq!(events[1].get("id"), Some(&Value::Null));
    assert_eq!(events[2], json!({"type":"status","id":8,"run":null}));
}

#[test]
fn stop_keeps_the_run_busy_until_the_runtime_confirms_it_stopped() {
    let wire = concat!(
        "{\"type\":\"stop\",\"id\":2,\"run\":\"r1\"}\n",
        "{\"type\":\"prompt\",\"id\":3,\"text\":\"Start again.\"}\n",
    );
    let inputs = commands(PROMPT)
        .take(1)
        .chain([Input::live(Event::ToolStarted {
            seq: 1,
            run: "r1".into(),
            call: "c1".into(),
            tool: "read".into(),
            about: None,
            looks: false,
            called: None,
            list: None,
        })])
        .chain(commands(wire))
        .chain([
            Input::live(Event::ToolEnded {
                seq: 2,
                run: "r1".into(),
                call: "c1".into(),
                tool: "read".into(),
                outcome: psys::protocol::Outcome::Cut,
            }),
            Input::live(Event::Stopped {
                seq: 3,
                run: "r1".into(),
            }),
        ]);
    let runtime = |request| match request {
        Request::Prompt { .. } => accept(request),
        Request::Stop { id: 2, run } if run == "r1" => vec![Event::StillRunning {
            id: 2,
            run,
            calls: vec!["c1".into()],
        }],
        other => panic!("unexpected runtime request {other:?}"),
    };
    let (out, _) = script(Mode::Rpc, inputs, runtime, Exit::Stopped);
    let events = out.events();
    assert_eq!(
        events[3],
        json!({"type":"still_running","id":2,"run":"r1","calls":["c1"]})
    );
    assert_eq!(events[4]["type"], "error");
    assert_eq!(events[4]["id"], 3);
    assert_eq!(events[5]["outcome"], "cut");
    assert_eq!(events[6], json!({"type":"stopped","seq":3,"run":"r1"}));
}
