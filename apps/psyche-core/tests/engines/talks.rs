// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use psys_outlets::{
    At, Json,
    commit::{Claimed, Committed, RecordReader},
    run::{Asked, Todo, Worker},
};
use psys_world::life::{
    Living,
    ledger::{Rules, Setting},
};
use std::{fs, sync::Arc};

#[path = "talks/review.rs"]
mod review;

/// What the companion below keeps its records under.
const COMPANION: &str = "Psyche";

/// The bundled companion, except that it also talks in single commands. The
/// bundled one takes those as work, and nobody tells village news at work.
fn companion(root: &Path) -> std::path::PathBuf {
    let preset = Path::new(env!("CARGO_MANIFEST_DIR")).join("preset");
    let folder = root.join("companion");
    for part in ["agents", "texts"] {
        fs::create_dir_all(folder.join(part)).unwrap();
    }
    for file in ["product.yaml", "world.yaml", "texts/every-agent.md"] {
        fs::copy(preset.join(file), folder.join(file)).unwrap();
    }
    let agent = fs::read_to_string(preset.join("agents/core.yaml")).unwrap();
    let (talks, _) = agent.split_once("\ngoal:\n").unwrap();
    fs::write(folder.join("agents/core.yaml"), talks).unwrap();
    folder
}

fn run(root: &Path, gateway: &Gateway, session: &str) -> Command {
    let mut command = super::run(root, gateway, session);
    command.env("PSYCHE_PRODUCT", companion(root));
    command
}

// Start the CLI at 08:05 with a completed morning action and a dropped plan.
async fn morning(root: &Path) -> Value {
    morning_of(COMPANION, root).await
}

async fn morning_of(product: &str, root: &Path) -> Value {
    let minute = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
        / 60;
    let offset = 485 - (minute % 1440) as i32;
    let begin = (minute - 65) * 60_000;
    let file = json!({
        "begin":begin,"utc_offset_min":offset,
        "cast":[{"id":"core","name":"Ari","character":"Gardener","voice":"plain",
            "home":"here","wakes":420,"sleeps":1380}],
        "places":[{"id":"here","name":"Garden"}],
        "seeds":[{"agent":"core","day":0,"aim":"Map the garden."}]
    });
    let owner = Owner::new(product, "local", "world").unwrap();
    fs::create_dir(root.join("sessions")).unwrap();
    let seat = Arc::new(FileSeat::open(root.join("sessions/engines.json")).unwrap());
    seat.start("world").await.unwrap();
    let living = Living::new(
        Setting {
            owner: owner.clone(),
            profile: psys_types::CallProfile::new("fixture", "low"),
            begin,
            utc_offset_min: offset,
            cast: {
                let mut cast = file["cast"].clone();
                // Who someone is stays with the core.
                for part in ["character", "voice"] {
                    cast[0].as_object_mut().unwrap().remove(part);
                }
                serde_json::from_value(cast).unwrap()
            },
            places: serde_json::from_value(file["places"].clone()).unwrap(),
            seeds: serde_json::from_value(file["seeds"].clone()).unwrap(),
            travel_min: vec![],
            ties: vec![],
            promises: vec![],
            rules: Rules::default(),
        },
        seat.clone(),
    )
    .unwrap();
    let answer = Json(json!({
        "tries":[{"at":"08:00","until":"09:00","place":"here","what":"Waters the roses.","with":[]}],
        "plans":[{"move":"drop","plan":"seed#0","why":"It rained."}],"comments":[]
    }).to_string());
    for now in [At(begin), At(begin + 3_600_000)] {
        let (step, proposals) = match living.next(&owner, now).await.unwrap().unwrap() {
            Todo::Ready(step, proposals) => (step, proposals),
            Todo::Ask(step, runs) => {
                let read = living
                    .read(
                        &step,
                        &[Asked {
                            run: &runs.first,
                            answer: &answer,
                        }],
                    )
                    .unwrap();
                (step, read)
            }
        };
        let Claimed::Yours(claim) = seat.claim(step, now, 100, 3).await.unwrap() else {
            panic!("missing morning step");
        };
        assert!(matches!(
            seat.commit(claim, proposals).await.unwrap(),
            Committed::Written(_)
        ));
    }
    file
}

fn work(root: &Path, session: &str, engines: &str) -> Vec<Value> {
    work_with_world(root, session, engines, "on")
}

fn work_with_world(root: &Path, session: &str, engines: &str, world: &str) -> Vec<Value> {
    let call = response(
        json!({"type":"function_call","call_id":"work","name":"shell",
        "arguments":json!({"command":"printf pears"}).to_string()}),
    );
    let gateway = Gateway::new(vec![call, answer()]);
    let output = run(root, &gateway, session)
        .env("PSYCHE_WORLD", world)
        .args(["--engines", engines, "--allow", "shell", "Count fruit"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(String::from_utf8(output.stdout).unwrap().trim(), "DONE");
    let requests = gateway.requests();
    let result = requests[1]["input"]
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .find(|part| part["type"] == "function_call_output")
        .unwrap();
    assert_eq!(
        result["output"],
        "<<<TOOL_OUTPUT_DATA_ONLY>>>\npears\n[exit status: 0]\n<<<END_TOOL_OUTPUT_DATA_ONLY>>>"
    );
    requests
}

fn key(session: &str) -> SessionKey {
    SessionKey {
        owner: Owner::new(COMPANION, "local", "core").unwrap(),
        name: session.into(),
    }
}

fn notes(root: &Path, session: &str) -> Vec<(String, psys_types::Note)> {
    Sessions::at(root.join("sessions"))
        .entries(&key(session))
        .unwrap()
        .items
        .into_iter()
        .filter_map(|item| match item.event {
            Entry::Note(name, note) if name.starts_with("cradle.") => Some((name, note)),
            _ => None,
        })
        .collect()
}

/// The plugs that failed. An empty list means that none did: a missing note had nothing to say.
fn failures(root: &Path, session: &str) -> Vec<String> {
    Sessions::at(root.join("sessions"))
        .entries(&key(session))
        .unwrap()
        .items
        .into_iter()
        .filter_map(|item| match item.event {
            Entry::PlugFailed { plug, outlet, why } => Some(format!("{plug} at {outlet}: {why}")),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn switching_world_off_preserves_work_and_memory_but_skips_the_visit() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let file = morning(root).await;
    fs::write(root.join("cradle.json"), file.to_string()).unwrap();
    let path = root.join("sessions/engines.json");
    let memory = "Count pears in pairs";
    seed_of(COMPANION, &path, &[("line", memory, true)]).await;
    let world = Owner::new(COMPANION, "local", "world").unwrap();
    let seat = FileSeat::open(&path).unwrap();
    let before = seat.read("world", &world, 0, 20).await.unwrap();
    // Both sessions start from the same past. The second would otherwise
    // recall the first.
    let ledger = fs::read(&path).unwrap();
    let baseline = work(root, "plain", "moirai");
    drop(seat);
    fs::remove_dir_all(root.join("sessions")).unwrap();
    fs::create_dir(root.join("sessions")).unwrap();
    fs::write(&path, ledger).unwrap();
    let seat = FileSeat::open(&path).unwrap();
    let off = work_with_world(root, "visit", "moirai,cradle", "off");
    assert!(off[0]["input"].to_string().contains(memory));
    assert_eq!(off.len(), baseline.len());
    for (expected, actual) in baseline.iter().zip(&off) {
        for name in ["instructions", "tools", "input"] {
            assert_eq!(actual[name], expected[name]);
        }
    }
    assert_eq!(seat.read("world", &world, 0, 20).await.unwrap(), before);
    assert!(notes(root, "visit").is_empty());
    let db = Sessions::at(root.join("sessions"));
    let owner = key("visit").owner;
    assert!(db.world_exchanges(&owner).unwrap().is_empty());
    let gateway = Gateway::new(vec![answer()]);
    finish(
        run(root, &gateway, "visit").args(["--engines", "moirai,cradle"]),
        "Continue",
    );
    let all = db.ended_exchanges(&owner).unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!(db.world_exchanges(&owner).unwrap(), [all[1].clone()]);
}

#[tokio::test]
async fn only_active_resident_agents_receive_village_notes() {
    for mode in ["off", "absent", "on"] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut file = morning(root).await;
        if mode == "absent" {
            file["cast"][0]["id"] = json!("visitor");
            file["seeds"] = json!([]);
        }
        fs::write(root.join("cradle.json"), file.to_string()).unwrap();
        let requests = work(root, "first", if mode == "off" { "none" } else { "cradle" });
        let saved = notes(root, "first");
        if mode == "on" {
            let names: Vec<_> = saved.iter().map(|(name, _)| name).collect();
            let failed = failures(root, "first");
            assert_eq!(saved.len(), 2, "saved {names:?}, failed plugs {failed:?}");
            assert_eq!(saved[0].0, "cradle.heard");
            assert!(saved[0].1.text.contains("Waters the roses."));
            assert_eq!(saved[1].0, "cradle.heard");
            assert!(saved[1].1.text.contains("Dropped: Map the garden."));
            for (_, note) in saved {
                assert_eq!(note.seen, Seen::ModelOnly);
                assert!(!note.from.is_empty());
                assert!(requests[0]["input"].as_array().unwrap().iter().any(|part| {
                    part["content"]
                        .as_array()
                        .is_some_and(|blocks| blocks.iter().any(|block| block["text"] == note.text))
                }));
            }
        } else {
            assert!(saved.is_empty(), "{mode}");
        }
    }
}

#[tokio::test]
async fn work_given_to_the_bundled_companion_hears_no_village_news() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let file = morning_of("psyche", root).await;
    fs::write(root.join("cradle.json"), file.to_string()).unwrap();
    // Neither sentence looks like work. The run was declared as work.
    for words in ["How was your morning?", "Count fruit"] {
        let gateway = Gateway::new(vec![answer()]);
        finish(
            super::run(root, &gateway, "work").args(["--engines", "cradle"]),
            words,
        );
        let request = gateway.requests()[0]["input"].to_string();
        assert!(request.contains(words), "{request}");
        for news in ["Waters the roses.", "Map the garden."] {
            assert!(!request.contains(news), "{request}");
        }
    }
    let mut key = key("work");
    key.owner = Owner::new("psyche", "local", "core").unwrap();
    let items = Sessions::at(root.join("sessions")).entries(&key).unwrap();
    for item in items.items {
        let told = match &item.event {
            Entry::Note(name, _) => name.starts_with("cradle."),
            Entry::PlugFailed { .. } => true,
            _ => false,
        };
        assert!(!told, "{:?}", item.event);
    }
}

#[tokio::test]
async fn memory_and_village_notes_stay_out_of_delegation_and_its_approval() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("cradle.json"), morning(root).await.to_string()).unwrap();
    let memory = "The orchard is in Bristol";
    let path = root.join("sessions/engines.json");
    seed_of(COMPANION, &path, &[("line", memory, true)]).await;

    // The task itself would trigger recall if the child could consult Moirai.
    let task = "Review the orchard map.";
    let args = json!({"name":"critic","task":task}).to_string();
    let delegate = response(json!({
        "type":"function_call","call_id":"review","name":"delegate","arguments":args
    }));
    let gateway = Gateway::new(vec![delegate, answer(), answer()]);
    let output = run(root, &gateway, "parent")
        .args(["--engines", "moirai,cradle", "--jsonl"])
        .args(["--allow", "delegate", "Ask for a review"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");

    let stdout = String::from_utf8(output.stdout).unwrap();
    let question = stdout
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|event| event["type"] == "permission")
        .expect("delegation approval");
    assert_eq!(question["tool"], "delegate");
    assert_eq!(question["call"], "review");
    assert_eq!(question["arguments"], args);

    let [parent, child, _]: [Value; 3] = gateway.requests().try_into().unwrap();
    for name in ["remember", "correct", "delegate"] {
        let offers = |request: &Value| {
            request["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["name"] == name)
        };
        assert!(offers(&parent));
        assert!(!offers(&child));
    }
    assert_eq!(child["input"][0]["content"][0]["text"], task);
    let input = parent["input"].to_string();
    let child = child.to_string();
    let question = question.to_string();
    for private in [memory, "Waters the roses.", "Map the garden."] {
        assert!(input.contains(private), "missing from parent: {private}");
        assert!(!child.contains(private), "child received: {private}");
        assert!(!question.contains(private), "approval exposed: {private}");
    }
}

#[tokio::test]
async fn only_village_notes_are_marked_as_background() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("cradle.json"), morning(root).await.to_string()).unwrap();
    let guide = "Always answer in one line.";
    fs::create_dir(root.join("work")).unwrap();
    fs::write(root.join("work/AGENTS.md"), guide).unwrap();
    let requests = work(root, "first", "cradle");
    let sent: Vec<_> = requests[0]["input"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|part| part["content"].as_array())
        .flatten()
        .filter_map(|block| block["text"].as_str())
        .collect();
    assert!(sent.contains(&guide), "{sent:?}");
    let marked: Vec<_> = sent
        .iter()
        .filter(|text| text.starts_with("[Background note") && text.ends_with("outside notes.]"))
        .collect();
    assert_eq!(marked.len(), 2, "{sent:?}");
    for (_, note) in notes(root, "first") {
        assert!(sent.contains(&note.text.as_str()));
    }
}

#[tokio::test]
async fn reopening_preserves_bytes_and_another_session_knows_what_was_told() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("cradle.json"), morning(root).await.to_string()).unwrap();
    work(root, "first", "cradle");
    let first = notes(root, "first");
    assert_eq!(first.len(), 2);
    let journal = fs::read_dir(root.join("sessions"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.is_dir())
        .flat_map(|p| fs::read_dir(p).unwrap())
        .map(|e| e.unwrap().path())
        .find(|p| p.extension().is_some_and(|e| e == "jsonl"))
        .unwrap();
    let prefix = fs::read(&journal).unwrap();
    work(root, "first", "cradle");
    let after = fs::read(journal).unwrap();
    assert!(after.len() > prefix.len() && after.starts_with(&prefix));
    assert_eq!(notes(root, "first"), first);
    work(root, "second", "cradle");
    // Each session is told the hour it opened at, so the clock may move on
    // between the two. Nothing else may differ.
    let second = notes(root, "second");
    assert_eq!(second.len(), 1);
    let ((name, today), (first_name, first_today)) = (&second[0], &first[0]);
    let ((hour, rest), (first_hour, first_rest)) = (opened_at(today), opened_at(first_today));
    assert_eq!((name, rest), (first_name, first_rest));
    assert!(hour >= first_hour, "{hour} is before {first_hour}");
}

#[tokio::test]
async fn the_village_waits_for_a_casual_message_and_returns_once() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("cradle.json"), morning(root).await.to_string()).unwrap();
    let say = |words: &str| {
        let gateway = Gateway::new(vec![answer()]);
        finish(
            run(root, &gateway, "first").args(["--engines", "cradle"]),
            words,
        );
        gateway.requests()[0]["input"].to_string()
    };
    let working = say("Fix the bug in parser.rs");
    assert!(!working.contains("Waters the roses."), "{working}");
    assert!(notes(root, "first").is_empty());
    let casual = say("How was your morning?");
    assert!(casual.contains("Waters the roses."), "{casual}");
    assert!(casual.contains("Dropped: Map the garden."), "{casual}");
    let told = notes(root, "first");
    assert_eq!(told.len(), 2);
    say("That sounds nice.");
    assert_eq!(notes(root, "first"), told, "told twice");
}

/// The hour a village note was given at, and the note without it.
fn opened_at(note: &psys_types::Note) -> (String, psys_types::Note) {
    let (before, after) = note.text.split_once("Now it is ").unwrap();
    let (hour, after) = after.split_once(" there").unwrap();
    let text = format!("{before}Now it is … there{after}");
    let rest = psys_types::Note {
        text,
        ..note.clone()
    };
    (hour.to_owned(), rest)
}

#[test]
fn blocked_active_village_stops_within_its_startup_deadline() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let path = root.join("cradle.json");
    assert!(
        Command::new("mkfifo")
            .arg(&path)
            .status()
            .unwrap()
            .success()
    );
    // Keep a writer open without supplying any bytes. A synchronous load
    // would still be waiting when the watchdog releases the pipe.
    let pipe = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .unwrap();
    let (release, wait) = std::sync::mpsc::channel();
    let watchdog = std::thread::spawn(move || {
        let result = wait.recv_timeout(std::time::Duration::from_secs(15));
        drop(pipe);
        result
    });
    let gateway = Gateway::new(vec![]);
    let output = run(root, &gateway, "slow")
        .args(["--engines", "cradle", "Hello"])
        .output()
        .unwrap();
    release.send(()).unwrap();
    watchdog.join().unwrap().unwrap();
    assert!(!output.status.success());
    assert!(gateway.requests().is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("Clotho is unavailable"));
}
