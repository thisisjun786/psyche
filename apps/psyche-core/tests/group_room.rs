// SPDX-License-Identifier: AGPL-3.0-only
//! Three agents share a room on real work, run by the real binary. They talk one at a time by
//! name and judgment, nobody hears what only another knows, and what they came to reaches the
//! person in the open conversation, once.
#[allow(dead_code)]
mod support;

use psys_mock_gateway::{MockGateway, Reply, Request};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, Write},
    path::Path,
    process::Stdio,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const FEE: &str = "Cancelling before the 14th costs a fee of 300 euros.";
const LOAD: &str = "The old server answered 40 requests a second last week.";
const KEY: &str = "The spare key lies under the blue mat.";
const ADDRESS: &str = "psyche space desk";

/// Every kind of request with its body.
type Seen = Arc<Mutex<Vec<(String, Value)>>>;

/// Tells the news at once and finds that nobody has to speak.
fn judgment(body: &Value) -> Value {
    let asked = body["text"]["format"]["schema"]["properties"].as_object();
    let answer = |shape: &Value| {
        if let Some(options) = shape["properties"]["choice"]["enum"].as_array() {
            let now = |option: &&Value| option == &"tell it now";
            let chosen = options.iter().find(now).or(options.last());
            return json!({"choice":chosen,"confidence":0.95});
        }
        json!({"yes":0.0})
    };
    let asked = asked.unwrap().iter();
    asked
        .map(|(name, shape)| (name.clone(), answer(shape)))
        .collect()
}

fn gateway() -> (MockGateway, Seen) {
    let seen = Seen::default();
    let log = seen.clone();
    let gateway = MockGateway::answering(move |request: &Request| {
        let body = &request.body;
        let name = body["text"]["format"]["name"].as_str().unwrap_or("chat");
        let reply = match name {
            "chat" => "DONE".to_owned(),
            "space_turn" => json!({"say":"I would wait.","evidence":[],"done":false,"settles":[],"opens":[],"closes":[]}).to_string(),
            "space_advice" => json!({"answer":"Leave on the 15th.","points":[],"conditions":[],
                "disputes":[],"unknowns":["The new price"]})
            .to_string(),
            "judgment" => judgment(body).to_string(),
            "news" => json!({"say":format!("The room would leave on the 15th. See {ADDRESS}.")})
                .to_string(),
            _ => "{}".into(),
        };
        log.lock().unwrap().push((name.into(), body.clone()));
        let event = json!({"type":"response.completed","response":{"output":[
            {"type":"message","role":"assistant","content":[{"type":"output_text","text":reply}]}]}});
        Reply::Raw(format!("data: {event}\n\n"))
    });
    (gateway, seen)
}

fn product(home: &Path) {
    let folder = home.join("product");
    fs::create_dir_all(folder.join("agents")).unwrap();
    let version = env!("CARGO_PKG_VERSION");
    let core = "core:
  engines: {required: [lachesis], optional: [clotho]}
  behavior: [self_preference_and_growth]
  spaces:
    - {id: desk, reality: real, protocol: turns, missed_time: each}
";
    let head = format!("format: unstable-1\nname: harbor\nmade_for: {version}\n");
    fs::write(folder.join("product.yaml"), format!("{head}{core}")).unwrap();
    for (id, name, own) in [
        ("mara", "Mara", "Trusts tide tables"),
        ("reed", "Reed", "Doubts every forecast"),
        ("tove", "Tove", "Counts twice"),
    ] {
        let agent = format!("name: {name}\npersonality: {own}\n");
        fs::write(folder.join(format!("agents/{id}.yaml")), agent).unwrap();
    }
    fs::create_dir_all(home.join("work")).unwrap();
    fs::create_dir(home.join("spaces")).unwrap();
    let question = json!([{"id":"move","question":"Reed, do we leave the old server?",
        "evidence":[{"id":"contract","text":FEE,"to":["mara"]},
            {"id":"load","text":LOAD,"to":["reed"]},{"id":"key","text":KEY,"to":["tove"]}]}]);
    fs::write(home.join("spaces/desk.json"), question.to_string()).unwrap();
}

/// Opens a conversation until an event fits or the time is up. Returns whether one did.
fn open(
    home: &Path,
    gateway: &MockGateway,
    patience: Duration,
    fits: &dyn Fn(&Value) -> bool,
) -> bool {
    let mut child = support::binary()
        .current_dir(home.join("work"))
        .env("PSYCHE_HOME", home)
        .env("PSYCHE_PRODUCT", home.join("product"))
        .env("PSYCHE_AGENT", "mara")
        .env("PSYCHE_FORMAT", "openai-responses")
        .env("ICARUS_BASE_URL", gateway.base_url())
        .env("ICARUS_API_KEY", "local")
        .args(["rpc", "--model", "fixture"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let lines = std::io::BufReader::new(child.stdout.take().unwrap()).lines();
    let (until, mut id, mut found) = (Instant::now() + patience, 1, false);
    writeln!(stdin, r#"{{"type":"contacts","id":{id}}}"#).unwrap();
    for line in lines {
        let event: Value = serde_json::from_str(&line.unwrap()).unwrap();
        found |= fits(&event);
        if event["id"] != id {
            continue;
        }
        if found || Instant::now() > until {
            break;
        }
        id += 1;
        std::thread::sleep(Duration::from_millis(50));
        writeln!(stdin, r#"{{"type":"contacts","id":{id}}}"#).unwrap();
    }
    drop(stdin);
    child.wait().unwrap();
    found
}

#[test]
fn three_talk_in_turn_and_their_conclusion_reaches_the_person_once() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    product(home);
    let (gateway, seen) = gateway();
    let told = |event: &Value| {
        let text = event["text"].as_str().unwrap_or_default();
        event["type"] == "check_in" && text.contains(ADDRESS) && text.contains("15th")
    };
    assert!(open(home, &gateway, Duration::from_secs(60), &told));

    let asked = seen.lock().unwrap().clone();
    let of = |kind: &str| -> Vec<String> {
        let named = asked.iter().filter(|(name, _)| name == kind);
        named.map(|(_, body)| body.to_string()).collect()
    };
    // Reed was called by name. Each is heard once, and nobody has to speak again.
    let turns = of("space_turn");
    assert_eq!(turns.len(), 3, "{turns:#?}");
    assert!(turns[0].contains("Doubts every forecast"));
    // Each turn holds the evidence of its own speaker alone.
    let owners = [
        ("Trusts tide tables", FEE),
        ("Doubts every forecast", LOAD),
        ("Counts twice", KEY),
    ];
    for (own, text) in owners {
        let mine: Vec<_> = turns.iter().filter(|turn| turn.contains(own)).collect();
        assert_eq!(mine.len(), 1, "{own} speaks once");
        for (_, other) in owners {
            assert_eq!(mine[0].contains(other), other == text, "{own}: {other}");
        }
    }
    // Nor does whoever judges the order read any of it.
    let floor: Vec<_> = of("judgment")
        .into_iter()
        .filter(|one| one.contains("Which response best fits this turn?"))
        .collect();
    assert!(!floor.is_empty(), "the order was judged");
    for (_, text) in owners {
        assert!(floor.iter().all(|one| !one.contains(text)), "{text}");
    }
    // The line is written from what the room came to, as a proposal with what it left open.
    let news = of("news");
    assert!(news[0].contains("The room proposes: Leave on the 15th."));
    assert!(news[0].contains("The new price"));

    // The next conversation neither repeats the talk nor the news.
    assert!(!open(home, &gateway, Duration::from_secs(3), &told));
    let after = seen.lock().unwrap();
    let count = |kind: &str| after.iter().filter(|(name, _)| name == kind).count();
    assert_eq!((count("space_turn"), count("space_advice")), (3, 1));
    assert_eq!(count("news"), 1);
}
