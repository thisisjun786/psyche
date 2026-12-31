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
        command.env("PSYCHE_ADAPTATION", "2").env(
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
    let mut rpc = Rpc::open(command(desk.root.path(), &desk.writer), "books");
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
    for private in ["Dana", "cello", "old friends", CHANGE] {
        assert!(parent.contains(private), "{private}");
        for worker in [&requests[2], &requests[4]] {
            assert!(!worker.to_string().contains(private), "{private} {worker}");
        }
    }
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
