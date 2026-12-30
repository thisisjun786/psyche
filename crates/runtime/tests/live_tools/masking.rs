// SPDX-License-Identifier: AGPL-3.0-only
//! Text never keeps a call from running. A malformed or withheld call is
//! refused with a reason, however often it repeats, and the turn goes on.
use super::*;
use serde_json::{Value, json};
use std::sync::Mutex;

const HIDDEN: &str = "invented private-782";
const WITHHELD: &str = psys_record::MASKED_ARGUMENTS;
const MALFORMED: &str = r#"{"name":"#;

type Turn = Vec<(&'static str, String)>;

/// Propose each batch in turn, then finish.
struct Replies {
    format: Format,
    turns: Vec<Turn>,
    requests: Mutex<Vec<Wire>>,
}

struct Stream(std::vec::IntoIter<Piece>);

impl Answering for Stream {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        Box::pin(async { self.0.next().map(Ok) })
    }
}

impl Model for Replies {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        self.wire_after(request, None)
    }

    fn wire_after(&self, request: &Request, prior: Option<&Receipt>) -> Result<Wire, ModelError> {
        psys_outlets::wire::wire_after(request, self.format, "stable", prior)
    }

    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        let mut requests = self.requests.lock().unwrap();
        let pieces = match self.turns.get(requests.len()) {
            Some(calls) => calls
                .iter()
                .map(|(id, args)| {
                    Piece::Block(Block::Call {
                        item_id: (self.format == Format::Responses).then(|| format!("fc_{id}")),
                        id: (*id).into(),
                        tool: "read".into(),
                        args: Json(args.clone()),
                    })
                })
                .chain([Piece::End(Stop::Calls)])
                .collect(),
            None => vec![Piece::Text("finished".into()), Piece::End(Stop::Done)],
        };
        requests.push(wire.clone());
        Box::pin(async { Ok(Box::new(Stream(pieces.into_iter())) as Box<dyn Answering>) })
    }
}

struct Seen {
    end: EventKind,
    outcomes: Vec<(String, Outcome)>,
    launched: Vec<String>,
    requests: Vec<Wire>,
    journal: String,
}

/// Records the arguments of each worker instead of expecting one fixed call.
struct Recorder {
    hands: Hands,
    args: Mutex<Vec<String>>,
}

impl Tools for Recorder {
    fn launch(&self, begun: Begun) -> BoxFuture<'_, Result<Box<dyn Pending>, String>> {
        self.args.lock().unwrap().push(begun.call().args.clone());
        let waiting = Waiting {
            journal: self.hands.journal.clone(),
            counts: self.hands.counts.clone(),
            begun,
        };
        Box::pin(async { Ok(Box::new(waiting) as Box<dyn Pending>) })
    }

    fn reopen<'a>(&'a self, identity: &'a Identity) -> BoxFuture<'a, Reopened> {
        self.hands.reopen(identity)
    }

    fn check<'a>(&'a self, gone: Gone<'a>) -> BoxFuture<'a, Effect> {
        self.hands.check(gone)
    }
}

async fn converse(path: &Path, format: Format, turns: Vec<Turn>, how: How) -> Seen {
    let script = Replies {
        format,
        turns,
        requests: Mutex::default(),
    };
    let (mut parts, model, counts) = fixture(path, script, false);
    let recorder = Arc::new(Recorder {
        hands: Hands {
            journal: path.to_owned(),
            counts,
        },
        args: Mutex::default(),
    });
    parts.hands = Some(recorder.clone());
    parts.hidden.push(HIDDEN.into());
    let mut settings = opening("read");
    settings.format = format;
    settings.grant.limits.turns = 6;
    // Instructions and memory quote commands, dates and short codes.
    settings.tail = "Before a commit, run:\nnpm run build\nLast release: 2026-12-24\n4417".into();
    let first = (how == How::Create).then(|| ("go".into(), Delivery::Immediate));
    let live = Icarus::new(parts)
        .open(key(), settings, how, first)
        .await
        .unwrap();
    let mut events = live.events();
    let mut outcomes = Vec::new();
    let end = timeout(Duration::from_secs(5), async {
        loop {
            match next_action(&mut events).await {
                EventKind::ToolEnded { call_id, how } => outcomes.push((call_id, how)),
                EventKind::ToolStarted { .. } => {}
                end @ EventKind::Ended { .. } => break end,
                other => panic!("unexpected event {other:?}"),
            }
        }
    })
    .await
    .expect("the turn stalled");
    live.close().await.unwrap();
    Seen {
        end,
        outcomes,
        launched: recorder.args.lock().unwrap().clone(),
        requests: std::mem::take(&mut *model.requests.lock().unwrap()),
        journal: fs::read_to_string(path).unwrap(),
    }
}

fn finished() -> EventKind {
    EventKind::Ended {
        why: "Answer".into(),
        answer: Some("finished".into()),
    }
}

/// The text the model reads for each settled call.
fn results(format: Format, request: &Wire) -> Vec<String> {
    let body: Value = serde_json::from_slice(&request.bytes).unwrap();
    let text = |value: &Value| value.as_str().unwrap().to_owned();
    match format {
        Format::Messages => body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|message| message["content"].as_array())
            .flatten()
            .filter(|block| block["type"] == "tool_result")
            .map(|block| text(&block["content"]))
            .collect(),
        Format::Responses => body["input"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|item| item["type"] == "function_call_output")
            .map(|item| text(&item["output"]))
            .collect(),
    }
}

#[tokio::test]
async fn code_commands_and_remembered_text_run_exactly_as_proposed() {
    let texts = [
        "use std::pin::Pin;",
        "max_token: 4096",
        "pin: 13",
        "password: string",
        "password: z.string().min(8)",
        "\"비밀번호는 8자 이상\"",
        ".sk-fading-circle",
        "postgres:postgres@localhost",
        "ssh://git@github.com/thisisjun786/psyche.git",
        "pageToken",
        "'input-otp': '^1.2.4'",
        "password=spring882",
        HIDDEN,
        "npm run build",
        "2026-12-24",
        "4417",
    ];
    for format in [Format::Messages, Format::Responses] {
        let mut args: Vec<_> = texts
            .iter()
            .map(|text| json!({"name":"sample","nested":[{ "text": text }]}).to_string())
            .collect();
        // Spelling and duplicate keys survive too.
        args.push(r#"{ "name":"pass\u0077ord=spring882", "name":"sample" }"#.into());
        let turns = args.iter().map(|args| vec![("call", args.clone())]);
        for turns in turns.collect::<Vec<_>>().chunks(5) {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("chat");
            let expected: Vec<_> = turns.iter().map(|calls| calls[0].1.clone()).collect();
            let seen = converse(&path, format, turns.to_vec(), How::Create).await;
            assert_eq!(seen.end, finished());
            assert_eq!(seen.launched, expected);
            assert!(seen.outcomes.iter().all(|(_, how)| *how == Outcome::Done));
            assert!(!seen.journal.contains("_psyche_masked"));
        }
    }
}

#[tokio::test]
async fn repeated_refusals_explain_themselves_until_the_call_is_fixed() {
    for format in [Format::Messages, Format::Responses] {
        for (bad, cause) in [
            (MALFORMED, "invalid argument JSON"),
            (WITHHELD, "withheld arguments"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let refused = || vec![("bad", bad.to_owned())];
            let mut turns = vec![refused(), refused(), refused()];
            // A sibling in the same answer still runs.
            turns.push(vec![("bad", bad.into()), ("fixed", ARGS.into())]);
            let path = dir.path().join("chat");
            let seen = converse(&path, format, turns, How::Create).await;
            assert_eq!(seen.end, finished());
            assert_eq!(seen.launched, [ARGS]);
            let how: Vec<_> = seen.outcomes.iter().map(|(_, how)| *how).collect();
            assert_eq!(how[..4], [Outcome::Blocked; 4]);
            assert_eq!(how[4..], [Outcome::Done]);
            let results = results(format, seen.requests.last().unwrap());
            assert_eq!(results.len(), 5);
            for reason in &results[..4] {
                assert!(
                    reason.contains(cause) && reason.contains("retry"),
                    "{reason}"
                );
            }
            assert!(results[4].contains("sample data"));
            for pair in seen.requests.windows(2) {
                assert!(pair[0].is_continued_by(&pair[1]));
            }
        }
    }
}

#[tokio::test]
async fn only_the_turn_budget_ends_endless_refusals() {
    let dir = tempfile::tempdir().unwrap();
    let turns = vec![vec![("bad", MALFORMED.to_owned())]; 10];
    let path = dir.path().join("chat");
    let seen = converse(&path, Format::Messages, turns, How::Create).await;
    assert!(matches!(seen.end, EventKind::Ended { why, answer: None } if why == "Limit"));
    assert_eq!(seen.requests.len(), 6);
    assert_eq!(seen.outcomes.len(), 6);
    assert!(seen.launched.is_empty());
}

#[tokio::test]
async fn a_withheld_call_stays_refused_after_a_crash_before_its_decision() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chat");
    let turns = vec![vec![("bad", WITHHELD.to_owned())]];
    let seen = converse(&path, Format::Messages, turns, How::Create).await;
    let called = renew::through(&seen.journal, "called");
    assert!(called.contains("_psyche_masked") && !called.contains("tool_result"));
    let cut = dir.path().join("cut");
    fs::write(&cut, called).unwrap();
    let resumed = converse(&cut, Format::Messages, vec![], How::Resume).await;
    assert_eq!(resumed.end, finished());
    assert_eq!(resumed.outcomes, [("bad".into(), Outcome::Blocked)]);
    assert!(resumed.launched.is_empty());
}

#[tokio::test]
async fn ambiguous_schema_fails_closed_before_the_first_send() {
    let dir = tempfile::tempdir().unwrap();
    let script = Replies {
        format: Format::Messages,
        turns: vec![],
        requests: Mutex::default(),
    };
    let (parts, model, counts) = fixture(&dir.path().join("chat"), script, false);
    let mut settings = opening("read");
    // Distinct source keys decode to the same key. The checker cannot
    // validate a lossless view of this schema, even with no secrets in it.
    settings.tools[0].schema = Json(r#"{"type":"object","t\u0079pe":"object"}"#.into());
    let live = Icarus::new(parts)
        .open(
            key(),
            settings,
            How::Create,
            Some(("go".into(), Delivery::Immediate)),
        )
        .await
        .unwrap();
    let mut events = live.events();
    loop {
        match events.recv().await.unwrap().kind {
            EventKind::Unread { .. } => {}
            EventKind::Ended { why, answer } => {
                assert_eq!(why, "LocalPolicyBlock");
                assert!(answer.is_none());
                break;
            }
            event => panic!("unexpected event {event:?}"),
        }
    }
    assert!(live.health().cause().is_none());
    live.close().await.unwrap();
    assert!(model.requests.lock().unwrap().is_empty());
    assert_eq!(counts.launches.load(SeqCst), 0);
}
