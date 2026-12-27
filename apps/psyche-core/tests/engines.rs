// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
#[path = "engines/cradle_memory.rs"]
mod cradle_memory;
#[path = "engines/product.rs"]
mod product;
mod support;
#[path = "engines/talks.rs"]
mod talks;

use psyche_outlets::commit::Commit;
use psyche_record::Sessions;
use psyche_runtime::drive::seat::FileSeat;
use psyche_types::{Entry, Owner, Seen, SessionKey};
use serde_json::{Value, json};
use std::{
    path::Path,
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};
use support::Gateway;

fn response(item: Value) -> String {
    let event = json!({"type":"response.completed","response":{"output":[item]}});
    format!("data: {event}\n\n")
}

fn answer() -> String {
    response(json!({
        "type":"message","role":"assistant","content":[{"type":"output_text","text":"DONE"}]
    }))
}

fn run(root: &Path, gateway: &Gateway, session: &str) -> Command {
    let work = root.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let mut command = support::binary();
    command
        .current_dir(work)
        .env("PSYCHE_HOME", root)
        .env("PSYCHE_FORMAT", "openai-responses")
        .env("ICARUS_BASE_URL", gateway.base_url())
        .env("ICARUS_API_KEY", "local")
        .args(["run", "--model", "fixture", "--session", session]);
    command
}

fn finish(command: &mut Command, prompt: &str) {
    let output = command.arg(prompt).output().unwrap();
    assert!(
        output.status.success(),
        "{command:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("DONE"));
}

fn selection(root: &Path, session: &str, cli: &[&str], env: Option<&str>) -> Value {
    let gateway = Gateway::new(vec![answer()]);
    let mut command = run(root, &gateway, session);
    if let Some(value) = env {
        command.env("PSYCHE_ENGINES", value);
    }
    finish(command.args(cli), "Hello");
    let [request]: [Value; 1] = gateway.requests().try_into().unwrap();
    request
}

fn check(request: &Value, pieria: bool, moirai: bool) {
    assert_eq!(
        request["instructions"]
            .as_str()
            .unwrap()
            .contains("You are Moirai, a Psyche agent."),
        pieria
    );
    let tools = request["tools"].as_array().unwrap();
    for name in ["remember", "correct"] {
        assert_eq!(tools.iter().any(|tool| tool["name"] == name), moirai);
    }
}

#[tokio::test]
async fn cli_records_the_local_offset_on_every_item() {
    use psyche_outlets::Store;

    for (zone, minutes) in [("KST-9", 540), ("UTC0", 0)] {
        let dir = tempfile::tempdir().unwrap();
        let gateway = Gateway::new(vec![answer()]);
        let key = SessionKey {
            owner: Owner::new("psyche", "local", "core").unwrap(),
            name: "offset".into(),
        };
        let mut command = run(dir.path(), &gateway, &key.name);
        finish(command.env("TZ", zone).args(["--engines", "none"]), "Hello");

        let db = Sessions::at(dir.path().join("sessions"));
        let journal = db.resume(&key).unwrap().open(key).await.unwrap();
        let mut items = 0;
        for line in journal.lines {
            let line: Value = serde_json::from_str(&line.0).unwrap();
            if line.get("item").is_some() {
                items += 1;
                assert_eq!(line["utc_offset_min"], minutes, "{zone} item {items}");
            }
        }
        assert!(items > 0, "{zone} journal had no items");
    }
}

#[test]
fn cradle_is_idle_without_characters_for_every_engine_combination() {
    let dir = tempfile::tempdir().unwrap();
    for (i, (base, cradle, pieria, moirai)) in [
        ("none", "cradle", false, false),
        ("pieria", "pieria,cradle", true, false),
        ("moirai", "moirai,cradle", false, true),
        ("pieria,moirai", "pieria,moirai,cradle", true, true),
    ]
    .into_iter()
    .enumerate()
    {
        let get = |name: &str, engines| selection(dir.path(), name, &["--engines", engines], None);
        let plain = get(&format!("base-{i}"), base);
        let idle = get(&format!("idle-{i}"), cradle);
        check(&plain, pieria, moirai);
        for field in ["instructions", "tools", "input"] {
            assert_eq!(plain[field], idle[field], "{cradle}: {field}");
        }
    }
}

#[test]
fn invalid_active_world_stops_before_any_model_send() {
    let day = json!({
        "kind":"day","name":"watch","slots":[1],"close":2,
        "agent":{"agent_id":"a","character":"Gardener","place":"garden","free":true,"stance":""}
    });
    let mut missing = day.clone();
    missing.as_object_mut().unwrap().remove("name");
    let mut later = day.clone();
    later["slots"] = json!([3]);
    later["close"] = json!(4);
    for plan in [json!([missing]), json!([day, later])] {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("cradle.json"), plan.to_string()).unwrap();
        let gateway = Gateway::new(vec![answer()]);
        let output = run(dir.path(), &gateway, "plan")
            .args(["--engines", "cradle", "--wait-engines", "Hello"])
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert!(gateway.requests().is_empty());
        assert!(String::from_utf8_lossy(&output.stderr).contains("Cradle is unavailable"));
    }
}

#[path = "support/village.rs"]
mod village;
use village::village;

#[tokio::test]
async fn a_village_runs_beside_the_conversation_and_goes_on_after_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("cradle.json"), village().to_string()).unwrap();
    let owner = Owner::new("psyche", "local", "world").unwrap();
    let mut before = vec![];
    for session in ["first", "second"] {
        let gateway = Gateway::new(vec![answer()]);
        let output = run(dir.path(), &gateway, session)
            .args(["--engines", "cradle", "--wait-engines", "Hello"])
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "DONE");
        assert_eq!(
            String::from_utf8_lossy(&output.stderr).trim(),
            format!("Session {session} ready")
        );
        assert_eq!(gateway.requests().len(), 1);
        let seat = FileSeat::open(dir.path().join("sessions/engines.json")).unwrap();
        let rows = seat.read("world", &owner, 0, 10).await.unwrap();
        let kinds: Vec<_> = rows.iter().map(|r| r.proposal.kind.clone()).collect();
        assert_eq!(kinds, ["life_gap"]);
        let now: Vec<_> = rows.into_iter().map(|r| (r.seq, r.proposal)).collect();
        if session == "second" {
            assert_eq!(now, before);
        }
        before = now;
    }
}

#[test]
fn an_impossible_active_village_stops_the_session() {
    let dir = tempfile::tempdir().unwrap();
    let mut nowhere = village();
    nowhere["cast"][0]["home"] = json!("nowhere");
    std::fs::write(dir.path().join("cradle.json"), nowhere.to_string()).unwrap();
    let gateway = Gateway::new(vec![answer()]);
    let output = run(dir.path(), &gateway, "village")
        .args(["--engines", "cradle", "--wait-engines", "Hello"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(gateway.requests().is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("Cradle is unavailable"));
}

#[test]
fn cli_overrides_environment_which_overrides_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    check(&selection(root, "default", &[], None), true, true);
    check(&selection(root, "env", &[], Some("pieria")), true, false);
    let cli = selection(root, "cli", &["--engines", "moirai"], Some("pieria"));
    check(&cli, false, true);
    let none = selection(root, "off", &["--engines", "none"], Some("moirai"));
    check(&none, false, false);
}

#[test]
fn unknown_engine_is_rejected_before_contacting_the_gateway() {
    let dir = tempfile::tempdir().unwrap();
    let gateway = Gateway::new(vec![answer()]);
    let output = run(dir.path(), &gateway, "invalid")
        .args(["--engines", "unknown", "Hello"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("--engines"));
    assert!(gateway.requests().is_empty());
}

fn save(root: &Path, tool: &str, prompt: &str, args: Value) {
    let call = response(json!({
        "type":"function_call","call_id":"save","name":tool,"arguments":args.to_string()
    }));
    let gateway = Gateway::new(vec![call, answer()]);
    finish(
        run(root, &gateway, tool).args(["--allow", "remember,correct"]),
        prompt,
    );
    let [_, follow_up]: [Value; 2] = gateway.requests().try_into().unwrap();
    assert!(follow_up["input"].as_array().unwrap().iter().any(|item| {
        item["type"] == "function_call_output"
            && item["call_id"] == "save"
            && item["output"] == "saved"
    }));
}

fn recall(root: &Path, session: &str, expected: &str) -> Value {
    let gateway = Gateway::new(vec![answer()]);
    finish(&mut run(root, &gateway, session), "Where is the orchard?");
    let db = Sessions::at(root.join("sessions"));
    let key = SessionKey {
        owner: Owner::new("psyche", "local", "core").unwrap(),
        name: session.into(),
    };
    let entries = db.entries(&key).unwrap();
    let mut notes = entries.items.iter().filter_map(|item| match &item.event {
        Entry::Note(name, note) if name.starts_with("moirai.") => Some(note),
        _ => None,
    });
    let note = notes.next().expect("missing recall");
    assert!(notes.next().is_none());
    assert_eq!(note.seen, Seen::ModelOnly);
    let [request]: [Value; 1] = gateway.requests().try_into().unwrap();
    assert!(request["input"].as_array().unwrap().iter().any(|item| {
        item["content"]
            .as_array()
            .is_some_and(|blocks| blocks.iter().any(|block| block["text"] == note.text))
    }));
    let history = db.history(&key).unwrap();
    assert!(
        history
            .iter()
            .any(|item| matches!(item.event, Entry::Words(_)))
    );
    assert!(
        !history
            .iter()
            .any(|item| matches!(item.event, Entry::Note(..)))
    );

    let body: Value = serde_json::from_str(&note.text).unwrap();
    assert_eq!(body["facts"].as_array().unwrap().len(), 1);
    let fact = &body["facts"][0];
    assert_eq!(fact["quote"], expected);
    assert_eq!(fact["text"], expected);
    json!({
        "record":body["ids"][0][0], "message":fact["message"],
        "start":fact["start"], "end":fact["end"]
    })
}

#[test]
fn correcting_a_recalled_location_replaces_the_private_fact_across_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let first = "The orchard is in Bristol";
    let next = "The orchard is in York";
    save(
        root,
        "remember",
        &format!("Remember: {first}."),
        json!({"quote":first}),
    );
    let old = recall(root, "before", first);
    save(
        root,
        "correct",
        &format!("Correction: {next}."),
        json!({"old":old,"quote":next}),
    );
    recall(root, "after", next);
}

/// What Moirai added to a session, and the last request it sent.
fn moirai_notes(root: &Path, session: &str, prompt: &str) -> (Vec<(String, String)>, String) {
    let gateway = Gateway::new(vec![answer()]);
    finish(
        run(root, &gateway, session).args(["--engines", "moirai"]),
        prompt,
    );
    let key = SessionKey {
        owner: Owner::new("psyche", "local", "core").unwrap(),
        name: session.into(),
    };
    let entries = Sessions::at(root.join("sessions")).entries(&key).unwrap();
    let notes = entries
        .items
        .into_iter()
        .filter_map(|item| match item.event {
            Entry::Note(name, note) if name.starts_with("moirai.") => Some((name, note.text)),
            _ => None,
        });
    (notes.collect(), gateway.requests()[0]["input"].to_string())
}

/// Record each fact as its own memory, each from its own source.
async fn seed(path: &Path, facts: &[(&str, &str, bool)]) {
    use psyche_outlets::{
        At, Json,
        commit::{Claimed, Committed, Proposal, Step, StepKey},
        outlets::SourceRef,
    };
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let seat = FileSeat::open(path).unwrap();
    seat.start("moirai").await.unwrap();
    for (line, words, standing) in facts {
        let source = SourceRef {
            id: line.to_string(),
            revision: 1,
        };
        let step = Step {
            engine: "moirai".into(),
            owner: Owner::new("psyche", "local", "core").unwrap(),
            key: StepKey(format!("seed/{line}")),
            basis: vec![source.clone()],
            seen: None,
        };
        let Claimed::Yours(claim) = seat.claim(step, At(1), 100, 3).await.unwrap() else {
            panic!("missing step");
        };
        let fact = json!({"date":"2026-12-27","message":line,"text":words,"quote":words,
            "standing":standing,"start":0,"end":words.len()});
        let memory = Proposal {
            kind: "memory".into(),
            at: At(1),
            body: Json(json!({"facts":[fact]}).to_string()),
            made_from: vec![source],
        };
        assert!(matches!(
            seat.commit(claim, vec![memory]).await.unwrap(),
            Committed::Written(_)
        ));
    }
}

#[tokio::test]
async fn standing_memory_opens_a_new_session_once_until_withdrawn() {
    let words = "Lengths go in centimetres";
    for standing in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let path = root.join("sessions/engines.json");
        seed(&path, &[("line", words, standing)]).await;
        // No word of the first message matches the memory. The second does.
        let (opened, sent) = moirai_notes(root, "later", "Hello");
        assert_eq!(opened.len(), usize::from(standing));
        assert_eq!(sent.contains(words), standing);
        let (reopened, sent) = moirai_notes(root, "later", "Which centimetres?");
        assert_eq!(reopened.len(), 1, "standing: {standing}");
        assert_eq!(sent.matches(words).count(), 2, "text and quote, once each");
        if standing {
            assert_eq!(opened, reopened);
            assert_eq!(opened[0].0, "moirai.opening");
        }
        FileSeat::open(&path).unwrap().withdraw("line").unwrap();
        for (session, prompt) in [("later", "Go on"), ("fresh", "Hello")] {
            assert!(!moirai_notes(root, session, prompt).1.contains(words));
        }
    }
}

#[tokio::test]
async fn a_memory_that_shared_a_withdrawn_note_can_be_recalled_again() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let path = root.join("sessions/engines.json");
    let (kept, dropped) = ("Lengths go in centimetres", "Replies stay formal");
    seed(&path, &[("kept", kept, true), ("dropped", dropped, true)]).await;
    let (opened, sent) = moirai_notes(root, "later", "Hello");
    assert_eq!(opened.len(), 1);
    assert!(sent.contains(kept) && sent.contains(dropped));
    FileSeat::open(&path).unwrap().withdraw("dropped").unwrap();
    let (_, sent) = moirai_notes(root, "later", "Which centimetres?");
    assert!(sent.contains(kept), "{sent}");
    assert!(!sent.contains(dropped));
}

#[tokio::test]
async fn discarded_preview_stays_out_of_the_journal_memory_and_resumed_request() {
    use psyche_behavior::advice::Change;
    use psyche_core::initiative::{Contacts, Limits};
    use psyche_outlets::{At, outlets::SourceRef};
    use psyche_runtime::host::preview::ReadGrant;
    use std::fs::{self, File};

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let path = root.join("sessions/engines.json");
    let key = SessionKey {
        owner: Owner::new("psyche", "local", "core").unwrap(),
        name: "preview".into(),
    };
    let known = "The agenda belongs in the blue folder.";
    seed(&path, &[("folder", known, true)]).await;
    let gateway = Gateway::new(vec![answer(), answer()]);
    finish(&mut run(root, &gateway, &key.name), "Open the agenda.");
    let db = Sessions::at(root.join("sessions"));
    let history = db.entries(&key).unwrap().items;
    let memory = fs::read(&path).unwrap();
    let original = root.join("work/agenda");
    fs::write(&original, "Meet on Friday").unwrap();
    let marker = "private-draft-712";
    {
        let mut contacts = Contacts::new(Limits {
            cap: 1,
            window_ms: 100.try_into().unwrap(),
            first_gap_ms: 5.try_into().unwrap(),
        });
        let ticket = contacts.queue(&key.owner).unwrap();
        let grant = ReadGrant {
            owner: &key.owner,
            file: &File::open(&original).unwrap(),
            source: SourceRef {
                id: "agenda".into(),
                revision: 1,
            },
            byte_budget: 128,
        };
        let change = Change {
            before: "Friday",
            after: marker,
        };
        assert!(
            contacts.propose(ticket, At(1), Some(grant), change, |_, view| {
                assert_eq!(view.draft, "Meet on private-draft-712");
            })
        );
    }
    assert_eq!(fs::read_to_string(original).unwrap(), "Meet on Friday");
    assert_eq!(gateway.requests().len(), 1);
    assert_eq!(db.entries(&key).unwrap().items, history);
    assert_eq!(fs::read(&path).unwrap(), memory);

    finish(&mut run(root, &gateway, &key.name), "Continue.");
    let requests = gateway.requests();
    assert_eq!(requests.len(), 2);
    let resumed = requests[1]["input"].to_string();
    assert!(resumed.contains("Open the agenda.") && resumed.contains(known));
    assert!(!resumed.contains(marker));
    assert!(!format!("{:?}", db.entries(&key).unwrap().items).contains(marker));
    let seat = FileSeat::open(path).unwrap();
    let rows = seat.read("moirai", &key.owner, 0, 100).await.unwrap();
    assert!(!rows.is_empty());
    assert!(rows.iter().all(|r| !r.proposal.body.0.contains(marker)));
}

fn judge_gateway(action: usize) -> Gateway {
    Gateway::routed(16, move |bytes| {
        let request: Value = serde_json::from_slice(bytes).unwrap();
        let questions = request["questions"].as_array().unwrap();
        let results = questions.iter().rev().map(|q| {
            let primitive = &q["primitive"];
            let answer = if primitive == "noul" {
                json!({"noul":{"yes":0.95}})
            } else if primitive.get("score").is_some() {
                json!({"score":{"probabilities":[0.05,0.95]}})
            } else {
                let mut p = vec![0.; primitive["choice"]["options"].as_array().unwrap().len()];
                p[action] = 1.;
                json!({"choice":{"probabilities":p}})
            };
            json!({"id":q["id"], "answer":answer, "usage":{"input":2,"output":1,"cost_micros":7}})
        }).collect::<Vec<_>>();
        let n = results.len();
        Some(json!({"model":"Clef","results":results,"usage":{"input":2*n,"output":n,"cost_micros":7*n}}).to_string())
    })
}

#[test]
fn configured_judgment_is_private_and_cannot_change_writer_authority() {
    let mut baseline = None;
    for action in [0, 4] {
        let dir = tempfile::tempdir().unwrap();
        let writer = Gateway::new(vec![answer()]);
        let judge = judge_gateway(action);
        let mut command = run(dir.path(), &writer, "advice");
        finish(
            command
                .args(["--engines", "pieria", "--skill", "tdd"])
                .env("PSYCHE_JUDGMENT_URL", judge.base_url())
                .env("PSYCHE_JUDGMENT_MODEL", "Clef")
                .env("PSYCHE_JUDGMENT_BATCH_CAP", "4"),
            "Review the shipping report",
        );
        let calls = judge.requests();
        assert!(calls.len() >= 3, "{calls:?}");
        assert!(
            calls
                .iter()
                .all(|r| r["model"] == "Clef" && r["questions"].as_array().unwrap().len() <= 4)
        );
        assert_eq!(
            calls.last().unwrap()["questions"][0]["primitive"]["choice"]["options"]
                .as_array()
                .unwrap()
                .len(),
            5
        );
        let [sent]: [Value; 1] = writer.requests().try_into().unwrap();
        let key = SessionKey {
            owner: Owner::new("psyche", "local", "core").unwrap(),
            name: "advice".into(),
        };
        let entries = Sessions::at(dir.path().join("sessions"))
            .entries(&key)
            .unwrap();
        let mut receipts = vec![];
        let mut completion = None;
        for item in entries.items {
            match item.event {
                Entry::Used(r) => {
                    receipts.push((r.model, r.request, r.attempt, r.plain, r.output, r.account))
                }
                Entry::Ended { why, answer } => completion = Some((why, answer)),
                Entry::Note(name, _) => assert_ne!(name, "judgment"),
                _ => {}
            }
        }
        assert_eq!(receipts.len(), 1);
        assert_eq!(receipts[0].0, "fixture");
        let observed = (
            sent["model"].clone(),
            // Only the temporary working directory may differ between runs.
            sent["instructions"]
                .as_str()
                .unwrap()
                .replace(dir.path().to_str().unwrap(), "ROOT"),
            sent["tools"].clone(),
            sent["input"].clone(),
            receipts,
            completion,
        );
        if let Some(expected) = &baseline {
            assert_eq!(expected, &observed);
        }
        baseline = Some(observed);
    }
}

#[test]
fn a_persistent_judgment_outage_stops_the_run_before_the_writer() {
    let dir = tempfile::tempdir().unwrap();
    let writer = Gateway::new(vec![answer()]);
    let judge = Gateway::routed(16, |_| Some("unavailable".into()));
    let mut command = run(dir.path(), &writer, "outage");
    let output = command
        .args(["--engines", "pieria"])
        .env("PSYCHE_JUDGMENT_URL", judge.base_url())
        .env("PSYCHE_JUDGMENT_MODEL", "Clef")
        .env("PSYCHE_JUDGMENT_BATCH_CAP", "1")
        .arg("Review the shipping report")
        .output()
        .unwrap();
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{error}");
    assert!(error.contains("gateway"), "{error}");
    assert_eq!(judge.requests().len(), 3);
    assert!(writer.requests().is_empty());
}
