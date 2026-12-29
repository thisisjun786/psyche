// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Only the two installed executables, a fresh home and a loopback model.
use super::{rpc::Rpc, support, village::village};
use psyche_mock_gateway::{MockGateway, Reply};
use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    process::Command,
    time::{Duration, Instant},
};

fn response(item: Value) -> Reply {
    let event = json!({"type":"response.completed","response":{
        "output":[item],"usage":{"input_tokens":31,"output_tokens":7}
    }});
    Reply::Raw(format!("data: {event}\n\n"))
}

fn answer(text: &str) -> Reply {
    response(json!({"type":"message","role":"assistant",
        "content":[{"type":"output_text","text":text}]}))
}

fn proposal(tool: &str, args: Value) -> Reply {
    response(
        json!({"type":"function_call","call_id":tool,"name":tool,"arguments":args.to_string()}),
    )
}

fn approve(rpc: &mut Rpc, run: &Value, tool: &str, args: &Value) {
    let q = rpc.until("permission");
    assert_eq!(&q["run"], run);
    assert_eq!(q["tool"], tool);
    assert_eq!(
        serde_json::from_str::<Value>(q["arguments"].as_str().unwrap()).unwrap(),
        *args
    );
    rpc.send(json!({"type":"decision","id":2,"run":run,"act":q["act"],
        "revision":q["revision"],"permission":q["permission"],"allow":true}));
    assert_eq!(rpc.until("decision")["taken"], true);
    assert_eq!(rpc.until("tool_ended")["outcome"], "done");
}

fn close(mut rpc: Rpc) {
    rpc.send(json!({"type":"close","id":3}));
    assert_eq!(rpc.until("closed")["id"], 3);
    rpc.finish(0);
}

#[test]
fn standalone_approval_memory_and_usage_survive_a_restart() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let work = root.join("work");
    fs::create_dir(&work).unwrap();
    let bin = root.join("bin");
    fs::create_dir(&bin).unwrap();
    let built = support::binary();
    for name in ["psyche", "psyche-worker"] {
        let source = Path::new(built.get_program()).with_file_name(name);
        let target = bin.join(name);
        fs::hard_link(&source, &target)
            .or_else(|_| fs::copy(source, target).map(drop))
            .unwrap();
    }
    let local = || {
        let mut cmd = Command::new(bin.join("psyche"));
        cmd.env_clear()
            .current_dir(&work)
            .env("HOME", root)
            .env("PSYCHE_PRESET", "companion");
        cmd
    };
    let missing = local().args(["run", "Hello"]).output().unwrap();
    assert_eq!(missing.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&missing.stderr).contains("ICARUS_BASE_URL"));
    assert!(!root.join(".psyche").exists());

    let fact = "The orchard is in Bristol";
    let memory = json!({"quote":fact});
    let write = json!({"path":"visit.txt","content":"Visit on Sunday."});
    let gateway = MockGateway::start_with_background(
        vec![
            proposal("remember", memory.clone()),
            answer("Remembered."),
            proposal("write", write.clone()),
            answer("Visit scheduled."),
            answer("Bristol."),
        ],
        |r| {
            // Private extraction jobs must not consume a conversation reply.
            (r.body["text"]["format"]["type"] == "json_schema")
                .then(|| Reply::Status(400, r#"{"error":{"type":"invalid_request_error"}}"#.into()))
        },
    );
    let live = || {
        let mut cmd = local();
        cmd.env("ICARUS_BASE_URL", gateway.base_url())
            .env("ICARUS_API_KEY", "fixture-only");
        cmd
    };
    let mut first = Rpc::spawn(live().env("PSYCHE_FORMAT", "openai-responses").args([
        "rpc",
        "--session",
        "trip",
        "--model",
        "fixture",
        "--skill",
        "aim",
    ]));
    assert_eq!(first.until("ready")["resumed"], false);
    let run = first.prompt(&format!("Remember: {fact}."));
    approve(&mut first, &run, "remember", &memory);
    assert_eq!(first.until("done")["answer"], "Remembered.");
    close(first);

    let mut resumed = Rpc::spawn(live().args(["rpc", "--session", "trip"]));
    assert_eq!(resumed.until("ready")["resumed"], true);
    let run = resumed.prompt("Write the visit note.");
    let pending = resumed.until("permission");
    assert_eq!(pending["tool"], "write");
    let note = work.join("visit.txt");
    assert!(!note.exists());
    // Kill the client while the job is waiting for consent.
    drop(resumed);
    let mut resumed = Rpc::spawn(live().args(["rpc", "--session", "trip"]));
    assert_eq!(resumed.until("ready")["resumed"], true);
    assert_eq!(resumed.until("status")["run"], run);
    assert!(!note.exists());
    approve(&mut resumed, &run, "write", &write);
    assert_eq!(resumed.until("done")["answer"], "Visit scheduled.");
    close(resumed);
    assert_eq!(fs::read_to_string(note).unwrap(), "Visit on Sunday.");

    // A separate session cannot answer from the previous transcript.
    let home = root.join(".psyche");
    fs::write(home.join("cradle.json"), village().to_string()).unwrap();
    let mut recall = Rpc::spawn(
        live()
            .env("PSYCHE_FORMAT", "openai-responses")
            .env("PSYCHE_ENGINES", "pieria,moirai,cradle")
            .args(["rpc", "--session", "next", "--model", "fixture"]),
    );
    assert_eq!(recall.until("ready")["resumed"], false);
    recall.prompt("Where is the orchard?");
    assert_eq!(recall.until("done")["answer"], "Bristol.");
    // Wait for Cradle's missed day, independent of any pending Moirai lease.
    let seat = home.join("sessions/engines.json");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !fs::read_to_string(&seat).unwrap().contains("life_gap") {
        assert!(
            Instant::now() < deadline,
            "Cradle did not record the missed day"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    close(recall);
    let requests = gateway.requests();
    assert_eq!(requests.len(), 5);
    for request in &requests {
        assert_eq!(request.path, "/v1/responses");
        assert_eq!(request.body["model"], "fixture");
    }
    let opening = requests[0].body["instructions"].as_str().unwrap();
    for part in [
        "You are Moirai, a Psyche agent.",
        "Courtyard (Cradle)",
        "Archive (Moirai)",
        "Workshop (Larnax)",
        "Records Room (Mnemosyne)",
        "runway (Icarus)",
        "Studio (Pieria)",
        "Switchboard (RIYA)",
    ] {
        assert!(opening.contains(part), "missing {part}");
    }
    for part in [
        "Larnax skill aim (Official,",
        "Read the data and propose the intent",
    ] {
        assert!(!opening.contains(part));
        assert!(requests[0].body["input"].to_string().contains(part));
        assert!(requests[2].body["input"].to_string().contains(part));
    }
    assert_eq!(requests[2].body["instructions"], opening);
    assert!(
        requests[2].body["input"]
            .to_string()
            .contains("Remembered.")
    );
    let fresh = &requests[4].body;
    assert!(
        !fresh["instructions"]
            .as_str()
            .unwrap()
            .contains("Larnax skill aim")
    );
    assert!(fresh["input"].to_string().contains(fact));
    // The recalled fact may bring the turns around it as evidence. The other
    // conversation itself is never replayed.
    let replayed = |item: &Value| item["role"] == "assistant" || item["type"] == "function_call";
    assert!(!fresh["input"].as_array().unwrap().iter().any(replayed));
    assert!(
        requests[2].body["input"]
            .as_array()
            .unwrap()
            .iter()
            .any(replayed)
    );

    let cache = local().args(["cache", "trip", "--jsonl"]).output().unwrap();
    assert!(cache.status.success());
    let receipts: Vec<Value> = String::from_utf8(cache.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(receipts.len(), 4);
    for receipt in receipts {
        assert_eq!(receipt["model"], "fixture");
        assert_eq!(receipt["output"], 7);
        assert_eq!(receipt["rejected"], false);
    }

    fs::write(&seat, "damaged").unwrap();
    let refused = live()
        .args(["run", "--session", "trip", "Continue."])
        .output()
        .unwrap();
    assert_eq!(refused.status.code(), Some(4));
    assert!(String::from_utf8_lossy(&refused.stderr).contains("engine storage"));
    assert_eq!(fs::read_to_string(seat).unwrap(), "damaged");
    assert_eq!(gateway.requests().len(), 5);
}
