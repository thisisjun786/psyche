// SPDX-License-Identifier: AGPL-3.0-only
//! The dedicated route end to end. A host with an observer runs in a child
//! process, because the settings come from the environment.
mod support;

use psys::{
    cli,
    live::{App, JudgmentObserver},
    program,
};
use psys_mock_gateway::{MockGateway, Reply, Request};
use psys_outlets::{capability::Lane, judgment::JudgmentScope, receipt::LaneReceipt};
use psys_runtime::{
    drive::{receipts::FileLanes, seat::FileSeat},
    judgment::JudgmentReceipt,
};
use psys_session_journal::Sessions;
use psys_types::{Entry, Owner, SessionKey};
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
        .env("PSYCHE_POSTGRES_PROGRAMS", "")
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

/// Say `FACT` in a session of its own and wait until Moirai has read it.
fn told(root: &Path) {
    remember(root, "first", FACT);
}

fn remember(root: &Path, session: &str, fact: &str) {
    let private = |request: &Request| request.body["text"]["format"]["type"] == "json_schema";
    let writer = MockGateway::answering(move |request| {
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
        .args(&run("moirai", session, fact)[1..])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", errors(&output));
    let requests: Vec<_> = writer.requests().iter().map(private).collect();
    assert_eq!(requests, [false, true]);
}

/// How many judgments answered by `account` have a lasting receipt.
fn kept(root: &Path, account: &str) -> usize {
    let owner = Owner::new("psyche", "local", "core").unwrap();
    let report = FileLanes::at(root.join("sessions")).read(&owner).unwrap();
    let judged = |one: &&LaneReceipt| one.lane == Lane::Decision && one.account == account;
    report.sends.iter().filter(judged).count()
}

#[test]
fn full_recall_uses_the_route_and_an_observer_measures_it() {
    for observed in [false, true] {
        let dir = folder();
        told(dir.path());
        // The judge read the first answer as well.
        let before = kept(dir.path(), "judgment");
        let (writer, judge) = (Gateway::new(vec![answer()]), healthy(0));
        let args = run("moirai", "second", "Which centimetres lengths?");
        let mut command = if observed {
            host(dir.path(), &writer, &judge, &args)
        } else {
            let mut command = support::binary();
            settings(&mut command, dir.path(), &writer.base_url(), &judge);
            command.args(args);
            command
        };
        let output = command.env("PSYCHE_MIND", "on").output().unwrap();
        let log = errors(&output);
        assert!(output.status.success(), "{log}");
        let judged = judge.requests();
        assert!(!judged.is_empty() && judged[0].to_string().contains(FACT));
        assert!(writer.requests()[0].to_string().contains(FACT));
        let receipts = if observed { judged.len() } else { 0 };
        assert_eq!(log.matches("RECEIPT true").count(), receipts, "{log}");
        // What each send used stays written down, also if no host listens.
        let now = kept(dir.path(), "judgment");
        assert_eq!(now - before, judged.len(), "{log}");
    }
}

#[test]
fn a_memory_that_the_route_rules_out_never_reaches_the_writer() {
    let dir = folder();
    told(dir.path());
    let judge = Gateway::routed(1000, |request| {
        Some(favorable(request, 0).replace("\"noul\":0.95", "\"noul\":0.02"))
    });
    let writer = Gateway::new(vec![answer()]);
    let mut command = support::binary();
    settings(&mut command, dir.path(), &writer.base_url(), &judge);
    let output = command
        .env("PSYCHE_MIND", "on")
        .args(run("moirai", "second", "Which centimetres lengths?"))
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", errors(&output));
    assert!(judge.requests()[0].to_string().contains(FACT));
    assert!(!writer.requests()[0].to_string().contains(FACT));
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

#[test]
fn a_pass_orders_memories_and_nothing_it_does_ends_the_run() {
    const KEY: &str = "stencil-pass-0001";
    type Set = (&'static str, &'static str);
    let working = |request: &Request| {
        psys_mock_gateway::lanes::stencil(request, |_, _| Some(vec![0.75, 0.25]), |_| 0.5)
    };
    let refusing = |_: &Request| Reply::Status(401, format!("{KEY} is wrong"));
    let limited = |_: &Request| Reply::Limited(30);
    type Answer = fn(&Request) -> Reply;
    let usual = "PSYCHE_JUDGMENT_URL";
    let cases: [(Answer, &[Set], bool); 7] = [
        (working, &[], true),
        (refusing, &[], true),
        (limited, &[], true),
        (working, &[("PSYCHE_STENCIL_JUDGMENT", "0")], false),
        // The product's own judge comes first.
        (working, &[(usual, "")], false),
        (working, &[("PSYCHE_KEY_STENCIL", "two words")], false),
        (
            working,
            &[("PSYCHE_KEY_STENCIL", "RIYA_FILE:/missing")],
            false,
        ),
    ];
    let dir = folder();
    told(dir.path());
    std::thread::scope(|scope| {
        for (n, (answers, set, asked)) in cases.into_iter().enumerate() {
            let dir = dir.path();
            scope.spawn(move || {
                let (writer, judge) = (Gateway::new(vec![answer()]), healthy(0));
                let cloud = MockGateway::answering(answers);
                let session = format!("pass-{n}");
                let mut command = support::binary();
                settings(&mut command, dir, &writer.base_url(), &judge);
                if !set.iter().any(|(name, _)| *name == usual) {
                    command
                        .env_remove(usual)
                        .env_remove("PSYCHE_JUDGMENT_MODEL");
                }
                command
                    .env("PSYCHE_MIND", "on")
                    .env("STENCIL_API_KEY", KEY)
                    .env("STENCIL_CLOUD_URL", cloud.base_url())
                    .envs(set.iter().copied().filter(|(name, _)| *name != usual))
                    .args(run("moirai", &session, "Which centimetres lengths?"));
                let output = command.output().unwrap();
                let log = errors(&output);
                assert!(output.status.success(), "{n}: {log}");
                let requests = cloud.requests();
                let recall = requests.iter().any(|r| r.body.to_string().contains(FACT));
                assert_eq!(recall, asked, "{n}: {log}");
                let written = writer.requests()[0].to_string();
                assert!(written.contains(FACT) && !written.contains(KEY));
                assert!(!log.contains(KEY) && !log.contains("two words"), "{log}");
                let warned = log.matches("the OMP Pass is not used").count();
                let broken = set.iter().any(|(name, _)| *name == "PSYCHE_KEY_STENCIL");
                assert_eq!(warned, usize::from(broken), "{log}");
            });
        }
    });
    assert!(kept(dir.path(), "stencil") > 0);
}
