// SPDX-License-Identifier: AGPL-3.0-only
//! Work that the agent promised. Once it is due, a turn of the agent does it.
use super::*;

const PROMISED: &str = "1분 뒤에 빌드 결과를 확인해서 알려드리겠습니다.";
const REMINDER: &str = "1분 뒤에 빌드 결과를 확인하시라고 알려드리겠습니다.";
const DUE: &str = "A promise of yours is due now";
/// Longer than the promises above take on a real clock.
const SOON: Duration = Duration::from_secs(80);
/// More than the minute they are made for, in the milliseconds that [`Work::skip`] takes.
const MINUTE: u64 = 62_000;
const LIMIT: Duration = Duration::from_secs(20);

fn says(text: &str) -> Reply {
    Reply::Raw(message(&json!({
        "type":"message","role":"assistant","content":[{"type":"output_text","text":text}]
    })))
}

fn calls(tool: &str, arguments: &Value) -> Reply {
    Reply::Raw(message(&json!({
        "type":"function_call","call_id":"look","name":tool,"arguments":arguments.to_string()
    })))
}

/// An agent that answers the first request with `promise`. In a turn for promised
/// work it makes the call `work` and then says what came back.
fn agent(promise: &'static str, work: impl Fn() -> Reply + Send + 'static) -> MockGateway {
    MockGateway::answering(move |request| {
        let body = &request.body;
        if body["text"]["format"]["type"] == "json_schema" {
            return match reading(body) {
                true => read_as(body, |_| None),
                false => says("{}"),
            };
        }
        let input = body["input"].as_array().unwrap();
        let Some(at) = input
            .iter()
            .rposition(|item| item.to_string().contains(DUE))
        else {
            let asked = input.last().unwrap().to_string();
            return says(if asked.contains("빌드") {
                promise
            } else {
                "네."
            });
        };
        let result = input[at..]
            .iter()
            .find(|i| i["type"] == "function_call_output");
        match result {
            Some(result) => {
                let green = result.to_string().contains("green 4711");
                says(if green {
                    "빌드 4711 통과"
                } else {
                    "확인 실패"
                })
            }
            None => work(),
        }
    })
}

struct Work {
    root: tempfile::TempDir,
    gateway: MockGateway,
}

impl Work {
    fn new(gateway: MockGateway) -> Self {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("work")).unwrap();
        std::fs::write(root.path().join("work/build.txt"), "green 4711\n").unwrap();
        Self { root, gateway }
    }

    fn open(&self, session: &str) -> Rpc {
        let mut command = command_to(self.root.path(), &self.gateway.base_url());
        command.env("PSYCHE_HOME", self.root.path().join("home"));
        command.env("PSYCHE_TEST_SKIP", self.root.path().join("skip"));
        Rpc::open(command, session)
    }

    /// Moves the clock of every conversation here, also of one that is open.
    fn skip(&self, ms: u64) {
        let new = self.root.path().join("skip.new");
        std::fs::write(&new, ms.to_string()).unwrap();
        std::fs::rename(new, self.root.path().join("skip")).unwrap();
        // A release build has only the real clock.
        if !cfg!(debug_assertions) {
            std::thread::sleep(Duration::from_millis(ms));
        }
    }

    /// A conversation in which the agent has just promised it.
    fn promised(&self) -> (Rpc, Value) {
        let mut rpc = self.open("desk");
        rpc.say("빌드 좀 봐 줘");
        let booked = rpc.wait("promise_booked");
        (rpc, booked)
    }

    /// Requests to the model for the conversation itself.
    fn turns(&self) -> usize {
        let requests = self.gateway.requests();
        let private = |body: &Value| body["text"]["format"]["type"] == "json_schema";
        requests.iter().filter(|r| !private(&r.body)).count()
    }

    /// How many requests to the model belong to a turn for promised work.
    fn worked(&self) -> usize {
        let requests = self.gateway.requests();
        let due = |body: &Value| {
            body["text"]["format"]["type"] != "json_schema" && body.to_string().contains(DUE)
        };
        requests.iter().filter(|r| due(&r.body)).count()
    }
}

fn look() -> Reply {
    calls("read", &json!({"path":"build.txt"}))
}

fn started(rpc: &mut Rpc, limit: Duration) -> Option<Value> {
    rpc.until(|e| e["type"] == "promise_started", limit)
}

/// The one test that waits for the real minute. The others move the clock.
#[test]
fn promised_work_starts_one_turn_that_looks_and_reports() {
    let desk = Work::new(agent(PROMISED, look));
    let (mut rpc, booked) = desk.promised();
    assert_eq!(booked["arrives"], "conversation");
    let start = started(&mut rpc, SOON).expect("a turn");
    assert!(
        start["text"].as_str().unwrap().contains("빌드 결과"),
        "{start}"
    );
    let accepted = rpc.wait("accepted");
    assert_eq!(accepted["id"], 0);
    let tool = rpc.wait("tool_started");
    assert_eq!(
        (&tool["tool"], &tool["run"]),
        (&"read".into(), &accepted["run"])
    );
    let done = rpc.wait("done");
    assert_eq!(
        (&done["answer"], &done["run"]),
        (&"빌드 4711 통과".into(), &accepted["run"])
    );
    // What the agent was told names the work and the request behind it.
    let requests = desk.gateway.requests();
    let told = requests
        .iter()
        .map(|r| r.body.to_string())
        .find(|body| body.contains(DUE))
        .unwrap();
    assert!(told.contains("it is due now"), "{told}");

    // The next turn owes nothing, and no other conversation does it again.
    rpc.say("고마워");
    assert!(started(&mut rpc, Duration::from_secs(3)).is_none());
    assert!(rpc.silent("report"));
    assert_eq!(rpc.ask(json!({"type":"contacts"}))["promised"], 0);
    rpc.close();
    let mut later = desk.open("later");
    assert!(started(&mut later, Duration::from_secs(3)).is_none());
    later.close();
}

#[test]
fn a_reminder_is_passed_on_and_starts_no_turn() {
    let desk = Work::new(agent(REMINDER, look));
    let (mut rpc, _) = desk.promised();
    desk.skip(MINUTE);
    let report = rpc
        .until(|e| e["type"] == "report", LIMIT)
        .expect("a report");
    assert!(
        report["text"].as_str().unwrap().contains("빌드 결과"),
        "{report}"
    );
    assert!(started(&mut rpc, Duration::from_secs(2)).is_none());
    assert_eq!((desk.worked(), desk.turns()), (0, 1));
    rpc.close();
}

#[test]
fn work_called_off_in_words_starts_nothing() {
    let desk = Work::new(agent(PROMISED, look));
    let (mut rpc, _) = desk.promised();
    rpc.say("Cancel that");
    assert_eq!(rpc.ask(json!({"type":"contacts"}))["promised"], 0);
    // In the tests around this one a turn starts at once after this.
    desk.skip(MINUTE);
    assert!(started(&mut rpc, Duration::from_secs(5)).is_none());
    assert_eq!(desk.worked(), 0);
    rpc.close();
}

#[test]
fn the_next_conversation_does_the_work_of_a_closed_one() {
    let desk = Work::new(agent(PROMISED, look));
    let (rpc, _) = desk.promised();
    rpc.close();
    assert_eq!(desk.worked(), 0);
    desk.skip(MINUTE);
    // Two open at once, and one of them does it.
    let (mut one, mut two) = (desk.open("one"), desk.open("two"));
    let mut found = 0;
    let end = Instant::now() + LIMIT;
    while found == 0 && Instant::now() < end {
        for rpc in [&mut one, &mut two] {
            let done = rpc.until(|e| e["type"] == "done", Duration::from_millis(200));
            found += usize::from(done.is_some_and(|e| e["answer"] == "빌드 4711 통과"));
        }
    }
    assert_eq!(found, 1);
    for rpc in [&mut one, &mut two] {
        assert!(
            rpc.until(|e| e["type"] == "done", Duration::from_secs(3))
                .is_none()
        );
    }
    assert_eq!(desk.worked(), 2);
    one.close();
    two.close();
}

/// The program dies after the work began. `then` is the session that opens next.
fn cut_off(then: &str) -> (Work, Rpc) {
    let desk = Work::new(agent(PROMISED, || {
        calls(
            "shell",
            &json!({"command":"echo sent >> sent.txt; sleep 20; echo green 4711"}),
        )
    }));
    let (mut rpc, _) = desk.promised();
    desk.skip(MINUTE);
    assert!(started(&mut rpc, LIMIT).is_some());
    let sent = desk.root.path().join("work/sent.txt");
    let end = Instant::now() + LIMIT;
    while !sent.exists() {
        assert!(Instant::now() < end, "{:?}", rpc.early);
        if let Some(asked) = rpc.until(|e| e["type"] == "permission", Duration::from_millis(50)) {
            let mut allow = json!({"type":"decision","allow":true});
            for name in ["run", "act", "revision", "permission"] {
                allow[name] = asked[name].clone();
            }
            rpc.ask(allow);
        }
    }
    drop(rpc);
    let rpc = desk.open(then);
    (desk, rpc)
}

fn sent(desk: &Work) -> String {
    std::fs::read_to_string(desk.root.path().join("work/sent.txt")).unwrap()
}

#[test]
fn work_that_was_cut_off_is_told_elsewhere_and_not_repeated() {
    let (desk, mut rpc) = cut_off("other");
    let report = rpc.wait("report");
    let text = report["text"].as_str().unwrap();
    assert!(text.contains("nobody can tell how far it came"), "{text}");
    assert!(started(&mut rpc, Duration::from_secs(5)).is_none());
    assert!(rpc.silent("report"));
    assert_eq!(sent(&desk), "sent\n");
    rpc.close();
}

#[test]
fn work_that_was_cut_off_goes_on_in_its_own_conversation_and_is_not_repeated() {
    let (desk, mut rpc) = cut_off("desk");
    // The turn goes on from its journal. The call has no receipt, so the agent
    // learns that its outcome is unknown.
    assert_eq!(rpc.wait("tool_ended")["outcome"], "unknown");
    let done = rpc.wait("done");
    assert_eq!(done["answer"], "확인 실패", "{done}");
    assert!(started(&mut rpc, Duration::from_secs(5)).is_none());
    assert!(rpc.silent("report"));
    assert_eq!(sent(&desk), "sent\n");
}
