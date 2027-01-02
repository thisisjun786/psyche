// SPDX-License-Identifier: AGPL-3.0-only
#[path = "program/script.rs"]
mod script;

use psys::cli::{self, Exit};
use psys::program::{Failure, execute};
use psys::protocol::Event;
use psys_outlets::wire;
use psys_types::{Entry, Format, How, MessageId, RunId, Wire};
use script::{Script, prompts};
use serde_json::{Value, json};
use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::sync::Barrier;

fn dispatch(
    script: &Script,
    args: &[&str],
    out: &mut impl Write,
) -> Result<(Exit, String), Failure> {
    let command = cli::parse(args.iter().copied().map(String::from)).unwrap();
    let mut err = Vec::new();
    let exit = execute(script, command, &script.dir, io::empty(), out, &mut err)?;
    Ok((exit, String::from_utf8(err).unwrap()))
}

fn success(script: &Script, args: &[&str], stderr: &str) -> String {
    let mut out = Vec::new();
    let (exit, err) = dispatch(script, args, &mut out).unwrap();
    assert_eq!(exit, Exit::Success);
    assert_eq!(err, stderr);
    String::from_utf8(out).unwrap()
}

#[test]
fn run_records_words_before_revival_and_declines_an_unknown_act_even_with_allow_all() {
    let script = Script::default();
    drop(script.interrupted());
    let mut out = Vec::new();
    let (exit, err) = dispatch(
        &script,
        &[
            "run",
            "--sessions",
            "DIR",
            "--session",
            "NAME",
            "--allow",
            "all",
            "Report status",
        ],
        &mut out,
    )
    .unwrap();
    assert_eq!(exit as u8, 7);
    assert_eq!(
        err,
        "Session NAME resumed\nUnknown outcome for tool: shell\n"
    );
    assert_eq!(out, b"NAME-1 answered Report status\n");
    let items = script.items("NAME");
    assert_eq!(prompts(&items), ["Publish", "Report status"]);
    assert!(items.iter().all(|item| item.run == RunId(1)));
    assert!(matches!(items[5].event, Entry::Words(_)));
    assert!(matches!(items[6].event, Entry::Question { .. }));
    assert!(matches!(
        items[7].event,
        Entry::QuestionClosed { yes: false, .. }
    ));
    assert!(matches!(
        items[8].event,
        Entry::ToolResult {
            how: How::Unknown,
            ..
        }
    ));
    assert_eq!(items[9].event, Entry::Placed(MessageId(2)));
    assert!(matches!(items.last().unwrap().event, Entry::Ended { .. }));
    let traces = script.traces.lock().unwrap();
    let trace = traces["NAME"].lock().unwrap();
    assert_eq!(trace.closes, 1);
    assert_eq!(trace.sent.len(), 2);
    assert!(trace.sent[0].is_continued_by(&trace.sent[1]));
}

#[test]
fn unfinished_run_rejects_changed_settings_or_a_busy_session_without_writing() {
    for (busy, model, effort, code, cause) in [
        (false, "other", "E", 2, "model"),
        (false, "M", "other", 2, "effort"),
        (true, "M", "E", 4, "busy"),
    ] {
        let script = Script::default();
        let interrupted = script.interrupted();
        let writer = busy.then_some(interrupted);
        let path = script.dir.join("NAME");
        let before = fs::read(&path).unwrap();
        let mut out = Vec::new();
        let Failure(exit, reason) = dispatch(
            &script,
            &[
                "run",
                "--sessions",
                "DIR",
                "--session",
                "NAME",
                "--model",
                model,
                "--effort",
                effort,
                "Rejected",
            ],
            &mut out,
        )
        .unwrap_err();
        assert_eq!((exit as u8, reason.as_str()), (code, cause));
        assert!(out.is_empty());
        assert_eq!(fs::read(path).unwrap(), before);
        drop(writer);
        let traces = script.traces.lock().unwrap();
        assert_eq!(traces.len(), 1);
        let trace = traces["NAME"].lock().unwrap();
        assert!(trace.resume_only.is_empty());
        assert!(trace.guides.is_empty());
        assert_eq!(trace.closes, 0);
        assert_eq!(trace.sent.len(), 1);
    }
}

fn front(sent: &Wire) -> (usize, String) {
    use std::fmt::Write;
    let (len, digest) = wire::front(sent);
    let mut hex = String::with_capacity(64);
    for byte in digest {
        write!(hex, "{byte:02x}").unwrap();
    }
    (len, hex)
}

#[test]
fn measuring_rig_continues_one_session_and_reads_both_attempts_offline() {
    for format in [Format::Responses, Format::Messages] {
        measure(format);
    }
}

fn measure(format: Format) {
    let script = Script::new(format);
    let run = |effort, text| {
        [
            "run",
            "--model",
            "M",
            "--effort",
            effort,
            "--sessions",
            "DIR",
            "--session",
            "NAME",
            text,
        ]
    };
    assert_eq!(
        success(
            &script,
            &run("E", "Explain this file"),
            "Session NAME ready\n"
        ),
        "NAME-1 answered Explain this file\n"
    );
    let first = script.items("NAME");
    assert_eq!(
        success(&script, &run("E", "Continue"), "Session NAME resumed\n"),
        "NAME-2 answered Continue\n"
    );
    assert!(matches!(
        dispatch(&script, &run("changed", "Rejected"), &mut Vec::new()),
        Err(Failure(Exit::Session, reason)) if reason == "effort"
    ));

    let cache = success(
        &script,
        &["cache", "--sessions", "DIR", "--session", "NAME", "--jsonl"],
        "",
    );
    assert!(cache.ends_with('\n'));
    let rows: Vec<Value> = cache
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let items = script.items("NAME");
    assert!(items.starts_with(&first));
    let Entry::Opened(opening) = &items[0].event else {
        panic!("expected the original opening")
    };
    assert_eq!(opening.effort, "E");
    assert_eq!(opening.format, format);
    assert_eq!(prompts(&items), ["Explain this file", "Continue"]);
    let traces = script.traces.lock().unwrap();
    assert_eq!(traces.len(), 1);
    let trace = traces["NAME"].lock().unwrap();
    assert_eq!(trace.resume_only, [false, false]);
    assert_eq!(trace.closes, 2);
    let [first, second] = trace.sent.as_slice() else {
        panic!("expected two model requests")
    };
    assert_eq!(first.ends.len(), 1);
    assert_eq!(second.ends.len(), 3);
    assert!(first.is_continued_by(second));
    let (len1, hash1) = front(first);
    let (len2, hash2) = front(second);
    assert_eq!(
        rows,
        [
            json!({
                "type":"usage","engine":null,"session":"NAME",
                "seq":4,"run":"1","request":1,"attempt":1,"rejected":false,
                "model":"M","used":"served","format":format.name(),"account":"test",
                "sent_ms":1700000001000_u64,"first_ms":1700000001150_u64,"ended_ms":1700000001400_u64,
                "front_length":len1,"front":hash1,"reset":null,
                "plain":64,"read":0,"written":1024,"output":8,"miss":"first","cost_usd":null
            }),
            json!({
                "type":"usage","engine":null,"session":"NAME",
                "seq":9,"run":"2","request":2,"attempt":1,"rejected":false,
                "model":"M","used":"served","format":format.name(),"account":"test",
                "sent_ms":1700000002000_u64,"first_ms":1700000002150_u64,"ended_ms":1700000002400_u64,
                "front_length":len2,"front":hash2,"reset":null,
                "plain":64,"read":1024,"written":1024,"output":8,"miss":null,"cost_usd":null
            })
        ]
    );
}

#[test]
fn fork_resolves_a_name_and_resume_opens_only_the_selected_id() {
    let script = Script::default();
    assert_eq!(
        success(
            &script,
            &[
                "run",
                "--sessions",
                "DIR",
                "--session",
                "source",
                "--name",
                "Project notes",
                "go",
            ],
            "Session source ready\n",
        ),
        "source-1 answered go\n"
    );
    assert_eq!(
        success(
            &script,
            &["fork", "--sessions", "DIR", "Project notes", "copy"],
            ""
        ),
        "copy\n"
    );
    assert_eq!(script.items("copy"), script.items("source"));
    assert_eq!(
        success(&script, &["sessions", "--sessions", "DIR"], ""),
        format!(
            "#\tID\tTITLE\tSTARTED\tLAST\tEND\tFOLDER\n\
             1\tcopy\t-\t{0}\t{0}\tdone\t-\n2\tsource\tProject notes\t{0}\t{0}\tdone\t-\n",
            psys_session_journal::local_time(psys_types::At(1)).unwrap()
        )
    );
    assert_eq!(
        success(&script, &["cache", "--sessions", "DIR", "copy"], ""),
        "REQUEST\tTRY\tPLAIN\tREAD\tWRITTEN\tOUTPUT\tMISS\tREJECTED\n\
         1\t1\t64\t0\t1024\t8\tfirst\tfalse\n\
         conversation\taccepted=1\tplain=64\tread=0\twritten=1024\toutput=8\tmisses=1\trejected=0\n"
    );
    let all = success(&script, &["cache", "--sessions", "DIR", "--jsonl"], "");
    let rows: Vec<Value> = all
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["session"], "copy");
    assert_eq!(rows[1]["session"], "source");
    assert_eq!(
        success(&script, &["cache", "--sessions", "DIR"], ""),
        "SESSION\tREQUEST\tTRY\tPLAIN\tREAD\tWRITTEN\tOUTPUT\tMISS\tREJECTED\n\
         copy\t1\t1\t64\t0\t1024\t8\tfirst\tfalse\n\
         source\t1\t1\t64\t0\t1024\t8\tfirst\tfalse\n\
         conversation\taccepted=2\tplain=128\tread=0\twritten=2048\toutput=16\tmisses=2\trejected=0\n"
    );
    for (selector, id) in [("Project notes", "source"), ("copy", "copy")] {
        assert_eq!(
            success(&script, &["resume", "--sessions", "DIR", selector], ""),
            format!("Session {id} resumed\n")
        );
    }
    let traces = script.traces.lock().unwrap();
    let source = traces["source"].lock().unwrap();
    assert_eq!(source.resume_only, [false, true]);
    assert_eq!(source.closes, 2);
    let copy = traces["copy"].lock().unwrap();
    assert_eq!(copy.resume_only, [true]);
    assert_eq!(copy.closes, 1);
}

#[test]
fn broken_answer_pipe_still_closes_the_live_connection() {
    struct Broken;

    impl Write for Broken {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::ErrorKind::BrokenPipe.into())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let script = Script::default();
    let args = ["run", "--sessions", "DIR", "--session", "test", "go"];
    assert!(matches!(
        dispatch(&script, &args, &mut Broken),
        Err(Failure(Exit::Failed, _))
    ));
    assert_eq!(prompts(&script.items("test")), ["go"]);
    let traces = script.traces.lock().unwrap();
    assert_eq!(traces["test"].lock().unwrap().closes, 1);
}

#[test]
fn one_hundred_parallel_sessions_keep_prompts_events_and_receipts_separate() {
    const COUNT: usize = 100;
    let script = &Script::default();
    let start = &Barrier::new(COUNT);
    std::thread::scope(|scope| {
        for i in 0..COUNT {
            scope.spawn(move || {
                let session = format!("s{i}");
                let text = format!("prompt {i}");
                let args = [
                    "run",
                    "--sessions",
                    "DIR",
                    "--session",
                    &session,
                    "--jsonl",
                    &text,
                ];
                start.wait();
                let stream = success(script, &args, "");
                let events: Vec<Event> = stream
                    .lines()
                    .map(|line| serde_json::from_str(line).unwrap())
                    .collect();
                let items = script.items(&session);
                let run = items[0].run.0.to_string();
                let (front_length, fingerprint) = {
                    let traces = script.traces.lock().unwrap();
                    let trace = traces[&session].lock().unwrap();
                    assert_eq!(trace.sent.len(), 1);
                    front(&trace.sent[0])
                };
                assert_eq!(
                    events,
                    [
                        Event::Ready {
                            version: 1,
                            session: session.clone(),
                            resumed: false,
                        },
                        Event::Accepted {
                            id: 1,
                            run: run.clone(),
                            message: "m1".into(),
                        },
                        Event::Usage {
                            delegated: None,
                            rejected: false,
                            seq: 4,
                            run: run.clone(),
                            request: 1,
                            attempt: 1,
                            model: "default".into(),
                            used: Some("served".into()),
                            format: "openai-responses".into(),
                            account: Some("test".into()),
                            sent: 1_700_000_001_000,
                            first_piece: Some(1_700_000_001_150),
                            ended: 1_700_000_001_400,
                            front_length: front_length as u64,
                            fingerprint,
                            reset: None,
                            plain: Some(64),
                            read: Some(0),
                            written: Some(1024),
                            output: Some(8),
                            miss: Some("first".into()),
                            cost_usd: None,
                        },
                        Event::Done {
                            seq: 6,
                            run,
                            answer: format!("{session}-1 answered {text}"),
                        },
                    ]
                );
                let cache = success(
                    script,
                    &["cache", "--sessions", "DIR", &session, "--jsonl"],
                    "",
                );
                let mut expected = serde_json::to_value(&events[2]).unwrap();
                expected["engine"] = Value::Null;
                expected["cost_usd"] = Value::Null;
                expected["session"] = json!(session);
                assert_eq!(serde_json::from_str::<Value>(&cache).unwrap(), expected);
            });
        }
    });
    let traces = script.traces.lock().unwrap();
    assert_eq!(traces.len(), COUNT);
    let mut runs = std::collections::HashSet::new();
    for i in 0..COUNT {
        let session = format!("s{i}");
        let trace = traces[&session].lock().unwrap();
        let items = script.items(&session);
        assert!(runs.insert(items[0].run));
        assert_eq!(prompts(&items), [format!("prompt {i}")]);
        assert_eq!(trace.resume_only, [false]);
        assert_eq!(trace.closes, 1);
    }
}

#[test]
fn working_directory_is_only_in_the_recorded_tail_on_both_wires() {
    for format in [Format::Messages, Format::Responses] {
        let script = Script::new(format);
        let a = script.dir.join("first folder");
        let b = script.dir.join("second folder");
        fs::create_dir(&a).unwrap();
        fs::create_dir(&b).unwrap();
        let run = |session: &str, dir: &Path| {
            let args = [
                "run",
                "--sessions",
                "DIR",
                "--session",
                session,
                "--instructions",
                "Stable.",
                "go",
            ];
            let command = cli::parse(args.into_iter().map(String::from)).unwrap();
            assert_eq!(
                execute(
                    &script,
                    command,
                    dir,
                    io::empty(),
                    &mut io::sink(),
                    &mut io::sink()
                )
                .unwrap(),
                Exit::Success
            );
        };
        run("one", &a);
        let original = script.items("one");
        run("two", &b);
        run("one", &b);
        assert!(script.items("one").starts_with(&original));
        let traces = script.traces.lock().unwrap();
        let first = traces["one"].lock().unwrap();
        let other = traces["two"].lock().unwrap();
        assert_eq!(first.sent.len(), 2);
        assert_eq!(other.sent.len(), 1);
        assert!(first.sent[0].is_continued_by(&first.sent[1]));
        let request = |wire: &Wire| serde_json::from_slice::<Value>(&wire.bytes).unwrap();
        let initial = request(&first.sent[0]);
        let second = request(&other.sent[0]);
        let resumed = request(&first.sent[1]);
        for (name, dir, sent) in [
            ("one", &a, &initial),
            ("two", &b, &second),
            ("one", &a, &resumed),
        ] {
            let path = dir.canonicalize().unwrap();
            let tail = format!("Working directory: {}", path.display());
            let items = script.items(name);
            let Entry::Opened(open) = &items[0].event else {
                panic!("missing opening")
            };
            assert_eq!(open.fixed, "Stable.");
            assert_eq!(open.tail, tail);
            assert_eq!(Path::new(&open.grant.folder), path);
            match format {
                Format::Messages => {
                    assert_eq!(sent["system"].as_array().unwrap().len(), 2);
                    assert_eq!(sent["system"][0]["text"], "Stable.");
                    assert_eq!(sent["system"][1]["text"], tail);
                }
                Format::Responses => {
                    assert_eq!(sent["instructions"], format!("Stable.\n\n{tail}"));
                    assert!(sent["prompt_cache_key"].is_string());
                    assert_eq!(sent["prompt_cache_key"], initial["prompt_cache_key"]);
                }
            }
        }
    }
}

#[test]
fn reopened_folder_notes_follow_the_original_registered_order_and_keep_the_front() {
    let script = Script::default();
    let child = script.dir.join("child");
    fs::create_dir(&child).unwrap();
    fs::create_dir(script.dir.join(".git")).unwrap();
    fs::write(script.dir.join("AGENTS.md"), "outer").unwrap();
    let run = |guide, text| {
        fs::write(child.join("AGENTS.md"), guide).unwrap();
        let args = [
            "run",
            "--sessions",
            "DIR",
            "--session",
            "local",
            "--instructions",
            "fixed",
            text,
        ];
        let command = cli::parse(args.into_iter().map(String::from)).unwrap();
        assert_eq!(
            execute(
                &script,
                command,
                &child,
                io::empty(),
                &mut io::sink(),
                &mut io::sink()
            )
            .unwrap(),
            Exit::Success
        );
    };
    run("inner", "first");
    let original = script.items("local");
    run("updated", "second");
    let items = script.items("local");
    assert!(items.starts_with(&original));
    let tail = format!(
        "Working directory: {}",
        child.canonicalize().unwrap().display()
    );
    assert!(matches!(&items[0].event, Entry::Opened(o) if o.fixed == "fixed" && o.tail == tail));
    let notes: Vec<_> = items
        .iter()
        .filter_map(|item| match &item.event {
            Entry::Note(plug, note) => Some((plug.as_str(), note.text.as_str())),
            _ => None,
        })
        .collect();
    assert_eq!(&notes[..2], &[("folder", "outer"), ("folder", "inner")]);
    assert_eq!(notes.len(), 3);
    assert!(notes[2].1.ends_with("updated"));
    let traces = script.traces.lock().unwrap();
    let trace = traces["local"].lock().unwrap();
    assert!(trace.sent[0].is_continued_by(&trace.sent[1]));
}

#[test]
fn a_guide_that_turns_unreadable_is_skipped_with_a_warning_and_words_still_arrive() {
    let script = Script::default();
    let path = script.dir.join("AGENTS.md");
    fs::write(&path, "original").unwrap();
    struct BreakOnReady<'a>(&'a Path);
    impl Write for BreakOnReady<'_> {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            fs::write(self.0, [0xff])
        }
    }
    let args = ["rpc", "--sessions", "DIR", "--session", "local"];
    let command = cli::parse(args.into_iter().map(String::from)).unwrap();
    let input = io::Cursor::new(b"{\"type\":\"prompt\",\"id\":1,\"text\":\"go\"}\n");
    let mut err = Vec::new();
    assert_eq!(
        execute(
            &script,
            command,
            &script.dir,
            input,
            &mut BreakOnReady(&path),
            &mut err
        )
        .unwrap(),
        Exit::Success
    );
    let warning = String::from_utf8(err).unwrap();
    assert!(warning.contains("AGENTS.md") && warning.contains("Skipping"));
    let items = script.items("local");
    assert_eq!(prompts(&items), ["go"]);
    assert!(matches!(&items[1].event, Entry::Note(_, note) if note.text == "original"));
    assert!(matches!(items[2].event, Entry::Note(..)));
    assert!(matches!(items[3].event, Entry::Words(_)));
    let traces = script.traces.lock().unwrap();
    assert!(traces["local"].lock().unwrap().guides.is_empty());
}

#[test]
fn missing_attachment_reports_path_and_cause_before_open() {
    let script = Script::default();
    let args = ["run", "--sessions", "DIR", "--file", "missing.txt"];
    let command = cli::parse(args.into_iter().map(String::from)).unwrap();
    let mut err = Vec::new();
    let failure = execute(
        &script,
        command,
        &script.dir,
        io::empty(),
        &mut io::sink(),
        &mut err,
    )
    .unwrap_err();
    assert_eq!(failure.0, Exit::Usage);
    let reason = fs::metadata(script.dir.join("missing.txt"))
        .unwrap_err()
        .to_string();
    let diagnostic = String::from_utf8(err).unwrap();
    assert!(
        diagnostic.contains("missing.txt") && diagnostic.contains(&reason),
        "{diagnostic}"
    );
    assert!(script.traces.lock().unwrap().is_empty());
}

#[test]
fn changed_folder_guide_is_appended_once_before_the_next_words() {
    use std::io::Cursor;
    let script = Script::default();
    let dir = &script.dir;
    fs::create_dir(dir.join(".git")).unwrap();
    let path = dir.join("AGENTS.md");
    fs::write(&path, "original").unwrap();
    let args = ["rpc", "--sessions", "DIR", "--session", "local"];
    let command = cli::parse(args.into_iter().map(String::from)).unwrap();
    // Updating the file at Ready makes the next command observe the change.
    struct Update<'a>(&'a Path, bool);
    impl Write for Update<'_> {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            if !self.1 {
                fs::write(self.0, "revised")?;
                self.1 = true;
            }
            Ok(())
        }
    }
    let input = Cursor::new(b"{\"type\":\"prompt\",\"id\":1,\"text\":\"go\"}\n");
    let result = execute(
        &script,
        command,
        dir,
        input,
        &mut Update(&path, false),
        &mut io::sink(),
    );
    assert_eq!(result.unwrap(), Exit::Success);
    let items = script.items("local");
    assert_eq!(prompts(&items), ["go"]);
    let notes: Vec<_> = items
        .iter()
        .filter_map(|item| match &item.event {
            Entry::Note(_, note) => Some((item.seq, note.text.as_str())),
            _ => None,
        })
        .collect();
    assert_eq!(notes.len(), 2);
    assert_eq!(notes[0], (2, "original"));
    assert_eq!(notes[1].0, 3);
    assert!(notes[1].1.ends_with("revised"));
    assert!(matches!(items[3].event, Entry::Words(_)));
    let traces = script.traces.lock().unwrap();
    let trace = traces["local"].lock().unwrap();
    assert_eq!(trace.guides[0].1, "revised");
    assert!(trace.instructions.is_none());
    assert!(matches!(&items[0].event, Entry::Opened(o) if o.fixed.is_empty()));
}
