// SPDX-License-Identifier: AGPL-3.0-only
//! The product as a person meets it. Only the model provider is scripted.
use psys_outlets::{
    BoxFuture,
    commit::{Claimed, Commit},
    model::{Answering, Diagnostic, Format, Model},
    wire::{affinity, wire},
};
use psys_runtime::drive::seat::FileSeat;
use psys_second_core::{Core, Failure, Settings, notebook, tide};
use psys_types::{
    At, Block, Cancel, Json, ModelError, Owner, Piece, Proposal, Receipt, Request, Step, StepKey,
    Stop, Wire,
};
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

/// Reads the bytes a provider would get and answers from them alone.
#[derive(Default)]
struct Provider {
    /// Conversation requests that could reuse the provider's cache.
    continued: Mutex<usize>,
    chats: Mutex<Vec<String>>,
    engines: Mutex<Vec<String>>,
    /// Tool calls to make before the next answer, last first.
    calls: Mutex<Vec<(&'static str, String)>>,
}

struct Pieces(std::vec::IntoIter<Piece>);
impl Answering for Pieces {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        Box::pin(async { self.0.next().map(Ok) })
    }
}

/// The `{"at": ...}` object an engine put into its request.
fn engine_input(sent: &Value) -> Value {
    fn find(value: &Value) -> Option<Value> {
        match value {
            Value::String(text) => serde_json::from_str::<Value>(text)
                .ok()
                .filter(|v| v.get("at").is_some()),
            Value::Array(all) => all.iter().find_map(find),
            Value::Object(map) => map.values().find_map(find),
            _ => None,
        }
    }
    find(&sent["messages"]).expect("an engine sends its input as JSON")
}

impl Provider {
    fn reply(&self, sent: &str) -> String {
        let body: Value = serde_json::from_str(sent).unwrap();
        let engine = [notebook::INSTRUCTIONS, tide::INSTRUCTIONS]
            .into_iter()
            .position(|instructions| sent.contains(instructions));
        if engine.is_some() {
            self.engines.lock().unwrap().push(sent.into());
        } else {
            self.chats.lock().unwrap().push(sent.into());
        }
        match engine {
            Some(0) => {
                let input = engine_input(&body);
                let lines = input["lines"].as_array().unwrap().iter().enumerate();
                let facts: Vec<_> = lines
                    .filter(|(_, line)| line.as_str().unwrap().starts_with("My "))
                    .map(|(n, line)| json!({"line": n, "quote": line}))
                    .collect();
                json!({ "facts": facts }).to_string()
            }
            Some(_) => {
                let input = engine_input(&body);
                json!({"scene": format!("The {} ferry docked.", input["at"])}).to_string()
            }
            None if sent.contains("Is the line down?") => String::new(),
            // An echo is the hardest answer for a rule about not keeping something.
            None if sent.contains("55281974") => "Locker 55281974 is on the left.".into(),
            None => "Noted.".into(),
        }
    }

    fn chats(&self) -> Vec<String> {
        self.chats.lock().unwrap().clone()
    }

    fn last_chat(&self) -> String {
        self.chats().pop().unwrap()
    }
}

impl Model for Provider {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        wire(request, Format::Messages, &affinity(request, b"test"))
    }

    fn wire_after(&self, request: &Request, prior: Option<&Receipt>) -> Result<Wire, ModelError> {
        *self.continued.lock().unwrap() += usize::from(prior.is_some());
        self.wire(request)
    }

    fn diagnostic(&self, error: &ModelError) -> Option<Diagnostic> {
        matches!(error, ModelError::Fatal(_)).then(|| Diagnostic {
            text: OUTAGE,
            resumes: None,
        })
    }

    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async {
            let sent = std::str::from_utf8(&wire.bytes).unwrap();
            let engine = [notebook::INSTRUCTIONS, tide::INSTRUCTIONS];
            let mut calls = self.calls.lock().unwrap();
            if !engine
                .iter()
                .any(|instructions| sent.contains(instructions))
                && let Some((tool, args)) = calls.pop()
            {
                self.chats.lock().unwrap().push(sent.into());
                let call = Piece::Block(Block::Call {
                    id: format!("call-{}", calls.len()),
                    item_id: None,
                    tool: tool.into(),
                    args: Json(args),
                });
                let pieces = vec![call, Piece::End(Stop::Calls)];
                return Ok(Box::new(Pieces(pieces.into_iter())) as Box<dyn Answering>);
            }
            drop(calls);
            let text = self.reply(sent);
            if text.is_empty() {
                return Err(ModelError::Fatal("private provider reply".into()));
            }
            let pieces = vec![Piece::Text(text), Piece::End(Stop::Done)];
            Ok(Box::new(Pieces(pieces.into_iter())) as Box<dyn Answering>)
        })
    }
}

const OUTAGE: &str = "The harbour line is down.";

/// A turn long past, so the world always has something to do on the first start.
const DUE: u64 = 1_000;

fn open(dir: &Path, name: &str, provider: &Arc<Provider>) -> Result<Core, Failure> {
    let settings = Settings {
        model: "scripted".into(),
        hidden: vec!["provider-secret".into()],
        turns: vec![DUE],
        report: Arc::new(|line| eprintln!("{line}")),
        #[cfg(feature = "tools")]
        servers: vec![],
        approve: Arc::new(|_| false),
        #[cfg(feature = "tools")]
        desk: None,
    };
    Core::open(dir, name, provider.clone(), settings)
}

fn until(what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !ready() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Everything the product wrote to disk.
fn stored(dir: &Path) -> String {
    let mut all = String::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            all.push_str(&stored(&path));
        } else {
            all.push_str(&String::from_utf8_lossy(&std::fs::read(path).unwrap()));
        }
    }
    all
}

#[test]
fn turns_use_the_products_own_memory_and_world() {
    let dir = tempfile::tempdir().unwrap();
    let provider = Arc::new(Provider::default());
    let mut core = open(dir.path(), "monday", &provider).unwrap();
    core.say("My boat is the Heron.").unwrap();
    until("the notebook", || core.facts().unwrap().len() == 1);
    assert_eq!(core.say("Thank you.").unwrap().answer, "Noted.");
    core.say("My berth is number nine.").unwrap();
    core.close().unwrap();

    // Another conversation knows the fact it needs, and what happened meanwhile.
    let mut core = open(dir.path(), "tuesday", &provider).unwrap();
    assert_eq!(core.facts().unwrap().len(), 2);
    core.say("Which boat should I paint?").unwrap();
    let sent = provider.last_chat();
    assert!(
        sent.contains("The person said earlier: My boat is the Heron."),
        "{sent}"
    );
    assert!(!sent.contains("berth"), "{sent}");
    assert!(sent.contains("The 1000 ferry docked."), "{sent}");
    core.close().unwrap();

    // Each engine step ran once, across three openings of the same seat.
    let mut core = open(dir.path(), "monday", &provider).unwrap();
    core.say("Is the berth free?").unwrap();
    let sent = provider.last_chat();
    assert!(
        sent.contains("Thank you.") && sent.contains("number nine"),
        "{sent}"
    );
    core.close().unwrap();
    let asked = provider.engines.lock().unwrap();
    let world = asked.iter().filter(|s| s.contains(tide::INSTRUCTIONS));
    assert_eq!(world.count(), 1);
    assert_eq!(asked.len() - 1, provider.chats().len());
}

#[test]
fn an_excluded_detail_reaches_one_answer_and_nothing_that_lasts() {
    // Long enough not to turn up by chance in a stored hash or timestamp.
    let dir = tempfile::tempdir().unwrap();
    let provider = Arc::new(Provider::default());
    let mut core = open(dir.path(), "visit", &provider).unwrap();
    let reply = core
        .say("My locker number is 55281974, don't keep it. Which side is it on?")
        .unwrap();
    assert!(provider.last_chat().contains("55281974"));
    assert!(reply.answer.contains("is on the left."), "{reply:?}");
    assert!(
        !reply.answer.contains("55281974") && reply.notice.is_some(),
        "{reply:?}"
    );
    until("the notebook", || {
        !provider.engines.lock().unwrap().is_empty() && !core.facts().unwrap().is_empty()
    });
    core.say("And the next one?").unwrap();
    assert!(!provider.last_chat().contains("55281974"));
    core.close().unwrap();
    assert!(!stored(dir.path()).contains("55281974"));

    // The rule outlives the process and covers other conversations.
    let mut core = open(dir.path(), "later", &provider).unwrap();
    core.say("My locker number is 55281974.").unwrap();
    core.say("Which locker was it?").unwrap();
    assert!(!provider.last_chat().contains("55281974"));
    core.close().unwrap();
    assert!(!stored(dir.path()).contains("55281974"));
    let engines = provider.engines.lock().unwrap().join("\n");
    assert!(!engines.contains("55281974"), "{engines}");
    let chats = provider.chats();
    assert_eq!(chats.iter().filter(|c| c.contains("55281974")).count(), 2);
}

#[test]
fn withdrawing_a_message_takes_the_memory_with_it() {
    let dir = tempfile::tempdir().unwrap();
    let provider = Arc::new(Provider::default());
    let mut core = open(dir.path(), "monday", &provider).unwrap();
    core.say("My boat is the Heron.").unwrap();
    core.say("Good night.").unwrap();
    until("the notebook", || core.facts().unwrap().len() == 1);
    let (seq, text) = core.messages().unwrap().remove(0);
    assert_eq!(text, "My boat is the Heron.");
    core.forget(seq).unwrap();
    assert!(core.facts().unwrap().is_empty());
    assert_eq!(core.messages().unwrap().len(), 1);
    core.close().unwrap();
    assert!(!stored(dir.path()).contains("Heron"));

    let mut core = open(dir.path(), "tuesday", &provider).unwrap();
    core.say("Which boat should I paint?").unwrap();
    assert!(!provider.last_chat().contains("Heron"));
    assert!(core.facts().unwrap().is_empty());
    core.close().unwrap();
}

/// Leave a record in the engine's own name that the engine cannot read.
fn damage(dir: &Path, engine: &str, kind: &str) {
    let seat = FileSeat::open(dir.join("seat")).unwrap();
    let step = Step {
        engine: engine.into(),
        owner: Owner::new("harbour", "keeper", "log").unwrap(),
        key: StepKey("damaged".into()),
        basis: vec![],
        seen: None,
    };
    let row = Proposal {
        kind: kind.into(),
        at: At(1),
        body: Json("[]".into()),
        made_from: vec![],
    };
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    rt.block_on(async {
        seat.start(engine).await.unwrap();
        let Claimed::Yours(claim) = seat.claim(step, At(1), 1_000, 1).await.unwrap() else {
            panic!("the step is free");
        };
        seat.commit(claim, vec![row]).await.unwrap();
    });
}

#[test]
fn a_required_engine_that_fails_stops_the_turn_under_its_own_name() {
    for (engine, kind, name) in [
        (notebook::NAME, notebook::FACT, "Notebook"),
        (tide::NAME, tide::TURN, "Tide"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let provider = Arc::new(Provider::default());
        damage(dir.path(), engine, kind);
        let mut core = open(dir.path(), "monday", &provider).unwrap();
        let Failure(cause) = core.say("Are you there?").unwrap_err();
        assert!(cause.contains(name), "{cause}");
        // No answer was made up without the part the product cannot do without.
        assert!(provider.chats().is_empty());
        assert!(core.close().is_err());
    }
}

#[test]
fn the_conversation_keeps_every_hook_of_the_callers_model() {
    let dir = tempfile::tempdir().unwrap();
    let provider = Arc::new(Provider::default());
    let mut core = open(dir.path(), "monday", &provider).unwrap();
    core.say("Good morning.").unwrap();
    core.say("Any news?").unwrap();
    assert!(*provider.continued.lock().unwrap() > 0);
    let Failure(cause) = core.say("Is the line down?").unwrap_err();
    assert!(!cause.contains("private provider reply"), "{cause}");
    assert!(cause.contains(OUTAGE), "{cause}");
}

#[test]
fn the_model_reads_back_what_a_handoff_replaced_until_it_is_withdrawn() {
    let dir = tempfile::tempdir().unwrap();
    let provider = Arc::new(Provider::default());
    let ask = |query: &str| {
        let call = ("look_back", json!({ "query": query }).to_string());
        *provider.calls.lock().unwrap() = vec![call];
    };
    let mut core = open(dir.path(), "monday", &provider).unwrap();
    core.say("The north lamp blinks 등대 seven times.").unwrap();
    core.hand_over("They talked about lamps.").unwrap();
    core.close().unwrap();

    let mut core = open(dir.path(), "monday", &provider).unwrap();
    ask("blinks 등대");
    core.say("How often?").unwrap();
    let chats = provider.chats();
    let [.., before, after] = &chats[..] else {
        panic!()
    };
    assert!(!before.contains("blinks") && before.contains("Use look_back to find"));
    assert!(
        after.contains("The north lamp blinks 등대 seven times."),
        "{after}"
    );

    let (seq, _) = core.messages().unwrap().remove(0);
    core.forget(seq).unwrap();
    ask("lamp");
    core.say("And again?").unwrap();
    assert!(!provider.last_chat().contains("blinks"));
    core.close().unwrap();
    assert!(!stored(dir.path()).contains("blinks"));
}

#[test]
fn a_handoff_leaves_out_what_the_person_excluded() {
    let dir = tempfile::tempdir().unwrap();
    let provider = Arc::new(Provider::default());
    let mut core = open(dir.path(), "visit", &provider).unwrap();
    core.say("My locker number is 55281974, don't keep it.")
        .unwrap();
    core.hand_over("They have a locker. My locker number is 55281974.")
        .unwrap();
    core.say("Which side is it on?").unwrap();
    let sent = provider.last_chat();
    assert!(sent.contains("They have a locker."), "{sent}");
    assert!(!sent.contains("55281974"), "{sent}");
    core.close().unwrap();
    assert!(!stored(dir.path()).contains("55281974"));
}

#[test]
fn the_model_looks_up_this_product_in_its_own_manual() {
    let dir = tempfile::tempdir().unwrap();
    let provider = Arc::new(Provider::default());
    let mut core = open(dir.path(), "monday", &provider).unwrap();
    let topic = ("product_guide", json!({"topic":"facts"}).to_string());
    *provider.calls.lock().unwrap() = vec![topic];
    // Nobody approves anything here, and a read needs no approval.
    core.say("What do you remember?").unwrap();
    let chats = provider.chats();
    let [before, after] = &chats[..] else {
        panic!("{chats:?}");
    };
    let [before, after] = [before, after].map(|sent| serde_json::from_str::<Value>(sent).unwrap());
    assert!(
        before["tools"]
            .to_string()
            .contains("Look up how Harbour log, ")
    );
    assert_eq!(before["tools"], after["tools"]);
    assert_eq!(before["system"], after["system"]);
    let first = format!("Harbour log {}, manual: facts", env!("CARGO_PKG_VERSION"));
    let messages = after["messages"].to_string();
    assert!(
        messages.contains(&first) && messages.contains("The notebook keeps"),
        "{messages}"
    );
    core.close().unwrap();
}

/// Without the feature `tools` no optional part of Psyche is linked. The core still
/// starts, talks, remembers, stops and goes on, and offers only what it keeps itself.
#[cfg(not(feature = "tools"))]
#[test]
fn a_core_without_optional_parts_runs_from_boot_to_close() {
    let dir = tempfile::tempdir().unwrap();
    let provider = Arc::new(Provider::default());
    let mut core = open(dir.path(), "bare", &provider).unwrap();
    assert_eq!(core.say("My boat is the Heron.").unwrap().answer, "Noted.");
    until("the notebook", || core.facts().unwrap().len() == 1);
    let sent: Value = serde_json::from_str(&provider.last_chat()).unwrap();
    let tools = sent["tools"].as_array().unwrap().iter();
    let names: Vec<_> = tools.map(|tool| tool["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["delete_messages", "look_back", "product_guide"]);
    core.close().unwrap();

    let mut core = open(dir.path(), "bare", &provider).unwrap();
    core.say("Are you still there?").unwrap();
    assert!(provider.last_chat().contains("My boat is the Heron."));
    core.close().unwrap();
}
