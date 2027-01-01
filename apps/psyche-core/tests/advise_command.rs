// SPDX-License-Identifier: AGPL-3.0-only
//! `psyche advise` against a local model: the first room about real work, with the village off.
#[allow(dead_code)]
mod support;

use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    process::{Command, Output},
    sync::{Arc, Mutex},
};

const FEE: &str = "Cancelling before the 14th costs a fee of 300 euros.";
const LOAD: &str = "The old server answered 40 requests a second last week.";

/// A local model for private requests. [`support::Gateway`] refuses those.
struct Gateway {
    url: String,
    seen: Arc<Mutex<Vec<Value>>>,
}

impl Gateway {
    fn base_url(&self) -> &str {
        &self.url
    }
    fn requests(&self) -> Vec<Value> {
        self.seen.lock().unwrap().clone()
    }
}

/// Answers every kind of request with a point about the first evidence it was shown.
fn gateway(tokens: impl Fn(&str) -> u64 + Send + 'static) -> Gateway {
    broken_gateway(0, tokens)
}

/// The same after it did not know the model for the first `unknown` requests.
fn broken_gateway(unknown: usize, tokens: impl Fn(&str) -> u64 + Send + 'static) -> Gateway {
    let server = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let url = format!("http://{}/v1", server.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(vec![]));
    let requests = seen.clone();
    std::thread::spawn(move || {
        for stream in server.incoming() {
            let mut stream = stream.unwrap();
            let request = received(&mut stream);
            let count = {
                let mut requests = requests.lock().unwrap();
                requests.push(request.clone());
                requests.len()
            };
            if count <= unknown {
                let body = json!({"error":{"code":"model_not_found","message":"no such model"}});
                let body = body.to_string();
                let _ = write!(
                    stream,
                    "HTTP/1.1 404 Not Found\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
                continue;
            }
            let name = request["text"]["format"]["name"].as_str().unwrap();
            let input = input(&request);
            let first = &input["evidence"][0];
            let point =
                json!({"claim":"It matters.","evidence":[first["id"]],"quote":first["text"]});
            let made_up =
                json!({"claim":"Everyone agrees.","evidence":["poll"],"quote":"nine of ten"});
            let mut answer = json!({"answer":"Leave on the 15th.","points":[point, made_up],
                "conditions":[],"disputes":[],"unknowns":[]});
            if name == "space_opinion" {
                answer.as_object_mut().unwrap().remove("disputes");
            }
            let event = json!({"type":"response.completed","response":{"output":[
                {"type":"message","role":"assistant",
                    "content":[{"type":"output_text","text":answer.to_string()}]}],
                // A tenth is read from the cache, a fiftieth written to it, a fifth is the answer.
                "usage":{"input_tokens":tokens(name) * 4 / 5,"output_tokens":tokens(name) / 5,
                    "input_tokens_details":{"cached_tokens":tokens(name) / 10,
                        "cache_write_tokens":tokens(name) / 50}}}});
            let body = format!("data: {event}\n\n");
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
        }
    });
    Gateway { url, seen }
}

fn received(stream: &mut TcpStream) -> Value {
    let mut input = BufReader::new(stream);
    let mut length = 0;
    for line in input.by_ref().lines() {
        let line = line.unwrap().to_ascii_lowercase();
        if line.is_empty() {
            break;
        }
        if let Some(size) = line.strip_prefix("content-length:") {
            length = size.trim().parse().unwrap();
        }
    }
    let mut bytes = vec![0; length];
    input.read_exact(&mut bytes).unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

/// The one input of a private request.
fn input(request: &Value) -> Value {
    fn find(value: &Value) -> Option<Value> {
        match value {
            Value::String(text) => serde_json::from_str::<Value>(text)
                .ok()
                .filter(|input| input["evidence"].is_array()),
            Value::Array(items) => items.iter().find_map(find),
            Value::Object(fields) => fields.values().find_map(find),
            _ => None,
        }
    }
    find(&request["input"]).unwrap()
}

fn psyche(home: &Path, gateway: &Gateway) -> Command {
    let mut command = support::binary();
    command
        .current_dir(home)
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", home)
        .env("PSYCHE_HOME", home)
        .env("PSYCHE_FORMAT", "openai-responses")
        .env("PSYCHE_MODEL", "fixture")
        .env("PSYCHE_WORLD", "off")
        .env("ICARUS_BASE_URL", gateway.base_url())
        .env("ICARUS_API_KEY", "local");
    command
}

/// The kinds of tokens as [`gateway`] splits this sum. The time has to be there too.
fn itemized(spent: &Value, tokens: u64) {
    let parts = [
        ("tokens", tokens),
        ("input", tokens * 17 / 25),
        ("cached_read", tokens / 10),
        ("cache_write", tokens / 50),
        ("output", tokens / 5),
    ];
    for (name, count) in parts {
        assert_eq!(spent[name], count, "{name} in {spent}");
    }
    assert!(spent["elapsed_ms"].is_u64(), "{spent}");
}

fn question(home: &Path) {
    let file = json!({"id":"move","question":"Do we leave the old server?",
        "evidence":[{"id":"contract","text":FEE},{"id":"load","text":LOAD}]});
    fs::write(home.join("question.json"), file.to_string()).unwrap();
}

fn told(output: &Output) -> Vec<Value> {
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stdout.clone()).unwrap();
    let lines = text.lines().map(serde_json::from_str);
    lines.collect::<Result<_, _>>().unwrap()
}

#[test]
fn the_room_advises_with_the_village_off_and_forgets_on_request() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    question(home);
    // A village that is off is not even read.
    fs::write(home.join("cradle.json"), "not a village").unwrap();
    let gateway = gateway(|_| 100);
    let ask = || {
        let mut command = psyche(home, &gateway);
        command.args(["advise", "question.json"]).output().unwrap()
    };
    let [first] = told(&ask()).try_into().unwrap();
    assert_eq!(first["standing"], "proposal");
    assert_eq!(first["advice"]["answer"], "Leave on the 15th.");
    let grounded = &first["advice"]["points"];
    assert_eq!(
        (&grounded[0]["grounded"], &grounded[1]["grounded"]),
        (&json!(true), &json!(false))
    );
    assert_eq!(first["spent"]["calls"], 3);
    assert_eq!(first["spent"]["cost_micros"], Value::Null);
    itemized(&first["spent"], 300);

    let asked = gateway.requests();
    let shown = |request: &Value, text: &str| request.to_string().contains(text);
    for request in &asked[..2] {
        assert_ne!(shown(request, FEE), shown(request, LOAD), "each their own");
        assert!(request["tools"].as_array().is_none_or(Vec::is_empty));
    }
    assert!(shown(&asked[2], FEE) && shown(&asked[2], LOAD));
    let all = serde_json::to_string(&asked).unwrap().to_lowercase();
    for village in [
        "village",
        "courtyard",
        "seven doors",
        "fiction",
        "cradle",
        "clotho",
    ] {
        assert!(!all.contains(village), "{village}");
    }

    // The same question again finds its advice and costs nothing.
    let [again] = told(&ask()).try_into().unwrap();
    assert_eq!(again["advice"], first["advice"]);
    assert_eq!(again["spent"]["calls"], 0);
    assert_eq!(again["spent"]["input"], Value::Null);

    let records = || fs::read_to_string(home.join("sessions/engines.json")).unwrap();
    assert!(records().contains("Leave on the 15th."));
    let matter = first["matter"].as_str().unwrap();
    let forgotten = psyche(home, &gateway)
        .args(["advise", "forget", matter])
        .output()
        .unwrap();
    assert_eq!(told(&forgotten)[0]["withdrawn"], true);
    assert!(!records().contains("Leave on the 15th.") && !records().contains(FEE));
    let forget = |matter: &str| {
        let mut command = psyche(home, &gateway);
        command.env("PSYCHE_ADVISORY", "off");
        command.args(["advise", "forget", matter]).output().unwrap()
    };
    assert!(
        forget(matter).status.success(),
        "again, with the room closed"
    );
    let short = forget("move");
    assert!(!short.status.success() && short.stdout.is_empty());
    assert!(String::from_utf8_lossy(&short.stderr).contains("no such question"));
    // Nobody writes withdrawn advice a second time.
    let output = ask();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("withdrawn"));
    assert_eq!(gateway.requests().len(), 3);
}

#[test]
fn a_question_that_failed_is_asked_anew_and_its_usage_is_listed() {
    for forget in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        question(home);
        // Three tries of the first step fail for good.
        let gateway = broken_gateway(3, |_| 100);
        let run = |args: &[&str]| psyche(home, &gateway).args(args).output().unwrap();
        let failed = run(&["advise", "question.json"]);
        assert!(!failed.status.success());
        let why = String::from_utf8(failed.stderr).unwrap();
        assert!(
            why.contains("gave no usable answer. Run this again"),
            "{why}"
        );
        assert_eq!(gateway.requests().len(), 3);

        let records = || fs::read_to_string(home.join("sessions/engines.json")).unwrap();
        if forget {
            let kept = records();
            let (_, rest) = kept.split_once("\"move-").unwrap();
            let matter = format!("move-{}", rest.split(['/', '"']).next().unwrap());
            assert!(run(&["advise", "forget", &matter]).status.success());
        }
        let [told_now] = told(&run(&["advise", "question.json"])).try_into().unwrap();
        assert_eq!(told_now["advice"]["answer"], "Leave on the 15th.");
        let matter = told_now["matter"].as_str().unwrap();
        assert!(matter.ends_with("~2"), "{matter}");
        // That advice is kept like any other.
        let [again] = told(&run(&["advise", "question.json"])).try_into().unwrap();
        assert_eq!(again["advice"], told_now["advice"]);
        assert_eq!(gateway.requests().len(), 6);

        // Every call of the room is in the list of all usage.
        let rows = told(&run(&["cache", "--jsonl"]));
        let rows = rows.iter().filter(|row| row["engine"] == "space/advisory");
        assert_eq!(rows.clone().count(), 6);
        let sum: u64 = rows.filter_map(|row| row["output"].as_u64()).sum();
        assert_eq!(sum, 60);

        // The name of any attempt withdraws the question.
        assert!(run(&["advise", "forget", matter]).status.success());
        assert!(!records().contains("Leave on the 15th.") && !records().contains(FEE));
        let gone = run(&["advise", "question.json"]);
        assert!(String::from_utf8_lossy(&gone.stderr).contains("withdrawn"));
        assert_eq!(gateway.requests().len(), 6);
    }
}

#[test]
fn a_question_on_shared_evidence_is_asked_and_a_switch_closes_the_room() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let gateway = gateway(|_| 100);
    let ask = |file: Value, switch: &str| {
        fs::write(home.join("question.json"), file.to_string()).unwrap();
        let mut command = psyche(home, &gateway);
        command.env("PSYCHE_ADVISORY", switch);
        let output = command.args(["advise", "question.json"]).output().unwrap();
        if output.status.success() {
            return String::from_utf8(output.stdout).unwrap();
        }
        assert!(output.stdout.is_empty());
        String::from_utf8(output.stderr).unwrap()
    };
    let one = json!({"id":"move","question":"Go?","evidence":[{"id":"contract","text":FEE}]});
    assert!(ask(one.clone(), "on").contains("Leave on the 15th."));
    let asked = gateway.requests().len();
    assert!(ask(one.clone(), "off").contains("switched off"));
    // Neither could be named to `advise forget`.
    for id in ["", "-move"] {
        let mut unnamed = one.clone();
        unnamed["id"] = json!(id);
        assert!(ask(unnamed, "on").contains("cannot be empty or start with a dash"));
    }
    let mut wrong = one;
    wrong["evidence"][0]["to"] = json!(["nobody"]);
    assert!(ask(wrong, "on").contains("invalid question"));
    assert_eq!(gateway.requests().len(), asked);
}

#[test]
fn a_comparison_gives_one_model_the_cost_of_the_room_and_leaves_nothing_behind() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let case = |id: &str| {
        json!({"id":id,"question":"Do we leave the old server?",
            "evidence":[{"id":"contract","text":FEE},{"id":"load","text":LOAD}],
            "expect":[{"id":"fee","any":["300 euros"]},{"id":"load","any":["40 requests"]}]})
    };
    fs::write(
        home.join("cases.json"),
        json!([case("a"), case("b")]).to_string(),
    )
    .unwrap();
    // The room costs 300 in three calls. One model gets there with the second.
    let gateway = gateway(|name| if name == "space_alone" { 150 } else { 100 });
    let compare = |limit: &str| {
        psyche(home, &gateway)
            .args(["advise", "pair", "cases.json", "--max-calls", limit])
            .output()
            .unwrap()
    };
    let output = compare("10");
    let [a, b, sum] = told(&output).try_into().unwrap();
    assert_eq!(
        (&a["comparable"], &sum["comparable"]),
        (&json!(true), &json!(2))
    );
    assert_eq!((&a["case"], &b["case"]), (&json!("a"), &json!("b")));
    for side in ["room", "alone"] {
        itemized(&a[side]["spent"], 300);
        itemized(&sum[side], 600);
        assert_eq!(a[side]["score"]["missed"], json!(["load"]), "{side}");
        assert_eq!(a[side]["score"]["ungrounded"], 1, "{side}");
        assert_eq!(
            (&sum[side]["missed"], &sum[side]["unanswered"]),
            (&json!(2), &json!(0))
        );
    }
    itemized(&sum["spent"], 1200);
    assert_eq!(
        (&sum["room"]["calls"], &sum["alone"]["calls"]),
        (&json!(6), &json!(4))
    );
    assert_eq!(
        (&sum["model"], &sum["expected"]),
        (&json!("fixture"), &json!(4))
    );
    let requests = gateway.requests();
    assert_eq!(requests.len(), 10);
    // The second time it improves its own answer with all of the evidence.
    let own = input(&requests[4]);
    assert_eq!(own["draft"]["answer"], "Leave on the 15th.");
    assert_eq!(own["evidence"].as_array().unwrap().len(), 2);
    assert!(!home.join("sessions").exists());

    // Not one call more than allowed, also in the middle of a round.
    for (limit, sent) in [("4", 14), ("1", 15)] {
        let stopped = compare(limit);
        assert!(!stopped.status.success());
        let why = format!("limit of {limit} calls");
        assert!(String::from_utf8_lossy(&stopped.stderr).contains(&why));
        assert_eq!(gateway.requests().len(), sent);
    }
    // The room would pay for a repeated case only once.
    fs::write(
        home.join("cases.json"),
        json!([case("a"), case("a")]).to_string(),
    )
    .unwrap();
    assert!(String::from_utf8_lossy(&compare("10").stderr).contains("the same id"));
    assert_eq!(gateway.requests().len(), 15);
}

#[test]
fn a_case_in_which_one_side_costs_far_more_is_shown_but_not_counted() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let case = json!([{"id":"a","question":"Do we leave the old server?",
        "evidence":[{"id":"contract","text":FEE},{"id":"load","text":LOAD}],
        "expect":[{"id":"load","any":["40 requests"]}]}]);
    fs::write(home.join("cases.json"), case.to_string()).unwrap();
    let gateway = gateway(|name| if name == "space_alone" { 900 } else { 100 });
    let mut command = psyche(home, &gateway);
    let output = command.args(["advise", "pair", "cases.json"]).output();
    let [case, sum] = told(&output.unwrap()).try_into().unwrap();
    assert_eq!(case["alone_cost_share"], 3.0);
    assert_eq!(case["comparable"], false);
    assert_eq!(case["alone"]["spent"]["calls"], 1);
    assert_eq!(
        (&sum["comparable"], &sum["expected"]),
        (&json!(0), &json!(0))
    );
    assert_eq!(sum["alone"]["missed"], 0);
    assert_eq!(sum["alone"]["tokens"], 0);
    // What the whole run cost is told apart from what counts.
    assert_eq!(
        (&sum["spent"]["calls"], &sum["spent"]["tokens"]),
        (&json!(4), &json!(1200))
    );
}
