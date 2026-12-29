// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
mod support;

use psyche_types::Format;
use serde_json::{Value, json};
use std::{fs, path::Path, process::Output};
use support::Gateway;

const FORMATS: [Format; 2] = [Format::Messages, Format::Responses];
const LONG_KEY: &str = "sk-9f3kd02mfkq81";
const PROMPT: &str = "Read note.txt and report back.";

fn messages(block: Value, stop: &str) -> String {
    [
        json!({"type":"message_start","message":{}}),
        json!({"type":"content_block_start","index":0,"content_block":block}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"message_delta","delta":{"stop_reason":stop}}),
        json!({"type":"message_stop"}),
    ]
    .iter()
    .map(|event| format!("data: {event}\n\n"))
    .collect()
}

fn responses(item: Value) -> String {
    let event = json!({"type":"response.completed","response":{"output":[item]}});
    format!("data: {event}\n\n")
}

fn gateway(format: Format) -> Gateway {
    Gateway::new(replies(format))
}

fn replies(format: Format) -> Vec<String> {
    let args = json!({"path":"note.txt"});
    match format {
        Format::Messages => vec![
            messages(
                json!({"type":"tool_use","id":"r1","name":"read","input":args}),
                "tool_use",
            ),
            messages(json!({"type":"text","text":"ALL DONE"}), "end_turn"),
        ],
        Format::Responses => vec![
            responses(json!({
                "type":"function_call","call_id":"r1","name":"read","arguments":args.to_string()
            })),
            responses(json!({
                "type":"message","role":"assistant",
                "content":[{"type":"output_text","text":"ALL DONE"}]
            })),
        ],
    }
}

fn run(root: &Path, server: &Gateway, format: Format, key: &str, session: &str) -> Output {
    support::binary()
        .current_dir(root.join("work"))
        .env("PSYCHE_HOME", root.join("home"))
        .env("PSYCHE_ENGINES", "none")
        .env("PSYCHE_FORMAT", format.name())
        .env("ICARUS_BASE_URL", server.base_url())
        .env("ICARUS_API_KEY", key)
        .args(["run", "--session", session, "--model", "fixture", PROMPT])
        .output()
        .unwrap()
}

fn read_result(format: Format, body: &Value) -> &str {
    match format {
        Format::Messages => {
            let result = body["messages"]
                .as_array()
                .unwrap()
                .iter()
                .flat_map(|message| message["content"].as_array().unwrap())
                .find(|block| block["type"] == "tool_result" && block["tool_use_id"] == "r1")
                .expect("missing read result");
            assert_eq!(result["is_error"], false);
            result["content"].as_str().unwrap()
        }
        Format::Responses => {
            let result = body["input"]
                .as_array()
                .unwrap()
                .iter()
                .find(|item| item["type"] == "function_call_output" && item["call_id"] == "r1")
                .expect("missing read output");
            result["output"].as_str().unwrap()
        }
    }
}

fn read_then_answer(root: &Path, format: Format, key: &str, note: &str, expected: &str) {
    fs::create_dir(root.join("work")).unwrap();
    fs::write(root.join("work/note.txt"), note).unwrap();
    let server = gateway(format);
    let output = run(root, &server, format, key, "reading");
    let stdout = String::from_utf8(output.stdout).unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    if key.len() >= 8 {
        assert!(!stdout.contains(key) && !stderr.contains(key));
    }
    assert_eq!(output.status.code(), Some(0), "{format:?}: {stderr}");
    assert!(stdout.contains("ALL DONE"));
    assert!(!stdout.contains("<<<TOOL_OUTPUT_DATA_ONLY>>>"));
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    for body in &requests {
        assert_eq!(body["model"], "fixture");
        if key.len() >= 8 {
            assert!(!body.to_string().contains(key));
        }
    }
    assert!(requests[0].to_string().contains(PROMPT));
    assert!(!requests[0].to_string().contains(expected));
    assert!(read_result(format, &requests[1]).contains(expected));
}

#[test]
fn bound_folder_requires_the_setting_even_without_engines() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir(root.path().join("work")).unwrap();
    let sessions = root.path().join("home/sessions");
    fs::create_dir_all(&sessions).unwrap();
    fs::write(sessions.join("engines.postgres"), r#"["id","token"]"#).unwrap();
    let server = Gateway::new(vec![]);
    let output = run(root.path(), &server, Format::Responses, "local", "bound");
    assert_eq!(output.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&output.stderr).contains("set PSYCHE_SEAT_POSTGRES"));
    assert!(!sessions.join("engines.json").exists());
    assert!(!sessions.join("bound").exists());
    assert!(server.requests().is_empty());
}

#[test]
fn losing_engine_storage_stops_the_next_request_and_names_the_failure() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir(root.path().join("work")).unwrap();
    fs::write(root.path().join("work/note.txt"), "ordinary result").unwrap();
    let path = root.path().join("home/sessions/engines.json");
    let mut first = true;
    let server = Gateway::observed(replies(Format::Responses), move |_| {
        if first {
            first = false;
            fs::rename(&path, path.with_extension("offline")).unwrap();
        }
        true
    });
    let output = run(root.path(), &server, Format::Responses, "local", "offline");
    assert_eq!(server.requests().len(), 1);
    assert!(!output.status.success());
    let cause = String::from_utf8(output.stderr).unwrap();
    assert_eq!(cause.matches("Mnemosyne").count(), 1, "{cause}");
}

#[test]
fn ordinary_gateway_keys_allow_a_real_read_and_answer() {
    for key in ["local", "none", "x", LONG_KEY] {
        for format in FORMATS {
            let root = tempfile::tempdir().unwrap();
            let note = "orchard visitor 417";
            read_then_answer(root.path(), format, key, note, note);
        }
    }
}

fn check_home(dir: &Path, key: &str, expected: &str) -> usize {
    let mut results = 0;
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        assert!(!path.file_name().unwrap().to_string_lossy().contains(key));
        if path.is_dir() {
            results += check_home(&path, key, expected);
            continue;
        }
        let bytes = fs::read(&path).unwrap();
        assert!(!bytes.windows(key.len()).any(|w| w == key.as_bytes()));
        if path.extension().is_some_and(|ext| ext == "jsonl") {
            for line in std::str::from_utf8(&bytes).unwrap().lines() {
                let row: Value = serde_json::from_str(line).unwrap();
                for entry in row["lines"].as_array().unwrap() {
                    let line: Value = serde_json::from_str(entry.as_str().unwrap()).unwrap();
                    let item = &line["item"];
                    if item["kind"] == "tool_result" {
                        assert_eq!(item["data"]["how"], "done");
                        let text = item["data"]["text"].as_str().unwrap();
                        assert!(text.contains(expected));
                        assert!(!text.contains("<<<TOOL_OUTPUT_DATA_ONLY>>>"));
                        results += 1;
                    }
                }
            }
        }
    }
    results
}

#[test]
fn eight_byte_gateway_key_is_masked_in_the_read_result_and_journal() {
    let key = "q7Bm4N2z";
    assert_eq!(key.len(), 8);
    let note = format!("orchard {key} visitor");
    let expected = "orchard «redacted-secret» visitor";
    for format in FORMATS {
        let root = tempfile::tempdir().unwrap();
        read_then_answer(root.path(), format, key, &note, expected);
        assert_eq!(check_home(&root.path().join("home"), key, expected), 1);
    }
}

#[test]
#[ignore = "requires an isolated local PostgreSQL test database"]
fn engine_setting_is_hidden_on_creation_and_reopen() {
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    let home = root.path().join("home");
    fs::create_dir(&work).unwrap();
    let marker = format!("Z{}Q", std::process::id());
    let mut setting = ["host", "user", "dbname", "port"]
        .into_iter()
        .zip(["PGHOST", "PGUSER", "PGDATABASE", "PGPORT"])
        .map(|(key, var)| format!("{key}={}", std::env::var(var).expect(var)))
        .collect::<Vec<_>>()
        .join(" ");
    setting.push_str(&format!(" password={marker}"));
    fs::write(work.join("note.txt"), format!("orchard {setting} visitor")).unwrap();
    let expected = "orchard «redacted-secret» visitor";
    for first in [true, false] {
        let server = if first {
            gateway(Format::Responses)
        } else {
            Gateway::new(vec![responses(json!({
                "type":"message","role":"assistant",
                "content":[{"type":"output_text","text":"STILL HERE"}]
            }))])
        };
        let output = support::binary()
            .current_dir(&work)
            .env("PSYCHE_HOME", &home)
            .env("PSYCHE_ENGINES", "none")
            .env("PSYCHE_FORMAT", Format::Responses.name())
            .env("ICARUS_BASE_URL", server.base_url())
            .env("ICARUS_API_KEY", "local")
            .env("PSYCHE_SEAT_POSTGRES", &setting)
            .args(["run", "--session", "reading", "--model", "fixture", PROMPT])
            .output()
            .unwrap();
        for bytes in [&output.stdout, &output.stderr] {
            assert!(!String::from_utf8_lossy(bytes).contains(&marker));
        }
        assert!(output.status.success());
        assert!(home.join("sessions/engines.postgres").is_file());
        assert!(!home.join("sessions/engines.json").exists());
        let requests = server.requests();
        assert_eq!(requests.len(), if first { 2 } else { 1 });
        assert!(requests.iter().all(|r| !r.to_string().contains(&marker)));
        assert!(read_result(Format::Responses, requests.last().unwrap()).contains(expected));
        assert_eq!(check_home(&home, &marker, expected), 1);
    }
}

#[test]
#[ignore = "requires an isolated local PostgreSQL test database"]
fn an_opening_refuses_to_go_on_before_the_last_memories_are_stored() {
    let root = tempfile::tempdir().unwrap();
    let setting = ["host", "user", "dbname", "port"]
        .into_iter()
        .zip(["PGHOST", "PGUSER", "PGDATABASE", "PGPORT"])
        .map(|(key, var)| format!("{key}={}", std::env::var(var).expect(var)))
        .collect::<Vec<_>>()
        .join(" ");
    let rename = |from: &str, to: &str| {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            let connected = tokio_postgres::connect(&setting, tokio_postgres::NoTls).await;
            let (db, driver) = connected.unwrap();
            tokio::spawn(driver);
            db.batch_execute(&format!("ALTER TABLE psyche_seat.{from} RENAME TO {to}"))
                .await
                .unwrap();
        });
    };
    let work = root.path().join("work");
    fs::create_dir(&work).unwrap();
    let command = || {
        let mut command = support::binary();
        command
            .current_dir(&work)
            .env("PSYCHE_HOME", root.path().join("home"))
            .env("PSYCHE_ENGINES", "moirai")
            .env("PSYCHE_SEAT_POSTGRES", &setting);
        command
    };
    let say = || {
        let server = Gateway::new(vec![responses(json!({
            "type":"message","role":"assistant",
            "content":[{"type":"output_text","text":"HELLO"}]
        }))]);
        let output = command()
            .env("PSYCHE_FORMAT", Format::Responses.name())
            .env("ICARUS_BASE_URL", server.base_url())
            .env("ICARUS_API_KEY", "local")
            .args(["run", "--session", "talk", "--model", "fixture", "Hello."])
            .output()
            .unwrap();
        (output, server.requests().len())
    };
    let (output, _) = say();
    assert!(output.status.success(), "{output:?}");
    rename("memories", "memories_away");
    let (output, requests) = say();
    rename("memories_away", "memories");
    assert_eq!((output.status.code(), requests), (Some(4), 0));
    let cause = String::from_utf8(output.stderr).unwrap();
    assert!(cause.contains("None was lost"), "{cause}");
    let (output, _) = say();
    assert!(output.status.success(), "{output:?}");

    // The health check opens the same storage and finds nothing.
    let output = command().arg("doctor").output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let found = String::from_utf8(output.stdout).unwrap();
    assert_eq!(found, "No decision has been open for too long.\n");
}

#[test]
#[ignore = "requires PSYCHE_POSTGRES_PROGRAMS, the unpacked PostgreSQL archive"]
fn a_conversation_brings_its_own_database_and_takes_it_down_again() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    fs::create_dir(root.path().join("work")).unwrap();
    fs::write(root.path().join("work/note.txt"), "a managed visitor").unwrap();
    let programs = std::env::var_os("PSYCHE_POSTGRES_PROGRAMS").unwrap();
    let database =
        psyche_storage::server::Server::new(Path::new(&programs), &home.join("postgres")).unwrap();
    let psyche = |server: &Gateway, setting: &str, args: &[&str]| {
        support::binary()
            .current_dir(root.path().join("work"))
            .env("PSYCHE_HOME", &home)
            .env("PSYCHE_ENGINES", "none")
            .env("PSYCHE_FORMAT", Format::Responses.name())
            .env("ICARUS_BASE_URL", server.base_url())
            .env("ICARUS_API_KEY", "local")
            .env("PSYCHE_SEAT_POSTGRES", setting)
            .env("PSYCHE_POSTGRES_PROGRAMS", &programs)
            .args(args)
            .output()
            .unwrap()
    };
    let run = ["run", "--session", "reading", "--model", "fixture", PROMPT];
    let server = gateway(Format::Responses);
    let output = psyche(&server, "managed", &run);
    let cause = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{cause}");
    assert!(cause.contains("preparing the database"), "{cause}");
    let sent = server.requests();
    // The setting is an ordinary word, not a secret to mask.
    assert!(read_result(Format::Responses, sent.last().unwrap()).contains("a managed visitor"));
    let sessions = home.join("sessions");
    assert!(sessions.join("engines.postgres").is_file());
    assert!(!sessions.join("engines.json").exists());
    assert!(!database.ready().unwrap(), "left the database running");

    // Neither choice stands in for the other, in either direction.
    let silent = Gateway::new(vec![]);
    let absent = format!("host={}", root.path().join("absent").display());
    let output = psyche(&silent, &absent, &run);
    assert!(!output.status.success() && !database.ready().unwrap());
    let pid = home.join("postgres/data/PG_VERSION");
    fs::rename(&pid, pid.with_extension("away")).unwrap();
    let output = psyche(&silent, "managed", &run);
    assert_eq!(output.status.code(), Some(4));
    assert!(String::from_utf8_lossy(&output.stderr).contains("managed database"));
    assert!(silent.requests().is_empty() && !sessions.join("engines.json").exists());
    fs::rename(pid.with_extension("away"), &pid).unwrap();

    // A database that a person started stays until they stop it.
    let answer = |args: &[&str]| {
        let output = psyche(&silent, "managed", args);
        (
            output.status.code().unwrap(),
            String::from_utf8(output.stdout).unwrap(),
        )
    };
    assert_eq!(answer(&["status"]), (1, "database stopped\n".into()));
    assert_eq!(
        answer(&["start"]),
        (0, "database ready\ncore ready\n".into())
    );
    let again = Gateway::new(vec![responses(json!({
        "type":"message","role":"assistant",
        "content":[{"type":"output_text","text":"STILL HERE"}]
    }))]);
    assert!(psyche(&again, "managed", &run).status.success());
    assert_eq!(answer(&["status"]), (0, "database ready\n".into()));
    assert_eq!(answer(&["stop"]), (0, "database stopped\n".into()));
    assert_eq!(answer(&["stop"]), (0, "database was not running\n".into()));
    assert!(!database.ready().unwrap());
}

#[test]
fn creation_and_fork_explain_the_new_identifier_limit() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir(root.path().join("work")).unwrap();
    let server = gateway(Format::Responses);
    let source = "s".repeat(111);
    let long = "t".repeat(112);
    fs::write(root.path().join("work/note.txt"), "read this").unwrap();
    assert!(
        run(root.path(), &server, Format::Responses, "local", &source)
            .status
            .success()
    );
    let create = run(root.path(), &server, Format::Responses, "local", &long);
    let fork = support::binary()
        .env("PSYCHE_HOME", root.path().join("home"))
        .args(["fork", &source, &long])
        .output()
        .unwrap();
    for result in [create, fork] {
        assert!(!result.status.success());
        let message = String::from_utf8(result.stderr).unwrap();
        assert!(message.contains("111 bytes"), "{message}");
    }
}

#[test]
fn hidden_session_name_is_refused_without_echoing_the_key() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir(root.path().join("work")).unwrap();
    let server = Gateway::new(vec![]);
    let session = format!("reading-{LONG_KEY}-today");
    let output = run(root.path(), &server, Format::Messages, LONG_KEY, &session);
    assert!(!output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(!stdout.contains(LONG_KEY) && !stderr.contains(LONG_KEY));
    let diagnostic = stderr.to_lowercase();
    assert!(diagnostic.contains("hidden") && diagnostic.contains("session"));
}

#[test]
#[ignore = "requires an isolated local TCP PostgreSQL test database"]
fn postgres_loss_mid_request_blocks_the_proposed_action_and_any_reply() {
    use std::net::{Shutdown, TcpListener, TcpStream};
    // Give only this session a one-connection route. Closing the two
    // sockets cuts off both the active connection and all reconnects.
    let tunnel = TcpListener::bind("127.0.0.1:0").unwrap();
    let setting = format!(
        "host=127.0.0.1 port={} user={} dbname={}",
        tunnel.local_addr().unwrap().port(),
        std::env::var("PGUSER").unwrap(),
        std::env::var("PGDATABASE").unwrap(),
    );
    let (send, close) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let (mut client, _) = tunnel.accept().unwrap();
        drop(tunnel);
        let port = std::env::var("PGPORT").unwrap().parse::<u16>().unwrap();
        let mut server = TcpStream::connect(("127.0.0.1", port)).unwrap();
        send.send(client.try_clone().unwrap()).unwrap();
        let mut upstream = server.try_clone().unwrap();
        let mut downstream = client.try_clone().unwrap();
        std::thread::spawn(move || {
            let _ = std::io::copy(&mut client, &mut upstream);
            let _ = upstream.shutdown(Shutdown::Both);
        });
        let _ = std::io::copy(&mut server, &mut downstream);
    });
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let work = root.path().join("work");
    fs::create_dir(&work).unwrap();
    let call = responses(json!({
        "type":"function_call","call_id":"s1","name":"shell",
        "arguments":json!({"command":"touch released"}).to_string()
    }));
    let gateway = Gateway::observed(vec![call], move |_| {
        close.recv().unwrap().shutdown(Shutdown::Both).unwrap();
        true
    });
    let output = support::binary()
        .current_dir(&work)
        .env("PSYCHE_HOME", &home)
        .env("PSYCHE_ENGINES", "none")
        .env("PSYCHE_FORMAT", Format::Responses.name())
        .env("ICARUS_BASE_URL", gateway.base_url())
        .env("ICARUS_API_KEY", "local")
        .env("PSYCHE_SEAT_POSTGRES", setting)
        .args(["run", "--allow", "shell", "--model", "fixture", "Go"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("Mnemosyne"));
    assert_eq!(gateway.requests().len(), 1);
    assert!(!work.join("released").exists());
    assert!(!home.join("sessions/engines.json").exists());
}

#[test]
fn rejected_responses_record_the_structural_reason_without_the_payload() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir(root.path().join("work")).unwrap();
    let call = json!({"type":"function_call","call_id":"private-identifier",
        "name":"read","arguments":"{\"path\":\"private-path\"}"});
    let event = json!({"type":"response.completed","response":{"status":"completed",
        "usage":{"output_tokens":241},"output":[call,call]}});
    let server = Gateway::new(vec![format!("data: {event}\n\n"); 4]);
    let output = run(root.path(), &server, Format::Responses, LONG_KEY, "invalid");
    assert!(!output.status.success());
    let file = format!("s{}.jsonl", base16ct::lower::encode_string(b"invalid"));
    let journal = fs::read_dir(root.path().join("home/sessions"))
        .unwrap()
        .find_map(|entry| fs::read_to_string(entry.unwrap().path().join(&file)).ok())
        .unwrap();
    assert!(journal.contains("Responses repeated a function call ID."));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("Responses repeated a function call ID.")
    );
    for text in ["private-identifier", "private-path", LONG_KEY] {
        assert!(!journal.contains(text));
        assert!(!String::from_utf8_lossy(&output.stderr).contains(text));
    }
    assert_eq!(server.requests().len(), 4);
}

// Synthetic signed thinking, using the envelope a translating gateway
// puts in its Responses stream.
const THINKING: &str = concat!(
    "gateway-claude1:",
    "eyJ0eXBlIjoidGhpbmtpbmciLCJ0aGlua2luZyI6IkNoZWNrIHRoZSBmaWxlcy4i",
    "LCJzaWduYXR1cmUiOiJjMmxuYm1WayJ9"
);

fn haiku_reply(with_message: bool, encrypted: &str) -> String {
    let mut output = vec![json!({"type":"reasoning","id":"rs_1","status":"completed",
        "summary":[{"type":"summary_text","text":"Check the files."}],
        "encrypted_content":encrypted})];
    let mut stream = String::new();
    if with_message {
        let delta = json!({"type":"response.output_text.delta","content_index":0,
            "delta":"Checking.","item_id":"msg_1","logprobs":[],"output_index":1,"sequence_number":9});
        stream.push_str(&format!("data: {delta}\n\n"));
        output.push(json!({"type":"message","id":"msg_1","role":"assistant",
            "status":"completed","phase":"commentary",
            "content":[{"type":"output_text","text":"Checking."}]}));
    }
    for n in 1..=2 {
        output.push(json!({"type":"function_call","id":format!("fc_{n}"),
            "call_id":format!("toolu_{n}"),"status":"completed","name":"read",
            "arguments":json!({"path":"note.txt"}).to_string()}));
    }
    let event = json!({"type":"response.completed","sequence_number":24,
        "response":{"id":"resp_1","object":"response","created_at":123,
        "model":"hub/claude/claude-haiku-5-5","parallel_tool_calls":true,
        "tool_choice":"auto","tools":[],"incomplete_details":null,"status":"completed",
        "usage":{"input_tokens":6729,"output_tokens":272},"output":output}});
    format!("{stream}data: {event}\n\n")
}

fn run_haiku(root: &Path, server: &Gateway) -> Output {
    fs::create_dir(root.join("work")).unwrap();
    fs::write(root.join("work/note.txt"), "orchard").unwrap();
    support::binary()
        .current_dir(root.join("work"))
        .env("PSYCHE_HOME", root.join("home"))
        .env("PSYCHE_FORMAT", Format::Responses.name())
        .env("PSYCHE_CONTEXT_WINDOW", "1048576")
        .env("ICARUS_BASE_URL", server.base_url())
        .env("ICARUS_API_KEY", LONG_KEY)
        .args([
            "run",
            "--session",
            "work",
            "--model",
            "hub/claude/claude-haiku-5-5",
            "--effort",
            "high",
            "--jsonl",
            "--allow",
            "all",
            "--",
            PROMPT,
        ])
        .output()
        .unwrap()
}

#[test]
fn gateway_signed_reasoning_survives_both_tool_turns() {
    for with_message in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let server = Gateway::new(vec![
            haiku_reply(with_message, THINKING),
            replies(Format::Responses).pop().unwrap(),
        ]);
        let output = run_haiku(root.path(), &server);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let requests = server.requests();
        assert_eq!(requests.len(), 2);
        let items = requests[1]["input"].as_array().unwrap();
        assert!(items.iter().any(|i| i["encrypted_content"] == THINKING));
        let results: Vec<_> = items
            .iter()
            .filter(|i| i["type"] == "function_call_output")
            .collect();
        assert_eq!(results.len(), 2);
        for id in ["toolu_1", "toolu_2"] {
            assert!(
                results.iter().any(
                    |r| r["call_id"] == id && r["output"].as_str().unwrap().contains("orchard")
                )
            );
        }
        assert!(!String::from_utf8_lossy(&output.stdout).contains(THINKING));
    }
}

#[test]
fn gateway_invalid_envelope_blocks_both_calls_with_a_safe_reason() {
    let root = tempfile::tempdir().unwrap();
    let bad = format!("{THINKING}.private-data");
    let server = Gateway::new(vec![haiku_reply(false, &bad)]);
    let output = run_haiku(root.path(), &server);
    assert!(!output.status.success());
    assert_eq!(server.requests().len(), 1);
    let events = String::from_utf8(output.stdout).unwrap();
    assert!(events.contains("local_policy_block"));
    assert!(!events.contains("module_unavailable"));
    assert!(events.contains("protected model field"));
    assert!(!events.contains("private-data") && !events.contains("toolu_"));
    assert!(!String::from_utf8_lossy(&output.stderr).contains("private-data"));
}

fn unsafe_read() -> String {
    responses(json!({
        "type":"function_call","call_id":"unsafe","name":"read",
        "arguments":json!({"path":"password=spring882"}).to_string()
    }))
}

#[test]
fn a_corrected_read_executes_and_resets_the_policy_limit() {
    let root = tempfile::tempdir().unwrap();
    let mut script = vec![
        unsafe_read(),
        replies(Format::Responses).remove(0),
        unsafe_read(),
    ];
    script.push(responses(json!({
        "type":"message","role":"assistant",
        "content":[{"type":"output_text","text":"ALL DONE password=spring882"}]
    })));
    let server = Gateway::new(script);
    let output = run_haiku(root.path(), &server);
    // One-shot runs retain exit 6 for any refused act, even with a final answer.
    assert_eq!(output.status.code(), Some(6));
    let events = String::from_utf8(output.stdout).unwrap();
    assert!(events.contains("ALL DONE") && events.contains("«redacted-secret»"));
    assert!(!events.contains("spring882") && !events.contains("local_policy_block"));
    let requests = server.requests();
    assert_eq!(requests.len(), 4);
    let refusal = requests[1]["input"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["type"] == "function_call_output")
        .unwrap();
    assert_eq!(refusal["call_id"], "unsafe");
    let reason = refusal["output"].as_str().unwrap();
    assert!(reason.contains("arguments") && reason.contains("retry"));
    assert!(read_result(Format::Responses, &requests[2]).contains("orchard"));
    assert!(!format!("{requests:?}").contains("spring882"));
    let file = format!("s{}.jsonl", base16ct::lower::encode_string(b"work"));
    let journal = fs::read_dir(root.path().join("home/sessions"))
        .unwrap()
        .find_map(|entry| fs::read_to_string(entry.unwrap().path().join(&file)).ok())
        .unwrap();
    assert!(!journal.contains("spring882"));
    assert!(journal.contains("ALL DONE") && journal.contains("«redacted-secret»"));
}

#[test]
fn terminal_model_errors_have_distinct_codes_and_no_provider_payload() {
    let malformed = "data: {broken-private-response}\n\n".to_owned();
    let unavailable = "data: {\"type\":\"error\",\"error\":{\"type\":\"authentication_error\",\"message\":\"private-response\"}}\n\n";
    for (replies, code) in [
        (vec![unavailable.to_owned()], "module_unavailable"),
        (vec![malformed; 4], "malformed_stream"),
        (vec![unsafe_read(), unsafe_read()], "local_policy_block"),
    ] {
        let root = tempfile::tempdir().unwrap();
        let attempts = replies.len();
        let server = Gateway::new(replies);
        let output = run_haiku(root.path(), &server);
        assert!(!output.status.success());
        let events = String::from_utf8(output.stdout).unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();
        for value in ["private-response", "spring882"] {
            assert!(!events.contains(value) && !stderr.contains(value));
        }
        assert_eq!(server.requests().len(), attempts, "{code}");
        let errors: Vec<_> = events
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter_map(|event| event.get("code").cloned())
            .collect();
        assert_eq!(errors, [code]);
    }
}
