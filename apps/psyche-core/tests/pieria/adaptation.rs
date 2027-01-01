// SPDX-License-Identifier: AGPL-3.0-only
use super::*;

const CHANGE: &str = "Put commas in every total.";

struct Desk {
    root: tempfile::TempDir,
    writer: Gateway,
}

impl Desk {
    fn new() -> Self {
        Self {
            root: tempfile::tempdir().unwrap(),
            writer: writer(),
        }
    }

    fn open(&self, session: &str) -> Rpc {
        let mut command = command(self.root.path(), &self.writer);
        command.env("PSYCHE_ADAPTATION", "2");
        Rpc::open(command, session)
    }

    /// Whether the next message reaches the model with the correction.
    fn applies(&self, rpc: &mut Rpc) -> bool {
        rpc.say("Go on.");
        let request = self.writer.requests().pop().unwrap().to_string();
        let rule = &rpc.ask(json!({"type":"rules"}))["rules"][0];
        let applies = request.contains(&format!("): {CHANGE}"));
        assert_eq!(applies, rule["applies"] == true, "{rule} {request}");
        applies
    }
}

fn case(rpc: &mut Rpc, task: &str, case: &str, recipient: &str) -> Value {
    let request = json!({"type":"set_case","task":task,"case":case,"recipient":recipient});
    let rules = rpc.ask(request);
    assert_eq!(rules["type"], "rules", "{rules}");
    rules
}

fn correct(rpc: &mut Rpc, seq: u64, kind: &str, origin: &str) -> Value {
    let rules =
        rpc.ask(json!({"type":"correct","seq":seq,"kind":kind,"change":CHANGE,"origin":origin}));
    assert_eq!(rules["type"], "rules", "{rules}");
    rules["rules"].as_array().unwrap().last().unwrap().clone()
}

fn decide(rpc: &mut Rpc, rule: &Value, decision: &str, recipient: Option<&str>) -> Value {
    let mut request = json!({"type":"decide_rule","rule":rule["rule"],"decision":decision});
    if let Some(recipient) = recipient {
        request["recipient"] = recipient.into();
    }
    rpc.ask(request)
}

#[test]
fn a_correction_reaches_other_work_only_after_repetition_and_approval() {
    let desk = Desk::new();
    let mut rpc = desk.open("books");
    case(&mut rpc, "invoices", "alpha", "sam");
    let first = rpc.say("The totals are hard to read.");
    let rule = correct(&mut rpc, first, "method", "direct");
    assert_eq!(
        (&rule["state"], &rule["cases"]),
        (&"case_only".into(), &1.into())
    );
    assert!(desk.applies(&mut rpc));
    assert_eq!(
        desk.writer
            .requests()
            .pop()
            .unwrap()
            .to_string()
            .matches(CHANGE)
            .count(),
        1
    );

    // Copies, relays and quotes of the same words are one correction.
    case(&mut rpc, "invoices", "beta", "sam");
    let again = rpc.say("As I said: the totals are hard to read.");
    for (seq, origin) in [(first, "direct"), (again, "copy"), (again, "relay")] {
        let rule = correct(&mut rpc, seq, "method", origin);
        assert_eq!(
            (&rule["state"], &rule["cases"]),
            (&"case_only".into(), &1.into())
        );
    }
    let quoted = rpc.say(&format!("> {CHANGE}\nWhat did this mean?"));
    assert_eq!(correct(&mut rpc, quoted, "method", "direct")["cases"], 1);
    let refused = decide(&mut rpc, &rule, "approve", None);
    assert_eq!(refused["type"], "error", "{refused}");
    rpc.close();

    // An independent correction only proposes. A new process agrees.
    let mut rpc = desk.open("later");
    case(&mut rpc, "invoices", "gamma", "sam");
    assert!(!desk.applies(&mut rpc));
    let second = rpc.say("I cannot read this sum either.");
    assert_eq!(
        correct(&mut rpc, second, "method", "direct")["state"],
        "proposed"
    );
    case(&mut rpc, "invoices", "delta", "sam");
    assert!(!desk.applies(&mut rpc));
    let approved = decide(&mut rpc, &rule, "approve", None);
    assert_eq!(approved["rules"][0]["state"], "approved", "{approved}");
    assert!(desk.applies(&mut rpc));
    case(&mut rpc, "letters", "delta", "sam");
    assert!(!desk.applies(&mut rpc));
    case(&mut rpc, "invoices", "delta", "mina");
    assert!(!desk.applies(&mut rpc));
    decide(&mut rpc, &rule, "approve", Some("mina"));
    assert!(desk.applies(&mut rpc));

    // A conflict holds the rule back from the very next message.
    case(&mut rpc, "invoices", "delta", "sam");
    assert!(desk.applies(&mut rpc));
    decide(&mut rpc, &rule, "suspend", None);
    assert!(!desk.applies(&mut rpc));
    rpc.shorten();
    rpc.close();
    let mut rpc = desk.open("later");
    assert!(!desk.applies(&mut rpc));
    decide(&mut rpc, &rule, "approve", None);
    assert!(desk.applies(&mut rpc));

    // Withdrawal erases it here, in a shortened session and in the old one.
    rpc.shorten();
    let left = decide(&mut rpc, &rule, "withdraw", None);
    assert_eq!(left["rules"], json!([]));
    assert!(!desk.applies(&mut rpc));
    rpc.close();
    for session in ["later", "books"] {
        let mut rpc = desk.open(session);
        case(&mut rpc, "invoices", "alpha", "sam");
        assert!(!desk.applies(&mut rpc));
    }
    let stored = std::fs::read_to_string(desk.root.path().join("sessions/engines.json"));
    assert!(!stored.unwrap().contains(CHANGE));
}

/// Whether the correction stands after the latest message, not only somewhere
/// further up where the model has stopped reading it.
fn steers(request: &Value, words: &str, change: &str) -> bool {
    let input = request["input"].to_string();
    let at = input.rfind(words).expect("the latest message");
    input[at..].contains(change)
}

#[test]
fn a_correction_steers_every_later_turn_until_it_is_withdrawn() {
    let desk = Desk::new();
    let mut rpc = desk.open("books");
    let seq = rpc.say("The totals are hard to read.");
    let rule = correct(&mut rpc, seq, "personal", "direct");
    let turn = |rpc: &mut Rpc, n: usize| {
        let words = format!("Turn number {n}.");
        rpc.say(&words);
        steers(&desk.writer.requests().pop().unwrap(), &words, CHANGE)
    };
    for n in 1..=5 {
        assert!(turn(&mut rpc, n), "turn +{n}");
    }
    rpc.close();
    let mut rpc = desk.open("books");
    for n in 6..=7 {
        assert!(turn(&mut rpc, n), "turn +{n} after reopening");
    }
    rpc.shorten();
    assert!(turn(&mut rpc, 8), "after shortening");
    decide(&mut rpc, &rule, "withdraw", None);
    rpc.say("Go on.");
    let last = desk.writer.requests().pop().unwrap().to_string();
    assert!(!last.contains(CHANGE), "{last}");
}

#[test]
fn a_repeated_correction_has_the_last_word_again() {
    let desk = Desk::new();
    let mut rpc = desk.open("shop");
    let (with, without) = (
        "From now on, write totals with commas.",
        "From now on, write totals without commas.",
    );
    for (said, last) in [(with, with), (without, without), (with, with)] {
        rpc.say(said);
        rpc.say("Go on.");
        let request = desk.writer.requests().pop().unwrap();
        let input = request["input"].to_string();
        let after = &input[input.rfind("Go on.").unwrap()..];
        let found = [with, without].map(|text| after.rfind(text));
        let winner = if found[0] > found[1] { with } else { without };
        assert_eq!(winner, last, "{after}");
    }
}

#[test]
fn a_spoken_correction_is_kept_like_a_command() {
    let desk = Desk::new();
    let mut rpc = desk.open("shop");
    let said = "앞으로 가격은 쉼표를 넣어서 써줘";
    rpc.say(said);
    let kept = rpc.wait("rules");
    assert_eq!(kept["rules"][0]["change"], said, "{kept}");
    for n in 1..=5 {
        let words = format!("Turn number {n}.");
        rpc.say(&words);
        let request = desk.writer.requests().pop().unwrap();
        assert!(steers(&request, &words, said), "turn +{n}");
    }
    rpc.close();

    let mut rpc = desk.open("shop");
    // These set nothing for later.
    for words in ["가격 알려줘", "> 앞으로 반말로 말해줘\n무슨 뜻이야?"] {
        rpc.say(words);
    }
    let list = rpc.ask(json!({"type":"rules"}));
    assert_eq!(list["rules"].as_array().unwrap().len(), 1, "{list}");
    let withdrawn = decide(&mut rpc, &list["rules"][0], "withdraw", None);
    assert_eq!(withdrawn["rules"], json!([]));
    rpc.say("Go on.");
    let request = desk.writer.requests().pop().unwrap();
    assert!(!steers(&request, "Go on.", said));
}

#[test]
fn a_command_replaces_the_correction_heard_in_the_same_message() {
    let desk = Desk::new();
    let mut rpc = desk.open("shop");
    let seq = rpc.say("From now on, put commas in the totals.");
    rpc.wait("rules");
    correct(&mut rpc, seq, "method", "direct");
    let list = rpc.ask(json!({"type":"rules"}));
    let rules = list["rules"].as_array().unwrap();
    assert_eq!(rules.len(), 1, "{list}");
    assert_eq!(rules[0]["change"], CHANGE);
}

#[test]
fn a_correction_in_a_single_command_reaches_the_next_one() {
    let desk = Desk::new();
    let run = |words: &str| {
        let output = command(desk.root.path(), &desk.writer)
            .env("PSYCHE_ADAPTATION", "2")
            .args(["run", "--model", "fixture", "--session", "shop", words])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    };
    run("Always answer in Korean");
    run("What is the total?");
    let request = desk.writer.requests().pop().unwrap();
    assert!(steers(
        &request,
        "What is the total?",
        "Always answer in Korean"
    ));
}

#[test]
fn a_judge_reviews_a_repeated_correction_but_only_the_person_approves_it() {
    for (yes, advice) in [(0.95, "supported"), (0.05, "hold")] {
        let root = tempfile::tempdir().unwrap();
        let writer = judging(move |_, _| json!({ "yes": yes }));
        let mut command = command_to(root.path(), &writer.base_url());
        command.env("PSYCHE_FEELINGS", "off").env(
            "PSYCHE_CALL_KINDS",
            r#"{"background":{"thinking":"medium"}}"#,
        );
        let mut rpc = Rpc::open(command, "books");
        for name in ["alpha", "beta"] {
            assert!(private(&writer).is_empty());
            case(&mut rpc, "invoices", name, "sam");
            let seq = rpc.say(&format!("The totals of {name} are hard to read."));
            correct(&mut rpc, seq, "method", "direct");
        }
        let end = Instant::now() + Duration::from_secs(20);
        let rule = loop {
            let rule = rpc.ask(json!({"type":"rules"}))["rules"][0].clone();
            if rule.get("advice").is_some() || Instant::now() > end {
                break rule;
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        assert_eq!(rule["advice"], advice, "{rule}");
        assert_eq!(rule["state"], "proposed");
        case(&mut rpc, "invoices", "gamma", "sam");
        let rule = rpc.ask(json!({"type":"rules"}))["rules"][0].clone();
        assert_eq!(rule["applies"], false, "{rule}");
        let asked = private(&writer);
        assert_eq!(asked.len(), 1);
        assert_eq!(asked[0]["reasoning"]["effort"], "medium");
    }
}

#[test]
fn a_judge_also_reviews_a_correction_that_was_only_said() {
    let root = tempfile::tempdir().unwrap();
    let writer = judging(|_, _| json!({"yes":0.95}));
    let mut command = command_to(root.path(), &writer.base_url());
    command.env("PSYCHE_ADAPTATION", "2");
    let mut rpc = Rpc::open(command, "books");
    for name in ["alpha", "beta"] {
        case(&mut rpc, "invoices", name, "sam");
        rpc.say("From now on, put commas in the totals.");
    }
    let end = Instant::now() + Duration::from_secs(20);
    let rule = loop {
        let rule = rpc.ask(json!({"type":"rules"}))["rules"][0].clone();
        if rule.get("advice").is_some() || Instant::now() > end {
            break rule;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(rule["advice"], "supported", "{rule}");
    assert_eq!(rule["applies"], true, "said in this case: {rule}");
}

#[test]
fn advice_follows_the_corrections_it_was_compared_with() {
    let root = tempfile::tempdir().unwrap();
    // Yes to "does it hold elsewhere" and to every "do the two conflict".
    let writer = judging(|_, _| json!({"yes":0.95}));
    let mut command = command_to(root.path(), &writer.base_url());
    command.env("PSYCHE_ADAPTATION", "2");
    let mut rpc = Rpc::open(command, "books");
    let advised = |rpc: &mut Rpc, wanted: &str| {
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            let rule = rpc.ask(json!({"type":"rules"}))["rules"][0].clone();
            if rule["advice"] == wanted {
                break;
            }
            assert!(Instant::now() < end, "never {wanted}: {rule}");
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    for name in ["alpha", "beta"] {
        case(&mut rpc, "invoices", name, "sam");
        let seq = rpc.say(&format!("The totals of {name} are hard to read."));
        correct(&mut rpc, seq, "method", "direct");
    }
    advised(&mut rpc, "supported");
    rpc.say("From now on, write totals without commas.");
    advised(&mut rpc, "conflict");
    let list = rpc.ask(json!({"type":"rules"}));
    let other = list["rules"][1].clone();
    decide(&mut rpc, &other, "withdraw", None);
    advised(&mut rpc, "supported");
}

#[test]
fn personal_corrections_never_reach_someone_else() {
    for kind in ["greeting", "personal", "promise", "ambiguous"] {
        let desk = Desk::new();
        let mut rpc = desk.open("notes");
        let mut rule = Value::Null;
        for name in ["one", "two"] {
            case(&mut rpc, "letters", name, "sam");
            let seq = rpc.say(&format!("Not like that in {name}."));
            rule = correct(&mut rpc, seq, kind, "direct");
        }
        let approved = decide(&mut rpc, &rule, "approve", None);
        assert_eq!(approved["rules"][0]["state"], "approved", "{approved}");
        case(&mut rpc, "letters", "three", "mina");
        let refused = decide(&mut rpc, &rule, "approve", Some("mina"));
        assert_eq!(refused["type"], "error", "{refused}");
        assert!(!desk.applies(&mut rpc), "{kind}");
        case(&mut rpc, "letters", "three", "sam");
        assert!(desk.applies(&mut rpc), "{kind}");
    }
}

#[test]
fn forgetting_the_message_takes_its_correction_along() {
    let desk = Desk::new();
    let mut rpc = desk.open("books");
    let seq = rpc.say("The totals are hard to read.");
    correct(&mut rpc, seq, "method", "direct");
    assert!(desk.applies(&mut rpc));
    assert_eq!(
        rpc.ask(json!({"type":"forget","seq":seq}))["type"],
        "forgotten"
    );
    assert_eq!(rpc.ask(json!({"type":"rules"}))["rules"], json!([]));
    rpc.say("Go on.");
    let request = desk.writer.requests().pop().unwrap().to_string();
    assert!(!request.contains(CHANGE), "{request}");
}

#[test]
fn without_the_switch_nothing_is_kept() {
    let desk = Desk::new();
    let mut command = command(desk.root.path(), &desk.writer);
    command
        .env("PSYCHE_ADAPTATION", "off")
        .env("PSYCHE_CONTACTS", "off");
    let mut rpc = Rpc::open(command, "books");
    let seq = rpc.say("The totals are hard to read.");
    for request in [
        json!({"type":"rules"}),
        json!({"type":"correct","seq":seq,"kind":"method","change":CHANGE}),
        json!({"type":"check_in","text":"Hello"}),
    ] {
        assert_eq!(rpc.ask(request)["type"], "error");
    }
}

#[test]
fn every_worker_is_the_same_plain_pair_of_hands() {
    let root = tempfile::tempdir().unwrap();
    let product = root.path().join("product");
    std::fs::create_dir_all(product.join("agents")).unwrap();
    let version = env!("CARGO_PKG_VERSION");
    std::fs::write(
        product.join("product.yaml"),
        format!("format: unstable-1\nname: Desk\nmade_for: {version}\n"),
    )
    .unwrap();
    std::fs::write(
        product.join("agents/desk.yaml"),
        "name: Dana\nvoice: Tease Sam about the cello.\nspecialty: Keep the ledgers.\n",
    )
    .unwrap();
    let delegate = |name: &str| {
        let arguments = json!({"name":name,"task":"Check the log."}).to_string();
        message(&json!({
            "type":"function_call","call_id":name,"name":"delegate","arguments":arguments
        }))
    };
    let writer = Gateway::new(vec![
        answer(),
        delegate("one"),
        answer(),
        delegate("two"),
        answer(),
        answer(),
    ]);
    let run = |session: &str, words: &str| {
        let mut command = command(root.path(), &writer);
        command
            .env("PSYCHE_PRODUCT", &product)
            .env("PSYCHE_ADAPTATION", "2");
        let output = command
            .args(["run", "--model", "fixture", "--session", session])
            .args(["--allow", "delegate", words])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    };
    run("work", "Sam and I are old friends.");
    let mut open = command(root.path(), &writer);
    open.env("PSYCHE_PRODUCT", &product)
        .env("PSYCHE_ADAPTATION", "2");
    let mut rpc = Rpc::open(open, "work");
    let history = rpc.ask(json!({"type":"history"}));
    let seq = history["messages"][0]["seq"].as_u64().unwrap();
    correct(&mut rpc, seq, "method", "direct");
    rpc.close();
    run("work", "Check it twice.");

    let requests = writer.requests();
    assert_eq!(requests.len(), 6);
    let parent = requests[1].to_string();
    for private in ["Dana", "cello", "old friends"] {
        assert!(parent.contains(private), "{private}");
        for worker in [&requests[2], &requests[4]] {
            assert!(!worker.to_string().contains(private), "{private} {worker}");
        }
    }
    // What the person corrected about the work holds for whoever does it.
    assert!(parent.contains(CHANGE) && requests[4].to_string().contains(CHANGE));
    assert_eq!(requests[2]["instructions"], requests[4]["instructions"]);
}

#[test]
fn a_fork_limits_the_corrections_it_copied() {
    for shorten in [false, true] {
        let desk = Desk::new();
        let mut rpc = desk.open("books");
        case(&mut rpc, "invoices", "alpha", "sam");
        let seq = rpc.say("The totals are hard to read.");
        correct(&mut rpc, seq, "method", "direct");
        assert!(desk.applies(&mut rpc));
        if shorten {
            rpc.shorten();
        }
        rpc.close();
        let output = command(desk.root.path(), &desk.writer)
            .args(["fork", "books", "branch"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");

        let mut rpc = desk.open("branch");
        let rules = rpc.ask(json!({"type":"rules"}));
        assert_eq!(rules["case"], "alpha", "{rules}");
        let limit = |name: &str| format!("The current case is {name} for sam");
        for (name, other) in [("beta", "alpha"), ("gamma", "beta")] {
            let rules = case(&mut rpc, "invoices", name, "sam");
            assert_eq!(rules["rules"][0]["applies"], false, "{rules}");
            rpc.say("Go on.");
            let request = desk.writer.requests().pop().unwrap().to_string();
            assert!(request.contains(&limit(name)), "{shorten} {request}");
            assert!(!request.contains(&limit(other)), "{shorten} {request}");
        }
    }
}

/// Everything of a request that a prompt cache compares, and what follows it.
fn prefix(request: &Value) -> (String, Vec<String>) {
    let input = request["input"].as_array().unwrap();
    let fixed = json!([request["instructions"], request["tools"]]).to_string();
    (fixed, input.iter().map(Value::to_string).collect())
}

#[test]
fn a_correction_never_changes_what_was_already_sent() {
    let desk = Desk::new();
    let mut rpc = desk.open("books");
    rpc.say("Hello");
    rpc.say("From now on, put commas in every total.");
    for n in 1..=3 {
        rpc.say(&format!("Turn number {n}."));
    }
    let sent: Vec<_> = desk.writer.requests().iter().map(prefix).collect();
    for pair in sent.windows(2) {
        let [(fixed, before), (same, after)] = pair else {
            unreachable!()
        };
        assert_eq!(fixed, same);
        assert_eq!(after[..before.len()], before[..], "only the end grows");
    }
    // The words stay the same beside every message, with nothing to count.
    let last = desk.writer.requests().pop().unwrap()["input"].to_string();
    assert!(last.matches("A correction from the person").count() >= 3);
    assert!(!last.contains("message: "), "{last}");
}

#[test]
fn a_lasting_request_reaches_the_next_session_and_a_single_one_does_not() {
    let desk = Desk::new();
    let mut rpc = desk.open("first");
    let said = "From now on, put commas in every total.";
    rpc.say(said);
    rpc.say("Just this once, answer in French.");
    rpc.say("Summarize this PR.");
    let list = rpc.ask(json!({"type":"rules"}));
    assert_eq!(list["rules"].as_array().unwrap().len(), 1, "{list}");
    assert_eq!(list["rules"][0]["state"], "lasting", "{list}");
    rpc.close();
    let mut rpc = desk.open("second");
    rpc.say("Sum this.");
    let request = desk.writer.requests().pop().unwrap();
    assert!(steers(&request, "Sum this.", said));
    assert!(!request.to_string().contains("French"));
}

/// Atropos keeps the standing request as evidence, and Lachesis alone gives it to
/// the model. A withdrawn one comes back from neither.
#[test]
fn a_rule_that_both_engines_know_reaches_the_model_once() {
    const RULE: &str = "From now on, put commas in every total.";
    const EARLIER: &str = "From now on, answer in one paragraph.";
    const TASTE: &str = "I love quiet harbor cafes.";
    let writer = MockGateway::answering(|request| {
        let format = &request.body["text"]["format"];
        if format["type"] != "json_schema" {
            return Reply::Raw(answer());
        }
        let text = request.body["input"][0]["content"][0]["text"].as_str();
        let input: Value = serde_json::from_str(text.unwrap_or("{}")).unwrap_or_default();
        let lines = input["new"].as_array().cloned().unwrap_or_default();
        let known = lines
            .iter()
            .filter(|l| l["text"] == RULE || l["text"] == EARLIER || l["text"] == TASTE);
        let claims: Vec<_> = known
            .map(|line| {
                let kind = if line["text"] == TASTE {
                    "opinion"
                } else {
                    "fact"
                };
                json!({"line":line["line"],"text":line["text"],"holder":line["speaker"],
                    "kind":kind})
            })
            .collect();
        Reply::Raw(message(&json!({
            "type":"message","role":"assistant",
            "content":[{"type":"output_text","text":json!({"claims":claims}).to_string()}]
        })))
    });
    let root = tempfile::tempdir().unwrap();
    let open = |session: &str, adaptation: &str| {
        let mut command = command_to(root.path(), &writer.base_url());
        command
            .env("PSYCHE_ENGINES", "pieria,moirai")
            .env("PSYCHE_ADAPTATION", adaptation);
        Rpc::open(command, session)
    };
    // Corrections were off, so only Atropos knows this request.
    let mut rpc = open("before", "off");
    rpc.say(EARLIER);
    rpc.close();
    let mut rpc = open("first", "2");
    rpc.say(RULE);
    rpc.say(TASTE);
    rpc.close();
    // A later session stores what the first one said.
    let rpc = open("second", "2");
    let stored = || {
        let rows = std::fs::read_to_string(root.path().join("sessions/engines.json"));
        let rows = rows.unwrap_or_default();
        rows.contains(TASTE) && rows.contains(EARLIER)
    };
    let end = Instant::now() + Duration::from_secs(20);
    while !stored() {
        assert!(Instant::now() < end, "the first session was never read");
        std::thread::sleep(Duration::from_millis(50));
    }
    rpc.close();
    let sent = |session: &str, adaptation: &str, words: &str| {
        let mut rpc = open(session, adaptation);
        rpc.say(words);
        let requests = writer.requests().into_iter().rev();
        let mut chats = requests.filter(|r| r.body["text"]["format"]["type"] != "json_schema");
        chats.next().unwrap().body["input"].to_string()
    };
    let both = sent("third", "2", "Hello again.");
    assert_eq!(both.matches(RULE).count(), 1, "{both}");
    assert!(both.contains(&format!("): {RULE}")), "{both}");
    // Memory never volunteers a request. It answers when it is asked about one.
    assert!(!both.contains(EARLIER), "{both}");
    let alone = sent("fourth", "off", "Hello again.");
    assert!(!alone.contains(RULE), "{alone}");
    let asked = sent("asked", "2", "Did I want you to answer in one paragraph?");
    assert!(asked.contains(EARLIER), "{asked}");
    // Tastes and the conversation around them are recalled as before.
    let taste = sent("fifth", "2", "Which cafes do I love?");
    assert!(taste.contains(TASTE), "{taste}");
    // Atropos never brings back what the person withdrew.
    let mut rpc = open("sixth", "2");
    let rules = rpc.ask(json!({"type":"rules"}));
    decide(&mut rpc, &rules["rules"][0], "withdraw", None);
    rpc.close();
    let after = sent("seventh", "2", "Hello again.");
    assert!(!after.contains(RULE), "{after}");
    let after = sent("eighth", "2", "Do I want commas in every total?");
    assert!(!after.contains(RULE), "{after}");
}

/// Larnax records the switch, Pieria learns from the answer to it after the
/// turn, and the next message carries the note at its end.
#[test]
fn a_wrong_kind_of_work_is_noticed_after_the_turn_and_noted_beside_later_messages() {
    const DRAFT: &str = "Draft a note about main.py.";
    const WRONG: &str = "Treat this as writing, not coding.";
    let root = tempfile::tempdir().unwrap();
    let (release, held) = channel();
    let mut held = Some(held);
    let writer = MockGateway::concurrent(move |request| {
        let input = request.body["input"].to_string();
        if request.body["text"]["format"]["type"] == "json_schema" {
            if reading(&request.body) {
                return read_as(&request.body, |_| None);
            }
            let questions = request.body["text"]["format"]["schema"]["properties"]
                .as_object()
                .unwrap();
            let answers: serde_json::Map<_, _> = questions
                .keys()
                .map(|name| (name.clone(), json!({"yes":0.95})))
                .collect();
            let judged = message(&json!({
                "type":"message","role":"assistant",
                "content":[{"type":"output_text","text":Value::Object(answers).to_string()}]
            }));
            // A slow judge must not hold up any message.
            let gate = held.take().expect("one question");
            return Reply::GatedRaw(String::new(), gate, judged);
        }
        if input.contains(DRAFT) && !input.contains("function_call_output") {
            return Reply::Raw(message(&json!({
                "type":"function_call","call_id":"k","name":"use_kit",
                "arguments":json!({"kit":"code"}).to_string()
            })));
        }
        Reply::Raw(answer())
    });
    let open = || {
        let mut command = command_to(root.path(), &writer.base_url());
        command
            .env("PSYCHE_FEELINGS", "off")
            .env("PSYCHE_PRESET", "companion");
        Rpc::open(command, "desk")
    };
    let talk = || -> Vec<Value> {
        let requests = writer.requests().into_iter().map(|r| r.body.clone());
        requests
            .filter(|body| body["text"]["format"]["type"] != "json_schema")
            .collect()
    };
    let noted = |words: &str| {
        let request = talk().pop().unwrap();
        let input = request["input"].to_string();
        let at = input.rfind(words).expect("the latest message");
        input[at..].contains("work of the kind code") && input[at..].contains("not coding")
    };

    let mut rpc = open();
    rpc.say(DRAFT);
    assert!(private(&writer).is_empty());
    rpc.say(WRONG);
    // The judge is still thinking, and the next message goes through.
    rpc.say("Shorter, please.");
    assert!(!noted("Shorter, please."));
    release.send(()).unwrap();
    let end = Instant::now() + Duration::from_secs(20);
    let learned = (0..).any(|n| {
        let words = format!("Turn number {n}.");
        rpc.say(&words);
        noted(&words) || Instant::now() > end
    });
    assert!(learned && noted("Turn number"));
    assert_eq!(private(&writer).len(), 1, "asked once");
    assert_eq!(rpc.ask(json!({"type":"rules"}))["rules"], json!([]));
    rpc.close();
    let mut rpc = open();
    rpc.say("Back again.");
    assert!(noted("Back again."));
    rpc.close();

    // What the provider caches never changed. Only the end grew.
    let requests = talk();
    let items = |request: &Value| -> Vec<String> {
        let input = request["input"].as_array().unwrap();
        input.iter().map(Value::to_string).collect()
    };
    for pair in requests.windows(2) {
        for part in ["instructions", "tools"] {
            assert_eq!(pair[0][part].to_string(), pair[1][part].to_string());
        }
        assert!(items(&pair[1]).starts_with(&items(&pair[0])));
    }
}

#[test]
fn a_mix_up_judged_after_the_case_changed_stays_out_of_the_new_case() {
    let root = tempfile::tempdir().unwrap();
    let alive = Arc::new(AtomicBool::new(false));
    let judge = alive.clone();
    let writer = MockGateway::concurrent(move |request| {
        let input = request.body["input"].to_string();
        let format = &request.body["text"]["format"];
        if format["type"] == "json_schema" {
            if !judge.load(Ordering::Relaxed) {
                return Reply::Busy(0);
            }
            if reading(&request.body) {
                return read_as(&request.body, |_| None);
            }
            let questions = format["schema"]["properties"].as_object().unwrap();
            let answers = questions
                .keys()
                .map(|name| (name.clone(), json!({"yes":0.95})));
            let answers = Value::Object(answers.collect()).to_string();
            return Reply::Raw(message(&json!({
                "type":"message","role":"assistant",
                "content":[{"type":"output_text","text":answers}]
            })));
        }
        let opened = input.matches("function_call_output").count();
        if (opened == 0 && input.contains("Draft a note"))
            || (opened == 1 && input.contains("Draft a letter"))
        {
            return Reply::Raw(message(&json!({
                "type":"function_call","call_id":format!("k{opened}"),"name":"use_kit",
                "arguments":json!({"kit":"code"}).to_string()
            })));
        }
        Reply::Raw(answer())
    });
    let mut command = command_to(root.path(), &writer.base_url());
    command
        .env("PSYCHE_ADAPTATION", "2")
        .env("PSYCHE_PRESET", "companion");
    let mut rpc = Rpc::open(command, "desk");
    rpc.say("Draft a note.");
    rpc.say("Treat the first as writing.");
    case(&mut rpc, "letters", "bo", "Bo");
    rpc.say("Draft a letter.");
    alive.store(true, Ordering::Relaxed);
    rpc.say("Treat the second as writing.");
    let end = Instant::now() + Duration::from_secs(20);
    let noted = (0..).find_map(|n| {
        rpc.say(&format!("Turn number {n}."));
        let requests = writer.requests();
        let talk = requests
            .iter()
            .rfind(|r| r.body["text"]["format"]["type"] != "json_schema");
        let input = talk.unwrap().body["input"].to_string();
        (input.contains("work of the kind code") || Instant::now() > end).then_some(input)
    });
    let noted = noted.unwrap();
    // A fast judge puts the hint beside more than one message.
    for hint in noted.split("work of the kind code").skip(1) {
        let hint = hint.split("\"}").next().unwrap();
        assert!(hint.contains("Treat the second as writing"), "{hint}");
    }
}

#[test]
fn words_without_a_command_correct_the_agent_and_take_it_back() {
    const ASKED: &str = "표 쓰지 말고 짧은 불릿으로만 답해";
    const AGAIN: &str = "이제 표 써도 돼";
    let root = tempfile::tempdir().unwrap();
    let writer = MockGateway::answering(|request| {
        if request.body["text"]["format"]["type"] != "json_schema" {
            return Reply::Raw(answer());
        }
        read_as(&request.body, |question| {
            let ends = question.contains("Does their new message end it");
            let about = |words: &str| question.contains(&format!("Sentence: \\\"{words}"));
            if ends && question.contains(&format!("New message: \\\"{AGAIN}")) {
                Some(json!({"yes":0.95}))
            } else if about(ASKED) {
                Some(json!({"choice":"correction","confidence":0.95}))
            } else {
                None
            }
        })
    });
    let mut command = command_to(root.path(), &writer.base_url());
    command.env("PSYCHE_FEELINGS", "off");
    let mut rpc = Rpc::open(command, "desk");
    let kept = |rpc: &mut Rpc, count: usize| {
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            let rules = rpc.ask(json!({"type":"rules"}))["rules"].clone();
            let engine = rpc.ask(json!({"type":"debug"}))["pieria"].clone();
            let read = engine.get("waiting").is_some_and(|waiting| *waiting == 0);
            if read && rules.as_array().unwrap().len() == count {
                return (rules, engine);
            }
            assert!(Instant::now() < end, "never {count}: {rules} {engine}");
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    // An ordinary task leaves nothing, and the engine still shows that it read it.
    rpc.say("이 버그 항상 나는데 고쳐줘");
    let (_, engine) = kept(&mut rpc, 0);
    assert_eq!(
        (&engine["messages"], &engine["noticed"]),
        (&json!(1), &json!(0))
    );
    // Without a judge of its own, the background model answers.
    assert_eq!(engine["model"], "deepseek-flash-latest", "{engine}");
    assert_eq!(engine["latest"]["model"], engine["model"], "{engine}");
    assert_eq!(engine["latest"]["step"], "judgment", "{engine}");
    assert_eq!(engine["latest"]["input"], 30, "{engine}");

    rpc.say(ASKED);
    let (rules, engine) = kept(&mut rpc, 1);
    assert_eq!(rules[0]["change"], ASKED, "{rules}");
    assert_eq!(rules[0]["state"], "case_only", "nobody approved it");
    assert_eq!(
        (&engine["messages"], &engine["noticed"]),
        (&json!(2), &json!(1))
    );
    assert_eq!(engine["correction"], ASKED);
    let last = |words: &str| {
        let requests = writer.requests().into_iter().map(|r| r.body.clone());
        let mut chat = requests.filter(|b| b["text"]["format"]["type"] != "json_schema");
        steers(&chat.next_back().unwrap(), words, ASKED)
    };
    rpc.say("Go on.");
    assert!(last("Go on."));
    rpc.say(AGAIN);
    kept(&mut rpc, 0);
    rpc.say("And now?");
    assert!(!last("And now?"));
}

/// Moirai and Pieria can both hold what one message said.
#[tokio::test]
async fn correcting_a_memory_by_tool_also_ends_the_rule_from_the_same_words() {
    use psys_outlets::{Owner, commit::RecordReader};
    let root = tempfile::tempdir().unwrap();
    let said = |words: &str, tool: &str, args: Value| {
        let call = message(&json!({
            "type":"function_call","call_id":"save","name":tool,"arguments":args.to_string()
        }));
        let gateway = Gateway::new(vec![call, answer()]);
        let output = command(root.path(), &gateway)
            .env("PSYCHE_ENGINES", "pieria,moirai")
            .env("PSYCHE_MIND", "off")
            .env("PSYCHE_CONTACTS", "off")
            .env("PSYCHE_FEELINGS", "off")
            .args(["run", "--model", "fixture", "--session", tool])
            .args(["--allow", "remember,correct", words])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    };
    let rules = || {
        let writer = writer();
        let mut rpc = Rpc::open(command(root.path(), &writer), "look");
        rpc.ask(json!({"type":"rules"}))["rules"].clone()
    };
    let old = "From now on, always use pnpm";
    said(
        old,
        "remember",
        json!({"quote":"always use pnpm","scope":"personal"}),
    );
    assert_eq!(rules()[0]["change"], old);

    let path = root.path().join("sessions/engines.json");
    let seat = psys_runtime::drive::seat::FileSeat::open(&path).unwrap();
    let owner = Owner::new("psyche", "local", "core").unwrap();
    let record = seat.read("moirai", &owner, 0, 10).await.unwrap();
    let record = record
        .iter()
        .rfind(|r| r.proposal.kind == "memory")
        .unwrap();
    let body: Value = serde_json::from_str(&record.proposal.body.0).unwrap();
    let fact = &body["facts"][0];
    let place = json!({"record":record.seq,"message":fact["message"],
        "start":fact["start"],"end":fact["end"]});
    drop(seat);
    said(
        "No, we use bun here",
        "correct",
        json!({"old":place,"quote":"we use bun here"}),
    );
    assert_eq!(rules(), json!([]), "pnpm must not stand beside bun");
}

#[test]
fn a_child_gets_the_rules_for_work_and_nothing_of_how_the_agent_speaks() {
    let root = tempfile::tempdir().unwrap();
    let task = json!({"name":"clerk","task":"Add up the invoices.","mode":"read_only"});
    let call = json!({"type":"function_call","call_id":"split","name":"delegate",
        "arguments":task.to_string()});
    let mut replies = vec![answer(); 2];
    replies.push(message(&call));
    replies.extend(vec![answer(); 6]);
    let writer = Gateway::new(replies);
    let mut command = command(root.path(), &writer);
    command
        .env("PSYCHE_ADAPTATION", "2")
        .env("PSYCHE_APPROVALS", "workspace");
    let mut rpc = Rpc::open(command, "books");
    let seq = rpc.say("The totals are hard to read.");
    correct(&mut rpc, seq, "personal", "direct");
    let seq = rpc.say("You sound like a form.");
    let tone = "Speak like an old sailor.";
    let rules =
        rpc.ask(json!({"type":"correct","seq":seq,"kind":"tone","change":tone,"origin":"direct"}));
    assert_eq!(rules["type"], "rules", "{rules}");
    // No door is open and no goal, so the task would go out as it is.
    rpc.say("Split the work.");
    rpc.close();
    let requests = writer.requests();
    let asked = requests[2]["input"].to_string();
    assert!(asked.contains(CHANGE) && asked.contains(tone), "{asked}");
    let told = requests[3].to_string();
    assert!(told.contains("Add up the invoices."), "{told}");
    assert!(told.contains(CHANGE), "{told}");
    assert!(!told.contains(tone), "{told}");
}
