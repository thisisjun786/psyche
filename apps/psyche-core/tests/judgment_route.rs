// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The dedicated route end to end. A host with an observer runs in a child
//! process, because the settings come from the environment.
mod support;

use psyche_behavior::advice::Advice;
use psyche_core::{
    cli,
    live::{App, JudgmentObserver},
    program,
};
use psyche_mock_magpie::{Magpie, Reply, Request};
use psyche_outlets::judgment::JudgmentScope;
use psyche_record::Sessions;
use psyche_runtime::{drive::seat::FileSeat, judgment::JudgmentReceipt};
use psyche_types::{Entry, Owner, SessionKey};
use serde_json::{Value, json};
use std::{
    io::{BufRead, Write},
    path::Path,
    process::{Command, Output, Stdio},
};
use support::Gateway;

const FACT: &str = "Lengths go in centimetres";

struct Printer;
impl JudgmentObserver for Printer {
    fn receipt(&self, _: &JudgmentScope, receipt: &JudgmentReceipt) {
        eprintln!("RECEIPT {}", receipt.usage.is_some());
    }
    fn recommendation(&self, _: &JudgmentScope, advice: &Advice<'_>) {
        eprintln!("ADVICE {:?}", advice.decision.action);
    }
}

#[test]
fn observing_host() {
    let Ok(args) = std::env::var("PSYCHE_TEST_HOST") else {
        return;
    };
    let args: Vec<String> = serde_json::from_str(&args).unwrap();
    let exit = program::execute(
        &App::default().with_judgment_observer(std::sync::Arc::new(Printer)),
        cli::parse(args).unwrap(),
        &std::env::current_dir().unwrap(),
        std::io::BufReader::new(std::io::stdin()),
        &mut std::io::stderr(),
        &mut std::io::stderr(),
    );
    if let Err(program::Failure(_, cause)) = &exit {
        eprintln!("FAILED {cause}");
    }
    assert!(matches!(exit, Ok(cli::Exit::Success | cli::Exit::Refused)));
}

fn message(item: &Value) -> String {
    let event = json!({"type":"response.completed","response":{"output":[item]}});
    format!("data: {event}\n\n")
}

fn answer() -> String {
    message(&json!({
        "type":"message","role":"assistant","content":[{"type":"output_text","text":"DONE"}]
    }))
}

fn favorable(request: &[u8], action: usize) -> String {
    let request: Value = serde_json::from_slice(request).unwrap();
    let questions = request["questions"].as_object().unwrap();
    let answers: serde_json::Map<_, _> = questions
        .iter()
        .map(|(name, question)| {
            let answer = match question["type"].as_str().unwrap() {
                "noul" => {
                    let prompt = question["instructions"].as_str().unwrap();
                    let none_needed = prompt.contains("none of the skills");
                    json!({"type":"noul","noul": if none_needed { 0.05 } else { 0.95 }})
                }
                "score" => json!({
                    "type":"score","score":0.95,"confidence":0.8,"legend":{},
                    "probabilities":{"0":0.05,"1":0.95},
                }),
                _ => {
                    // Options keep the order they were sent in.
                    let options = question["criteria"].as_object().unwrap();
                    let rest = 0.05 / (options.len() - 1) as f64;
                    let shares: serde_json::Map<_, _> = options
                        .keys()
                        .enumerate()
                        .map(|(i, name)| {
                            (name.clone(), json!(if i == action { 0.95 } else { rest }))
                        })
                        .collect();
                    let chosen = options.keys().nth(action).unwrap();
                    json!({"type":"choice","choice":chosen,"confidence":0.9,"probabilities":shares})
                }
            };
            (name.clone(), answer)
        })
        .collect();
    let n = answers.len();
    let usage = json!({"input_tokens":2*n,"output_tokens":n,"cost":0.000_007 * n as f64});
    json!({"model":"Clef","answers":answers,"usage":usage}).to_string()
}

fn healthy(action: usize) -> Gateway {
    Gateway::routed(1000, move |request| Some(favorable(request, action)))
}

fn dead() -> Gateway {
    Gateway::routed(1000, |_| Some("unavailable".into()))
}

fn settings(command: &mut Command, root: &Path, writer: &str, judge: &Gateway) {
    let work = root.join("work");
    std::fs::create_dir_all(&work).unwrap();
    command
        .current_dir(work)
        .env("PSYCHE_HOME", root)
        .env("PSYCHE_FORMAT", "openai-responses")
        .env("ICARUS_BASE_URL", writer)
        .env("ICARUS_API_KEY", "local")
        .env("PSYCHE_JUDGMENT_URL", judge.base_url())
        .env("PSYCHE_JUDGMENT_MODEL", "Clef");
}

/// Run the test host beside its worker, as an installed product would be.
fn host(root: &Path, writer: &Gateway, judge: &Gateway, args: &[&str]) -> Command {
    let built = support::binary().get_program().to_owned();
    let worker = Path::new(&built).with_file_name("psyche-worker");
    let bin = root.join("bin");
    if !bin.exists() {
        std::fs::create_dir(&bin).unwrap();
        std::fs::hard_link(std::env::current_exe().unwrap(), bin.join("host")).unwrap();
        std::fs::hard_link(worker, bin.join("psyche-worker")).unwrap();
    }
    let mut command = Command::new(bin.join("host"));
    command
        .env_clear()
        .args(["--exact", "observing_host", "--nocapture"])
        .env("PSYCHE_TEST_HOST", json!(args).to_string());
    settings(&mut command, root, &writer.base_url(), judge);
    command
}

fn folder() -> tempfile::TempDir {
    tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap()
}

fn run<'a>(engines: &'a str, session: &'a str, prompt: &'a str) -> [&'a str; 8] {
    [
        "run",
        "--model",
        "fixture",
        "--session",
        session,
        "--engines",
        engines,
        prompt,
    ]
}

fn errors(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn flipping_the_advice_changes_nothing_the_core_decides() {
    let mut baseline = None;
    for (action, name) in [
        "Reply",
        "Clarify",
        "ProposeVerifiedSkill",
        "ProposeRegisteredDelegation(\"delegate\")",
        "Silence",
    ]
    .into_iter()
    .enumerate()
    {
        let dir = folder();
        let root = dir.path();
        let shell = json!({"command":"touch forbidden"}).to_string();
        let writer = Gateway::new(vec![
            message(&json!({
                "type":"function_call","call_id":"touch","name":"shell","arguments":shell
            })),
            answer(),
        ]);
        let judge = healthy(action);
        let mut command = host(
            root,
            &writer,
            &judge,
            &run("pieria", "advice", "Review the report"),
        );
        let output = command
            .env("PSYCHE_JUDGMENT_BATCH_CAP", "4")
            .output()
            .unwrap();
        let log = errors(&output);
        assert!(output.status.success(), "{log}");
        assert!(log.contains(&format!("ADVICE {name}")), "{log}");
        assert!(!log.contains("RECEIPT false"));
        let calls = judge.requests();
        assert_eq!(log.matches("RECEIPT true").count(), calls.len());
        for call in &calls {
            assert_eq!(call["model"], "Clef");
            assert!(call["questions"].as_object().unwrap().len() <= 4);
        }

        assert!(!root.join("work/forbidden").exists());
        let key = SessionKey {
            owner: Owner::new("psyche", "local", "core").unwrap(),
            name: "advice".into(),
        };
        let entries = Sessions::at(root.join("sessions")).entries(&key).unwrap();
        let journal: Vec<_> = entries
            .items
            .into_iter()
            .map(|item| match item.event {
                // Everything but the timings.
                Entry::Used(r) => format!(
                    "{:?}",
                    (r.model, r.request, r.attempt, r.plain, r.output, r.account)
                ),
                event => format!("{event:?}"),
            })
            .collect();
        assert!(
            journal
                .iter()
                .any(|entry| entry.contains("touch forbidden"))
        );
        // Only the temporary folder may differ between runs.
        let observed = format!("{journal:#?} {:#?}", writer.requests())
            .replace(root.to_str().unwrap(), "ROOT");
        assert!(!observed.contains("Propose") && !observed.contains("Clef"));
        match &baseline {
            None => baseline = Some(observed),
            Some(expected) => assert!(*expected == observed, "{expected}\n{observed}"),
        }
    }
}

#[test]
fn judgment_allowance_survives_reopening_without_stopping_the_writer() {
    let dir = folder();
    let judge = healthy(0);
    let args = run("pieria", "metered", "Review the report");
    for receipts in [2, 0] {
        let writer = Gateway::new(vec![answer()]);
        let output = host(dir.path(), &writer, &judge, &args)
            .env("PSYCHE_BACKGROUND_CALLS", "4")
            .env("PSYCHE_JUDGMENT_BATCH_CAP", "1")
            .output()
            .unwrap();
        let log = errors(&output);
        assert!(output.status.success(), "{log}");
        assert_eq!(writer.requests().len(), 1);
        assert_eq!(log.matches("RECEIPT true").count(), receipts);
        assert!(log.contains("ADVICE Silence"), "{log}");
        assert_eq!(judge.requests().len(), 2);
    }
}

#[test]
fn without_an_observer_no_turn_advice_is_bought() {
    let dir = folder();
    let (writer, judge) = (Gateway::new(vec![answer()]), healthy(0));
    let mut command = support::binary();
    settings(&mut command, dir.path(), &writer.base_url(), &judge);
    let output = command
        .args(run("pieria", "quiet", "Review the report"))
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", errors(&output));
    assert!(judge.requests().is_empty());
}

#[test]
fn the_person_sees_a_suggested_action_but_never_a_silence() {
    for (action, name) in [(0, Some("reply")), (1, Some("clarify")), (4, None)] {
        let dir = folder();
        let (writer, judge) = (Gateway::new(vec![answer()]), healthy(action));
        let mut command = support::binary();
        settings(&mut command, dir.path(), &writer.base_url(), &judge);
        let mut args = run("pieria", "shown", "Review the report").to_vec();
        args.insert(1, "--jsonl");
        let output = command
            .env("PSYCHE_ACTIONS", "on")
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", errors(&output));
        let events: Vec<Value> = String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let shown: Vec<_> = events.iter().filter(|e| e["type"] == "action").collect();
        assert!(!judge.requests().is_empty());
        assert_eq!(shown.len(), usize::from(name.is_some()), "{events:?}");
        if let Some(name) = name {
            assert_eq!(shown[0]["action"], name);
            let done = events.iter().find(|e| e["type"] == "done").unwrap();
            assert_eq!(shown[0]["run"], done["run"]);
        }
        assert_eq!(writer.requests().len(), 1);
    }
}

#[test]
fn suggestions_without_a_route_stop_the_start() {
    let dir = folder();
    let (writer, judge) = (Gateway::new(vec![answer()]), healthy(0));
    let mut command = support::binary();
    settings(&mut command, dir.path(), &writer.base_url(), &judge);
    let output = command
        .env("PSYCHE_ACTIONS", "on")
        .env_remove("PSYCHE_JUDGMENT_URL")
        .env_remove("PSYCHE_JUDGMENT_MODEL")
        .args(run("pieria", "shown", "Review the report"))
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(errors(&output).contains("PSYCHE_ACTIONS requires"));
    assert!(writer.requests().is_empty());
}

#[test]
fn a_check_in_is_sent_only_if_the_judge_would_speak() {
    for (judge, spoken) in [(healthy(0), true), (healthy(4), false), (dead(), false)] {
        let dir = folder();
        let writer = Gateway::new(vec![answer()]);
        let mut command = support::binary();
        settings(&mut command, dir.path(), &writer.base_url(), &judge);
        let mut child = command
            .env("PSYCHE_ENGINES", "pieria")
            .env(
                "PSYCHE_CONTACTS",
                r#"{"cap":1,"window_ms":60000,"first_gap_ms":1,"check_ins":true}"#,
            )
            .args(["rpc", "--model", "fixture"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        writeln!(stdin, r#"{{"type":"check_in","id":1,"text":"Hello"}}"#).unwrap();
        let lines = std::io::BufReader::new(child.stdout.take().unwrap()).lines();
        let (mut sent, mut left, mut id) = (false, 1, 1);
        // Ask until the check-in has been presented or dropped.
        for line in lines {
            let event: Value = serde_json::from_str(&line.unwrap()).unwrap();
            sent |= event["type"] == "check_in";
            if event["type"] != "contacts" {
                continue;
            }
            left = event["waiting"].as_u64().unwrap();
            id += 1;
            if left == 0 && (sent || !spoken) || id > 200 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
            writeln!(stdin, r#"{{"type":"contacts","id":{id}}}"#).unwrap();
        }
        drop(stdin);
        child.wait().unwrap();
        assert!(!judge.requests().is_empty());
        assert_eq!((sent, left), (spoken, 0));
        assert!(writer.requests().is_empty());
    }
}

#[test]
fn an_outage_of_the_judge_never_stops_the_conversation() {
    let dir = folder();
    let root = dir.path();
    let judged = |judge: &Gateway, args: &[&str], turns: u32| {
        let writer = Gateway::new(vec![answer(); 8]);
        let mut child = host(root, &writer, judge, args)
            .env("PSYCHE_JUDGMENT_BATCH_CAP", "1")
            .env("PSYCHE_BACKGROUND_RETRIES", "0")
            .stdin(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        for turn in 0..turns {
            writeln!(stdin, "Turn {turn}").unwrap();
            // Chat refuses words while it is busy.
            let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
            while writer.requests().len() <= turn as usize {
                assert!(std::time::Instant::now() < end, "turn {turn} got no answer");
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            std::thread::sleep(std::time::Duration::from_millis(300));
        }
        drop(stdin);
        let output = child.wait_with_output().unwrap();
        (
            output.status.success(),
            errors(&output),
            writer.requests().len(),
        )
    };
    // Each fresh process allows one fault, whatever the background retry limit.
    for _ in 0..2 {
        let judge = dead();
        let (done, log, written) = judged(&judge, &run("pieria", "same", "Review it"), 0);
        assert!(done, "{log}");
        assert_eq!((judge.requests().len(), written), (1, 1));
    }
    let judge = dead();
    let chat = [
        "chat",
        "--model",
        "fixture",
        "--session",
        "long",
        "--engines",
        "pieria",
    ];
    let (done, log, written) = judged(&judge, &chat, 6);
    assert!(done, "{log}");
    assert_eq!(written, 6, "{log}");
    assert!(judge.requests().len() > 3);
    // The person learns once what is missing, and nothing blames the model.
    assert_eq!(log.matches("PSYCHE_JUDGMENT_URL").count(), 1, "{log}");
    assert!(!log.to_lowercase().contains("unavailable"), "{log}");

    // Advice returns with the gateway, in the session that saw the faults.
    let (done, log, _) = judged(&healthy(0), &run("pieria", "same", "Go on"), 0);
    assert!(done && log.contains("ADVICE Reply"), "{log}");
}

async fn seed(path: &Path) {
    use psyche_outlets::{
        At, Json,
        commit::{Claimed, Commit, Committed, Proposal, Step, StepKey},
        outlets::SourceRef,
    };
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let seat = FileSeat::open(path).unwrap();
    seat.start("moirai").await.unwrap();
    let source = SourceRef {
        id: "line".into(),
        revision: 1,
    };
    let step = Step {
        engine: "moirai".into(),
        owner: Owner::new("psyche", "local", "core").unwrap(),
        key: StepKey("seed".into()),
        basis: vec![source.clone()],
        seen: None,
    };
    let Claimed::Yours(claim) = seat.claim(step, At(1), 100, 3).await.unwrap() else {
        panic!("missing step");
    };
    let fact = json!({"date":"2026-12-27","message":"line","text":FACT,"quote":FACT,
        "standing":false,"start":0,"end":FACT.len()});
    let memory = Proposal {
        kind: "memory".into(),
        at: At(1),
        body: Json(json!({"facts":[fact]}).to_string()),
        made_from: vec![source],
    };
    let written = seat.commit(claim, vec![memory]).await.unwrap();
    assert!(matches!(written, Committed::Written(_)));
}

#[tokio::test]
async fn a_memory_withdrawn_midway_is_not_sent_again() {
    for withdraw in [false, true] {
        let dir = folder();
        let root = dir.path();
        let path = root.join("sessions/engines.json");
        seed(&path).await;
        let mut gone = false;
        let judge = Gateway::routed(1000, move |request| {
            if withdraw && !gone && String::from_utf8_lossy(request).contains(FACT) {
                FileSeat::open(&path).unwrap().withdraw("line").unwrap();
                gone = true;
            }
            Some(favorable(request, 0))
        });
        let writer = Gateway::new(vec![answer()]);
        let args = run("pieria,moirai", "later", "Which centimetres?");
        let output = host(root, &writer, &judge, &args).output().unwrap();
        let log = errors(&output);
        assert!(output.status.success(), "{log}");
        let quoted = |requests: &[Value]| {
            let quotes = |r: &&Value| r.to_string().contains(FACT);
            requests.iter().filter(quotes).count()
        };
        assert_eq!(log.contains("ADVICE Reply"), !withdraw, "{log}");
        assert_eq!(quoted(&judge.requests()) == 1, withdraw);
        assert_eq!(quoted(&writer.requests()), usize::from(!withdraw));
    }
}

/// Say `FACT` in a session of its own and wait until Moirai has read it.
fn told(root: &Path) {
    let private = |request: &Request| request.body["text"]["format"]["type"] == "json_schema";
    let writer = Magpie::answering(move |request| {
        Reply::Raw(if private(request) {
            message(&json!({
                "type":"message","role":"assistant",
                "content":[{"type":"output_text","text":r#"{"claims":[]}"#}]
            }))
        } else {
            answer()
        })
    });
    let judge = healthy(0);
    let mut command = support::binary();
    settings(&mut command, root, &writer.base_url(), &judge);
    let output = command
        .env("PSYCHE_MIND", "on")
        .arg("run")
        .arg("--wait-engines")
        .args(&run("moirai", "first", FACT)[1..])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", errors(&output));
    let requests: Vec<_> = writer.requests().iter().map(private).collect();
    assert_eq!(requests, [false, true]);
}

#[test]
fn full_recall_uses_the_route_without_an_observer() {
    let dir = folder();
    told(dir.path());
    let ask = |session: &str, prompt: &str| {
        let (writer, judge) = (Gateway::new(vec![answer()]), healthy(0));
        let mut command = support::binary();
        settings(&mut command, dir.path(), &writer.base_url(), &judge);
        let output = command
            .env("PSYCHE_MIND", "on")
            .args(run("moirai", session, prompt))
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", errors(&output));
        (judge.requests(), writer.requests())
    };
    let (judged, written) = ask("second", "Which centimetres lengths?");
    assert!(!judged.is_empty() && judged[0].to_string().contains(FACT));
    assert!(written[0].to_string().contains(FACT));
}

#[test]
fn a_split_recall_stops_sending_once_its_source_is_withdrawn() {
    for withdraw in [false, true] {
        let dir = folder();
        let root = dir.path();
        told(root);
        let ask = |judge: &Gateway, session: &str, prompt: &str| {
            let writer = Gateway::new(vec![answer()]);
            let mut command = support::binary();
            settings(&mut command, root, &writer.base_url(), judge);
            let output = command
                .env("PSYCHE_MIND", "on")
                .env("PSYCHE_JUDGMENT_BATCH_CAP", "1")
                .args(run("moirai", session, prompt))
                .output()
                .unwrap();
            assert!(output.status.success(), "{}", errors(&output));
            writer.requests()
        };
        let journal = Sessions::at(root.join("sessions"));
        let key = SessionKey {
            owner: Owner::new("psyche", "local", "core").unwrap(),
            name: "first".into(),
        };
        let mut words = journal.entries(&key).unwrap().items.into_iter();
        let seq = words
            .find(|item| matches!(item.event, Entry::Words(_)))
            .map(|item| item.seq)
            .unwrap();
        let session = json!({"product":"psyche","person":"local","agent":"core","name":"first"});
        let source = format!("line/{session}/{seq}/0");
        let path = root.join("sessions/engines.json");
        let mut gone = false;
        let judge = Gateway::routed(1000, move |request| {
            if withdraw && !gone {
                FileSeat::open(&path).unwrap().withdraw(&source).unwrap();
                gone = true;
            }
            Some(favorable(request, 0))
        });
        let written = ask(&judge, "second", "Which centimetres lengths?");
        let quoting = judge
            .requests()
            .iter()
            .filter(|r| r.to_string().contains(FACT))
            .count();
        assert_eq!(quoting, if withdraw { 1 } else { 4 });
        assert_eq!(written[0].to_string().contains(FACT), !withdraw);
    }
}
