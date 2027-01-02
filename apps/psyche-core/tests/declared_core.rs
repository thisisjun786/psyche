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
        command
            .env("PSYCHE_SEAT_STORAGE", "")
            .env("PSYCHE_SEAT_POSTGRES", &url);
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

/// Runs what is always on, without any conversation.
fn alone(home: &Path, gateway: &MockGateway) -> Output {
    let mut command = psyche(home, gateway);
    command.env("PSYCHE_MODEL", "fixture");
    command.args(["space", "run", "--once"]).output().unwrap()
}

fn count(seen: &Seen, name: &str) -> usize {
    named(&seen.lock().unwrap(), name).count()
}

fn questions(home: &Path, space: &str, file: &Value) {
    fs::create_dir_all(home.join("spaces")).unwrap();
    fs::write(home.join(format!("spaces/{space}.json")), file.to_string()).unwrap();
}

fn told(home: &Path, gateway: &MockGateway, words: &[&str]) -> (bool, String) {
    let output = psyche(home, gateway).args(words).output().unwrap();
    let text = [output.stdout, output.stderr].concat();
    (
        output.status.success(),
        String::from_utf8_lossy(&text).into_owned(),
    )
}

#[test]
fn without_a_declared_space_there_is_none_and_no_model_is_asked_in_the_background() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    product(home, "core:\n  engines: {optional: [clotho]}\n");
    questions(
        home,
        "desk",
        &json!([{"id":"move","question":"Do we leave?",
            "evidence":[{"id":"contract","text":FEE}]}]),
    );
    fs::write(home.join("work/plan.md"), "leave in May").unwrap();
    let (gateway, seen) = gateway();
    let output = run(home, &gateway, &[]);
    assert!(output.status.success(), "{output:?}");
    let asked = seen.lock().unwrap().clone();
    assert!(asked.iter().all(|(name, _)| name == "chat"), "{asked:?}");
    let (ok, why) = told(home, &gateway, &["space", "run", "--once"]);
    assert!(!ok && why.contains("always_on"), "{why}");
}

const TWO_ROOMS: &str = "core:
  engines: {required: [lachesis], optional: [clotho]}
  spaces:
    - id: lab
      reality: hypothetical
      protocol: blind_round
      missed_time: each
      run: always_on
      models: {reed: {model: openai/gpt-6.2-sol, effort: low}}
    - {id: desk, reality: real, protocol: blind_round, missed_time: each, run: when_open}
";

#[test]
fn closing_the_window_leaves_the_space_that_is_always_on_and_each_member_has_a_model_and_a_picture()
{
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    product(home, TWO_ROOMS);
    let question = |text: &str, files: &[&str]| {
        json!([{"id":"move","question":text,"evidence":[
            {"id":"contract","text":FEE},{"id":"load","text":LOAD,"files":files}]}])
    };
    questions(
        home,
        "lab",
        &question("What if we drop this table?", &["berth.png"]),
    );
    questions(home, "desk", &question("Do we leave the old server?", &[]));
    fs::write(home.join("spaces/berth.png"), b"\x89PNG\r\n\x1a\nberth").unwrap();
    let (gateway, seen) = gateway();

    // Nobody has a window open.
    let output = alone(home, &gateway);
    assert!(output.status.success(), "{output:?}");
    assert!(kept(home, &gateway, "desk").is_empty());
    let lab = kept(home, &gateway, "lab");
    assert!(lab.iter().all(|r| r["body"]["reality"] == "hypothetical"));
    let came = lab.iter().find(|r| r["kind"] == "space_advice").unwrap();
    assert_eq!(came["body"]["answer"], "Leave on the 15th.");
    {
        let asked = seen.lock().unwrap();
        let opinions = asked.iter().filter(|(name, _)| name == "space_opinion");
        let mut models: Vec<_> = opinions.clone().map(|(_, body)| &body["model"]).collect();
        models.sort_by_key(|model| model.to_string());
        assert_eq!(models.len(), 2);
        assert_ne!(models[0], models[1]);
        assert!(models.contains(&&json!("openai/gpt-6.2-sol")), "{models:?}");
        let picture = "iVBORw0KGgpiZXJ0aA==";
        assert!(
            opinions
                .clone()
                .any(|(_, body)| body.to_string().contains(picture))
        );
        assert!(
            opinions
                .clone()
                .all(|(_, body)| !body.to_string().contains("old server?"))
        );
    }

    // Nothing is due any more, so nobody is asked again.
    let before = seen.lock().unwrap().len();
    assert!(alone(home, &gateway).status.success());
    assert_eq!(seen.lock().unwrap().len(), before);

    // With a window the other one works too.
    assert!(run(home, &gateway, &[]).status.success());
    let desk = kept(home, &gateway, "desk");
    assert!(desk.iter().any(|r| r["kind"] == "space_advice"), "{desk:?}");
}

#[test]
fn only_a_declared_limit_holds_a_space_back() {
    let question = json!([{"id":"move","question":"What if we leave?",
        "evidence":[{"id":"contract","text":FEE},{"id":"load","text":LOAD}]}]);
    for (most, calls) in [(None, 3), (Some(3), 3), (Some(2), 2), (Some(1), 2)] {
        let limit = most.map(|most| format!("\n      limit: {{calls: {most}, every_hours: 24}}"));
        let limit = limit.unwrap_or_default();
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let core = TWO_ROOMS.replace(
            "\n      run: always_on",
            &format!("\n      run: always_on{limit}"),
        );
        product(home, &core);
        questions(home, "lab", &question);
        let (gateway, seen) = gateway();
        let output = alone(home, &gateway);
        assert!(output.status.success(), "{output:?}");
        // The two opinions are one step, which goes whole even if the limit is smaller. What is
        // held back is the next one.
        assert_eq!(seen.lock().unwrap().len(), calls, "{limit}");
        let done = kept(home, &gateway, "lab");
        let done = done.iter().any(|r| r["kind"] == "space_advice");
        assert_eq!(done, calls == 3);
    }
}

#[test]
fn one_cause_passes_a_link_once_and_a_stopped_branch_leaves_only_its_records() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let core = "core:
  engines: {required: [lachesis], optional: [clotho]}
  spaces:
    - {id: lab, reality: hypothetical, protocol: blind_round, missed_time: each, run: always_on}
    - {id: desk, reality: real, protocol: blind_round, missed_time: each, run: always_on}
  links:
    - {from: desk, to: lab, asks: What would happen if we did this?}
";
    product(home, core);
    questions(
        home,
        "desk",
        &json!([{"id":"move","question":"Do we leave the old server?",
            "evidence":[{"id":"contract","text":FEE},{"id":"load","text":LOAD}]}]),
    );
    let (gateway, seen) = gateway();
    for _ in 0..2 {
        let output = alone(home, &gateway);
        assert!(output.status.success(), "{output:?}");
        // Two opinions in each of the two rooms, however often this starts again.
        assert_eq!(count(&seen, "space_opinion"), 4);
    }
    let lab = kept(home, &gateway, "lab");
    let came = lab.iter().find(|r| r["kind"] == "space_advice").unwrap();
    assert_eq!(came["body"]["cause"]["through"], json!(["desk"]));
    let matter = came["body"]["matter"].as_str().unwrap();
    assert!(matter.starts_with("link-desk-"), "{matter}");
    assert!(named(&seen.lock().unwrap(), "space_opinion").any(|asked| {
        asked.contains("What would happen if we did this?") && asked.contains(FEE)
    }));

    // A branch is stopped. Its records stay, and the space goes on.
    let (ok, said) = told(home, &gateway, &["space", "stop", "lab", matter]);
    assert!(ok, "{said}");
    let (ok, said) = told(home, &gateway, &["space", "stop", "lab", matter]);
    assert!(!ok && said.contains("no such question"), "{said}");
    let after = kept(home, &gateway, "lab");
    assert_eq!(after.len(), lab.len() + 1);
    assert!(alone(home, &gateway).status.success());
    assert_eq!(count(&seen, "space_opinion"), 4);
    let (ok, said) = told(home, &gateway, &["space", "forget", "lab", matter]);
    assert!(!ok && said.contains("another space"), "{said}");

    // A space that rests takes up nothing until it is started again.
    questions(
        home,
        "lab",
        &json!([{"id":"cut","question":"What if we cut it?",
            "evidence":[{"id":"contract","text":FEE},{"id":"load","text":LOAD}]}]),
    );
    assert!(told(home, &gateway, &["space", "stop", "lab"]).0);
    assert!(alone(home, &gateway).status.success());
    assert_eq!(count(&seen, "space_opinion"), 4);
    assert!(told(home, &gateway, &["space", "start", "lab"]).0);
    assert!(alone(home, &gateway).status.success());
    assert_eq!(count(&seen, "space_opinion"), 6);

    // One that was forgotten is over, and its ID stays taken.
    assert!(told(home, &gateway, &["space", "forget", "lab"]).0);
    let (ok, why) = told(home, &gateway, &["space", "start", "lab"]);
    assert!(!ok && why.contains("forgotten"), "{why}");
    let left = kept(home, &gateway, "lab");
    let text = json!(left).to_string();
    assert!(!text.contains("What if we cut it?"), "{text}");
    assert!(alone(home, &gateway).status.success());
    assert_eq!(count(&seen, "space_opinion"), 6);
}

#[test]
fn two_lives_keep_their_days_and_their_switches_apart() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let core = "core:
  engines: {required: [lachesis], optional: [clotho]}
  spaces:
    - {id: harbor, reality: fiction, protocol: turns, missed_time: once}
    - {id: island, reality: fiction, protocol: turns, missed_time: once}
";
    product(home, core);
    // Their day is over and nobody ran it, which takes no model to record.
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    let hour = 3_600_000;
    let begin = (now.unwrap().as_millis() as u64 - 10 * hour) / 60_000 * 60_000;
    let minute = |at: u64| at / 60_000 % 1440;
    let life = |place: &str| {
        let person = |id: &str, name: &str| {
            json!({"id":id,"name":name,"home":place,"wakes":minute(begin),
                "sleeps":minute(begin + 9 * hour)})
        };
        json!({"begin":begin,"utc_offset_min":0,
            "cast":[person("mara", "Mara"), person("reed", "Reed")],
            "places":[{"id":place,"name":format!("The {place}")}]})
    };
    questions(home, "harbor", &life("pier"));
    questions(home, "island", &life("cave"));
    let (gateway, seen) = gateway();
    let output = run(home, &gateway, &[("PSYCHE_SPACES", "island=off")]);
    assert!(output.status.success(), "{output:?}");
    let harbor = kept(home, &gateway, "harbor");
    assert!(!harbor.is_empty(), "{output:?} {:?}", seen.lock().unwrap());
    assert!(kept(home, &gateway, "island").is_empty());
    assert!(
        run(home, &gateway, &[("PSYCHE_SPACES", "harbor=off")])
            .status
            .success()
    );
    let island = kept(home, &gateway, "island");
    assert!(!island.is_empty());
    assert_eq!(kept(home, &gateway, "harbor"), harbor);
    assert!(!json!(harbor).to_string().contains("cave"));
    assert!(!json!(island).to_string().contains("pier"));
    for (id, rows) in [("harbor", harbor), ("island", island)] {
        assert!(
            rows.iter().all(|row| row["body"]["space"] == id),
            "{rows:?}"
        );
    }
}

/// Ends with the test, also if that fails.
struct Runner(std::process::Child);

impl Drop for Runner {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The runner of a machine without a window: it takes up a question that is added later, and the
/// village lives on.
#[test]
fn what_is_always_on_takes_up_new_questions_and_runs_the_village() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let core = "core:
  engines: {required: [lachesis], optional: [clotho]}
  spaces:
    - {id: village, reality: fiction, protocol: turns, missed_time: once, run: always_on}
    - {id: desk, reality: real, protocol: blind_round, missed_time: each, run: always_on}
";
    product(home, core);
    let (gateway, seen) = gateway();
    // Without its people there is no village to run.
    let output = alone(home, &gateway);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("cradle.json"));
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    let hour = 3_600_000;
    let begin = (now.unwrap().as_millis() as u64 - 10 * hour) / 60_000 * 60_000;
    let minute = |at: u64| at / 60_000 % 1440;
    let person = |id: &str| {
        json!({"id":id,"name":id,"home":"pier","wakes":minute(begin),
            "sleeps":minute(begin + 9 * hour)})
    };
    let village = json!({"begin":begin,"utc_offset_min":0,
        "cast":[person("mara"), person("reed")],"places":[{"id":"pier","name":"The pier"}]});
    fs::write(home.join("cradle.json"), village.to_string()).unwrap();

    // It rests while the runner begins, and starts again while that runs.
    assert!(told(home, &gateway, &["space", "stop", "desk"]).0);
    let mut command = psyche(home, &gateway);
    command.env("PSYCHE_MODEL", "fixture");
    let _runner = Runner(command.args(["space", "run"]).spawn().unwrap());
    let until = |what: &str, holds: &dyn Fn() -> bool| {
        for _ in 0..300 {
            if holds() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        panic!("{what}");
    };
    // Nobody ran their day, and that is on record.
    until("the village does not live", &|| {
        let all = fs::read_to_string(home.join("sessions/engines.json"));
        all.is_ok_and(|all| all.contains("life_gap"))
    });
    assert_eq!(count(&seen, "space_opinion"), 0);
    questions(
        home,
        "desk",
        &json!([{"id":"move","question":"Do we leave?",
            "evidence":[{"id":"contract","text":FEE},{"id":"load","text":LOAD}]}]),
    );
    std::thread::sleep(std::time::Duration::from_secs(3));
    assert_eq!(count(&seen, "space_opinion"), 0);
    assert!(told(home, &gateway, &["space", "start", "desk"]).0);
    until("nobody took up the question", &|| {
        count(&seen, "space_opinion") == 2
    });
}
