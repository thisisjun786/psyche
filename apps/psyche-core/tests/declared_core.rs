// SPDX-License-Identifier: AGPL-3.0-only
//! A product folder with a `core` declaration, run by the real binary: the engines, the
//! behavior, the spaces and the check-ins it names are the ones that run.
#[allow(dead_code)]
mod support;

use psys_mock_gateway::{MockGateway, Reply, Request};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, Write},
    path::Path,
    process::{Command, Output, Stdio},
    sync::{Arc, Mutex},
};

const FEE: &str = "Cancelling before the 14th costs a fee of 300 euros.";
const LOAD: &str = "The old server answered 40 requests a second last week.";

/// The rows of one engine's view, by section.
async fn rows(url: &str, engine: &str) -> Vec<(String, String)> {
    let (config, _) = psys_ledger_pg::local_config(url).unwrap();
    let (db, driver) = config.connect(tokio_postgres::NoTls).await.unwrap();
    tokio::spawn(driver);
    // The superuser of the test server reads past the policies that keep streams apart.
    let sql = format!("SELECT section, value FROM psyche_{engine}.entries ORDER BY section, key");
    let rows = db.query(&sql, &[]).await.unwrap();
    rows.iter().map(|row| (row.get(0), row.get(1))).collect()
}

/// A conversation in PostgreSQL leaves its behavior and its spaces in the schemas of Lachesis
/// and Clotho, and not in the ledger alone.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires PostgreSQL"]
async fn a_conversation_fills_the_views_of_both_engines() {
    let base = std::env::var("PSYCHE_RECOVERY_TEST_URL").expect("disposable local PostgreSQL 18");
    let (config, _) = psys_ledger_pg::local_config(&base).unwrap();
    let (admin, driver) = config.connect(tokio_postgres::NoTls).await.unwrap();
    tokio::spawn(driver);
    let name = format!("declared_core_{}", std::process::id());
    let make = format!("CREATE DATABASE {name}");
    admin.batch_execute(&make).await.unwrap();
    let url = match base.contains("://") {
        true => format!("{base}?dbname={name}"),
        false => format!("{base} dbname={name}"),
    };
    let (config, _) = psys_ledger_pg::local_config(&url).unwrap();
    psys_ledger_pg::PostgresSeat::prepare(config).await.unwrap();

    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    product(
        home,
        &SPACES.replace("self_preference_and_growth", "mood_and_closeness"),
    );
    let (gateway, _) = gateway();
    let output = {
        let mut command = psyche(home, &gateway);
        command.env("PSYCHE_SEAT_POSTGRES", &url);
        command.args(["run", "--model", "fixture", "--wait-engines"]);
        command.arg("Please call me Captain.").output().unwrap()
    };
    let (lachesis, clotho) = (rows(&url, "lachesis").await, rows(&url, "clotho").await);
    let drop = format!("DROP DATABASE {name} WITH (FORCE)");
    admin.batch_execute(&drop).await.unwrap();
    assert!(output.status.success(), "{output:?}");
    let of = |rows: &[(String, String)], section: &str, word: &str| {
        let found = |(s, value): &(String, String)| s == section && value.contains(word);
        rows.iter().any(found)
    };
    // How the person wants to be addressed is there beside the ledger.
    assert!(of(&lachesis, "address", "Captain"), "{lachesis:?}");
    // Both open spaces say what they are, and the observer's event is there to read.
    let spaces = clotho.iter().filter(|(section, _)| section == "space");
    assert_eq!(spaces.count(), 2, "{clotho:?}");
    assert!(of(&clotho, "events", "files"), "{clotho:?}");
}

/// Every kind of request with its body.
type Seen = Arc<Mutex<Vec<(String, Value)>>>;

fn said(text: &str) -> Reply {
    let event = json!({"type":"response.completed","response":{"output":[
        {"type":"message","role":"assistant","content":[{"type":"output_text","text":text}]}]}});
    Reply::Raw(format!("data: {event}\n\n"))
}

fn gateway() -> (MockGateway, Seen) {
    let seen = Seen::default();
    let log = seen.clone();
    let gateway = MockGateway::answering(move |request: &Request| {
        let name = request.body["text"]["format"]["name"].as_str();
        let name = name.unwrap_or("chat").to_owned();
        let advice = json!({"answer":"Leave on the 15th.","points":[],"conditions":[],
            "unknowns":[]});
        let reply = match name.as_str() {
            "chat" => "DONE".to_owned(),
            "space_opinion" => advice.to_string(),
            name if name.starts_with("space_") => {
                let mut all = advice;
                all["disputes"] = json!([]);
                all.to_string()
            }
            "check_in" => json!({"say":"The tide is in. Coffee?"}).to_string(),
            _ => "{}".into(),
        };
        log.lock().unwrap().push((name, request.body.clone()));
        said(&reply)
    });
    (gateway, seen)
}

fn product(home: &Path, core: &str) {
    let folder = home.join("product");
    fs::create_dir_all(folder.join("agents")).unwrap();
    let version = env!("CARGO_PKG_VERSION");
    let head = format!("format: unstable-1\nname: harbor\nmade_for: {version}\n");
    fs::write(folder.join("product.yaml"), format!("{head}{core}")).unwrap();
    for (id, name, own) in [
        ("mara", "Mara", "Trusts tide tables"),
        ("reed", "Reed", "Doubts every forecast"),
    ] {
        let agent = format!("name: {name}\npersonality: {own}\npreferences: {{tea: black}}\n");
        fs::write(folder.join(format!("agents/{id}.yaml")), agent).unwrap();
    }
    fs::create_dir_all(home.join("work")).unwrap();
}

fn psyche(home: &Path, gateway: &MockGateway) -> Command {
    let mut command = support::binary();
    command
        .current_dir(home.join("work"))
        .env("PSYCHE_HOME", home)
        .env("PSYCHE_PRODUCT", home.join("product"))
        .env("PSYCHE_AGENT", "mara")
        .env("PSYCHE_FORMAT", "openai-responses")
        .env("ICARUS_BASE_URL", gateway.base_url())
        .env("ICARUS_API_KEY", "local");
    command
}

fn run(home: &Path, gateway: &MockGateway, more: &[(&str, &str)]) -> Output {
    let mut command = psyche(home, gateway);
    command.envs(more.iter().copied());
    command.args([
        "run",
        "--model",
        "fixture",
        "--wait-engines",
        "Good morning.",
    ]);
    command.output().unwrap()
}

fn kept(home: &Path, gateway: &MockGateway, space: &str) -> Vec<Value> {
    let output = psyche(home, gateway).args(["space", space]).output();
    let output = output.unwrap();
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stdout).unwrap();
    text.lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn named<'a>(seen: &'a [(String, Value)], name: &'a str) -> impl Iterator<Item = String> + 'a {
    let of = seen.iter().filter(move |(kind, _)| kind == name);
    of.map(|(_, body)| body.to_string())
}

const SPACES: &str = "core:
  engines: {required: [lachesis], optional: [clotho]}
  behavior: [self_preference_and_growth]
  spaces:
    - {id: desk, reality: real, protocol: blind_round, missed_time: each}
    - {id: watch, reality: real, protocol: observe, missed_time: skip}
    - {id: attic, reality: fiction, protocol: draft_critique_revise, on: false, missed_time: skip}
";

#[test]
fn the_declared_spaces_run_with_the_people_of_the_product() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    product(home, SPACES);
    fs::write(home.join("work/plan.md"), "leave in May").unwrap();
    fs::create_dir(home.join("spaces")).unwrap();
    let question = json!([{"id":"move","question":"Do we leave the old server?",
        "evidence":[{"id":"contract","text":FEE},{"id":"load","text":LOAD}]}]);
    fs::write(home.join("spaces/desk.json"), question.to_string()).unwrap();
    let (gateway, seen) = gateway();
    let output = run(home, &gateway, &[]);
    assert!(output.status.success(), "{output:?}");

    // The agent starts as the product describes it.
    let asked = seen.lock().unwrap().clone();
    let chat = named(&asked, "chat").next().unwrap();
    assert!(chat.contains("Trusts tide tables") && chat.contains("tea: black"));
    assert!(!chat.contains("Doubts every forecast"));
    // Each member answers alone, as itself and from its own evidence.
    let opinions: Vec<_> = named(&asked, "space_opinion").collect();
    assert_eq!(opinions.len(), 2, "{output:?}");
    for (own, other) in [
        ("Trusts tide tables", "Doubts every forecast"),
        ("Doubts every forecast", "Trusts tide tables"),
    ] {
        let of = opinions
            .iter()
            .filter(|o| o.contains(own) && !o.contains(other));
        assert_eq!(of.count(), 1, "{own}");
    }

    let desk = kept(home, &gateway, "desk");
    let advice = desk.iter().find(|r| r["kind"] == "space_advice").unwrap();
    assert_eq!(advice["body"]["answer"], "Leave on the 15th.");
    assert!(desk.iter().all(|r| r["body"]["reality"] == "real"));
    let watch = kept(home, &gateway, "watch");
    assert!(
        watch.iter().any(|r| r["kind"] == "space_change"),
        "{watch:?}"
    );
    // What lay there before anyone watched is no news.
    assert!(
        watch.iter().all(|r| r["kind"] != "space_material"),
        "{watch:?}"
    );
    assert!(kept(home, &gateway, "attic").is_empty());

    // Withdrawing the question takes all of it along.
    let matter = advice["body"]["matter"].as_str().unwrap();
    let forget = ["space", "forget", "desk", matter];
    let forgot = psyche(home, &gateway).args(forget).output().unwrap();
    assert!(forgot.status.success(), "{forgot:?}");
    let left = kept(home, &gateway, "desk");
    assert!(
        left.iter().all(|r| r["body"]["matter"].is_null()),
        "{left:?}"
    );
    assert!(!kept(home, &gateway, "watch").is_empty());

    // A space never turns from real into fiction.
    product(
        home,
        &SPACES.replace("desk, reality: real", "desk, reality: fiction"),
    );
    let turned = run(home, &gateway, &[]);
    assert!(!turned.status.success());
    let why = String::from_utf8_lossy(&turned.stderr).into_owned();
    assert!(why.contains("desk"), "{why}");
}

#[test]
fn a_question_of_a_fictional_space_can_be_withdrawn_as_well() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let fiction = SPACES.replace("desk, reality: real", "desk, reality: fiction");
    product(home, &fiction);
    fs::create_dir(home.join("spaces")).unwrap();
    let question = json!([{"id":"move","question":"Do we leave the old server?",
        "evidence":[{"id":"contract","text":FEE},{"id":"load","text":LOAD}]}]);
    fs::write(home.join("spaces/desk.json"), question.to_string()).unwrap();
    let (gateway, _) = gateway();
    let output = run(home, &gateway, &[]);
    assert!(output.status.success(), "{output:?}");
    let desk = kept(home, &gateway, "desk");
    let mut matters = desk.iter().filter_map(|r| r["body"]["matter"].as_str());
    let matter = matters.next().unwrap();
    let forget = |matter: &str| {
        let words = ["space", "forget", "desk", matter];
        psyche(home, &gateway).args(words).output().unwrap()
    };
    let forgot = forget(matter);
    assert!(forgot.status.success(), "{forgot:?}");
    let unknown = forget("nothing");
    let why = String::from_utf8_lossy(&unknown.stderr).into_owned();
    assert!(
        !unknown.status.success() && why.contains("no such question"),
        "{why}"
    );
}

#[test]
fn a_missing_engine_or_a_switch_that_names_nothing_stops_the_start() {
    let dir = tempfile::tempdir().unwrap();
    product(dir.path(), SPACES);
    let (gateway, seen) = gateway();
    for (name, value, named) in [
        ("PSYCHE_ENGINES", "moirai", "lachesis"),
        ("PSYCHE_ENGINES", "lachesis", "clotho"),
        ("PSYCHE_SPACES", "harbor=off", "harbor"),
    ] {
        let output = run(dir.path(), &gateway, &[(name, value)]);
        let why = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(!output.status.success() && why.contains(named), "{why}");
    }
    assert!(seen.lock().unwrap().is_empty());
    // With every space off the person talks as before, and no space has a record.
    let off = [("PSYCHE_SPACES", "desk=off,watch=off")];
    let output = run(dir.path(), &gateway, &off);
    assert!(output.status.success(), "{output:?}");
    assert!(kept(dir.path(), &gateway, "watch").is_empty());
}

#[test]
fn a_declared_check_in_comes_only_with_something_open_and_only_once() {
    let core = "core:
  engines: {required: [lachesis]}
  behavior: [mood_and_closeness]
  rhythm: {check_ins: [{name: morning, every_hours: 24}]}
";
    let dir = tempfile::tempdir().unwrap();
    product(dir.path(), core);
    let (gateway, seen) = gateway();
    let waiting = || {
        let asked = seen.lock().unwrap().clone();
        named(&asked, "check_in").count()
    };
    let open = |more: &[(&str, &str)], until: &dyn Fn(&Value) -> bool, most: usize| {
        let mut child = psyche(dir.path(), &gateway)
            .envs(more.iter().copied())
            .args(["rpc", "--model", "fixture"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let lines = std::io::BufReader::new(child.stdout.take().unwrap()).lines();
        let mut id = 1;
        writeln!(stdin, r#"{{"type":"contacts","id":{id}}}"#).unwrap();
        let mut found = false;
        for line in lines {
            let event: Value = serde_json::from_str(&line.unwrap()).unwrap();
            found |= until(&event);
            // Contacts that are off answer with an error.
            if event["id"] != id {
                continue;
            }
            id += 1;
            if found || id > most {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
            writeln!(stdin, r#"{{"type":"contacts","id":{id}}}"#).unwrap();
        }
        drop(stdin);
        child.wait().unwrap();
        found
    };
    // The host has decided already, so that this test needs no judge.
    let policy =
        r#"{"cap":1,"window_ms":60000,"first_gap_ms":1,"check_ins":true,"decision":"host"}"#;
    let host = [("PSYCHE_CONTACTS", policy)];
    // The same room without check-ins of its own.
    let quiet_check_ins = [(
        "PSYCHE_CONTACTS",
        r#"{"cap":1,"window_ms":60000,"first_gap_ms":1}"#,
    )];
    let quiet = [("PSYCHE_CONTACTS", "off")];
    assert!(!open(&quiet, &|_| false, 10), "the person's switch wins");
    assert_eq!(waiting(), 0);
    // Nothing is open, so there is nothing to speak of and no model is asked.
    assert!(!open(&host, &|_| false, 10));
    assert_eq!(waiting(), 0);
    // A promise for tomorrow gives the next conversation a reason.
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    let tomorrow = now.unwrap().as_millis() + 24 * 60 * 60 * 1000;
    let promise = json!({"type":"promise","id":1,"promise":"tide","due_ms":tomorrow as u64,
        "text":"Look at the tide table"});
    let mut child = psyche(dir.path(), &gateway)
        .envs(quiet_check_ins)
        .args(["rpc", "--model", "fixture"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    writeln!(child.stdin.take().unwrap(), "{promise}").unwrap();
    assert!(child.wait().unwrap().success());
    assert_eq!(waiting(), 0);
    let spoken =
        |event: &Value| event["type"] == "check_in" && event["text"] == "The tide is in. Coffee?";
    assert!(open(&host, &spoken, 300));
    assert_eq!(waiting(), 1);
    let asked = named(&seen.lock().unwrap(), "check_in").next().unwrap();
    assert!(asked.contains("Trusts tide tables") && asked.contains("morning"));
    assert!(asked.contains("Look at the tide table"), "{asked}");
    // Opening again on the same day brings no second one.
    assert!(!open(&host, &spoken, 10));
    assert_eq!(waiting(), 1);
}
