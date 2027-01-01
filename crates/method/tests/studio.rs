// SPDX-License-Identifier: AGPL-3.0-only
//! Making a scenario, trying it, and turning it on and off.

use std::collections::{BTreeMap, BTreeSet};
use std::pin::pin;
use std::sync::Mutex;
use std::task::{Context, Poll, Waker};

use psys_method::kit;
use psys_method::pack::Packs;
use psys_method::studio::{
    Act, Available, Check, Clearance, Content, Definition, Delivery, Effect, Kept, Limits, Look,
    Looked, Part, Probe, Problem, Refused, Rehearsal, Run, Schedule, State, Step, Studio, Tool,
    Trace, Traced, Trial, Why,
};

fn set(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|name| (*name).into()).collect()
}

/// A probe that answers at once needs no runtime.
fn now<T>(future: impl Future<Output = T>) -> T {
    match pin!(future).poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(value) => value,
        Poll::Pending => panic!("the probe did not answer at once"),
    }
}

fn step(id: &str, uses: Option<&str>, needs: &[&str]) -> Step {
    Step {
        id: id.into(),
        task: format!("Do the {id}"),
        uses: uses.map(Into::into),
        needs: set(needs),
        gives: set(&[id]),
        delivery: None,
    }
}

/// "Sort the mail of our clients every Friday and send me the result."
fn friday() -> Definition {
    let mut send = step("send", Some("mail.send"), &["digest"]);
    send.delivery = Some(to(&["me@desk.example"]));
    Definition {
        id: "friday-mail".into(),
        name: "Client mail on Friday".into(),
        schedule: Some(Schedule {
            expression: "0 17 * * 5".into(),
            zone: "Asia/Seoul".into(),
        }),
        connections: set(&["mail"]),
        tools: set(&["mail.read", "mail.send"]),
        packs: set(&[]),
        steps: vec![
            send,
            step("digest", None, &["inbox"]),
            step("inbox", Some("mail.read"), &[]),
        ],
        limits: Limits {
            rounds: 1,
            minutes: 10,
            tokens: 20_000,
        },
        until: vec![Check::Artifact("digest".into())],
    }
}

fn to(recipients: &[&str]) -> Delivery {
    Delivery {
        to: set(recipients),
        content: Content::From(set(&["digest"])),
    }
}

/// A host whose product asks before mail and payments go out.
fn desk() -> Available {
    let tool = |effect, asks| Tool { effect, asks };
    Available {
        connections: set(&["mail", "bank"]),
        tools: BTreeMap::from([
            ("mail.read".into(), tool(Effect::Reads, false)),
            ("file.save".into(), tool(Effect::Writes, false)),
            ("mail.send".into(), tool(Effect::Sends, true)),
            ("bank.pay".into(), tool(Effect::Acts, true)),
        ]),
        packs: set(&["general"]),
    }
}

/// Everything the probe was asked for.
#[derive(Default)]
struct Desk {
    asked: Mutex<Vec<(String, Option<String>)>>,
    broken: bool,
}

impl Probe for Desk {
    fn look<'a>(&'a self, look: Look<'a>) -> Looked<'a> {
        Box::pin(async move {
            let asked = (look.step().into(), look.tool().map(Into::into));
            self.asked.lock().unwrap().push(asked);
            if self.broken && look.tool().is_some() {
                return Err("the mailbox is locked".into());
            }
            let seen: Vec<_> = look.inputs().values().copied().collect();
            Ok(format!("{}({})", look.step(), seen.join(",")))
        })
    }
}

fn tried(studio: &Studio, id: &str) -> Rehearsal {
    now(studio.dry_run(id, &desk(), &Desk::default())).unwrap()
}

fn turn_on(studio: &mut Studio, definition: Definition) {
    let id = definition.id.clone();
    studio.draft(definition).unwrap();
    let rehearsal = tried(studio, &id);
    studio.activate(&id, &desk(), &rehearsal).unwrap();
}

fn mail<'a>(to: &'a [&'a str]) -> Act<'a> {
    Act {
        step: "send",
        tool: "mail.send",
        to,
        text: "Two clients wrote.",
        from: &["digest"],
    }
}

fn cleared(studio: &Studio, run: &Run, act: Act<'_>) -> Clearance {
    studio.clear(run, act, &desk()).unwrap()
}

fn needs(why: Why) -> Clearance {
    Clearance::NeedsApproval(why)
}

/// done_when: turning a scenario on runs no act that needs an approval.
#[test]
fn turning_a_scenario_on_approves_none_of_its_acts() {
    let mut definition = friday();
    definition.connections.insert("bank".into());
    definition.tools.insert("bank.pay".into());
    let pay = step("pay", Some("bank.pay"), &["digest"]);
    definition.steps.push(pay);
    let mut studio = Studio::default();
    turn_on(&mut studio, definition);
    let kept = studio.get("friday-mail").unwrap();
    assert!(matches!(kept.state(), State::On(_)));
    assert!(kept.agreed().is_empty());

    let run = studio.begin("friday-mail", &desk()).unwrap();
    // The recipient is written in the scenario, and no person agreed to it.
    let act = mail(&["me@desk.example"]);
    assert_eq!(cleared(&studio, &run, act), needs(Why::NotAgreed));
    let pay = Act {
        step: "pay",
        tool: "bank.pay",
        ..act
    };
    assert_eq!(cleared(&studio, &run, pay), needs(Why::NotAgreed));

    // Agreeing to the mail says nothing about the payment.
    let terms = to(&["me@desk.example"]);
    studio.agree("friday-mail", "send", &terms).unwrap();
    assert_eq!(cleared(&studio, &run, act), Clearance::Agreed);
    assert_eq!(cleared(&studio, &run, pay), needs(Why::NotAgreed));
}

/// done_when: an agreed regular delivery goes out without a question, and
/// stops when the recipient changes.
#[test]
fn an_agreed_delivery_goes_out_and_another_recipient_stops_it() {
    let mut studio = Studio::default();
    turn_on(&mut studio, friday());
    let terms = to(&["me@desk.example"]);
    studio.agree("friday-mail", "send", &terms).unwrap();
    assert_eq!(studio.get("friday-mail").unwrap().agreed(), ["send"]);

    for _friday in 0..3 {
        let run = studio.begin("friday-mail", &desk()).unwrap();
        let act = mail(&["me@desk.example"]);
        assert_eq!(cleared(&studio, &run, act), Clearance::Agreed);
    }
    let run = studio.begin("friday-mail", &desk()).unwrap();
    for other in [
        &["rival@else.example"][..],
        &["me@desk.example", "rival@else.example"],
        &[],
    ] {
        assert_eq!(cleared(&studio, &run, mail(other)), needs(Why::Recipient));
    }
    for from in [&["digest", "inbox"][..], &[]] {
        let act = Act {
            from,
            ..mail(&["me@desk.example"])
        };
        assert_eq!(cleared(&studio, &run, act), needs(Why::Content));
    }

    // A revision with a new recipient asks again. The one that is on goes on.
    let mut revised = friday();
    revised.steps[0].delivery = Some(to(&["boss@desk.example"]));
    assert_eq!(studio.revise(revised).unwrap().latest().number, 2);
    assert!(studio.get("friday-mail").unwrap().agreed().is_empty());
    let run = studio.begin("friday-mail", &desk()).unwrap();
    assert_eq!(run.version().number, 1);
    let act = mail(&["me@desk.example"]);
    assert_eq!(cleared(&studio, &run, act), Clearance::Agreed);

    let rehearsal = tried(&studio, "friday-mail");
    studio.activate("friday-mail", &desk(), &rehearsal).unwrap();
    let run = studio.begin("friday-mail", &desk()).unwrap();
    let act = mail(&["boss@desk.example"]);
    assert_eq!(cleared(&studio, &run, act), needs(Why::NotAgreed));
}

#[test]
fn an_agreement_covers_only_what_the_person_saw() {
    let mut studio = Studio::default();
    turn_on(&mut studio, friday());
    let terms = to(&["me@desk.example"]);
    let wrong = to(&["rival@else.example"]);
    for (step, terms) in [("send", &wrong), ("digest", &terms), ("none", &terms)] {
        let refused = studio.agree("friday-mail", step, terms);
        assert_eq!(refused, Err(Refused::Terms(step.into())));
    }
    studio.agree("friday-mail", "send", &terms).unwrap();

    // What does not shape the delivery can change without a question.
    let mut revised = friday();
    revised.name = "Mail on Friday".into();
    revised.limits.minutes = 20;
    revised.steps.push(step("notes", None, &[]));
    studio.revise(revised).unwrap();
    assert_eq!(studio.get("friday-mail").unwrap().agreed(), ["send"]);

    // A step that writes the content, or the time, does shape it.
    let mut other_words = friday();
    other_words.steps[1].task = "Copy every message in full".into();
    let mut other_time = friday();
    other_time.schedule.as_mut().unwrap().expression = "* * * * *".into();
    for changed in [other_words, other_time] {
        studio.revise(changed).unwrap();
        assert!(studio.get("friday-mail").unwrap().agreed().is_empty());
    }

    // Taking it back also counts for a run that is under way.
    let run = studio.begin("friday-mail", &desk()).unwrap();
    let act = mail(&["me@desk.example"]);
    assert_eq!(cleared(&studio, &run, act), Clearance::Agreed);
    studio.take_back("friday-mail", "send").unwrap();
    assert_eq!(cleared(&studio, &run, act), needs(Why::NotAgreed));
}

#[test]
fn agreed_words_are_sent_as_they_are_or_not_at_all() {
    let mut definition = friday();
    let words = Delivery {
        to: set(&["me@desk.example"]),
        content: Content::Exactly("Two clients wrote.".into()),
    };
    definition.steps[0].delivery = Some(words.clone());
    let mut studio = Studio::default();
    turn_on(&mut studio, definition);
    studio.agree("friday-mail", "send", &words).unwrap();
    let run = studio.begin("friday-mail", &desk()).unwrap();
    let act = mail(&["me@desk.example"]);
    assert_eq!(cleared(&studio, &run, act), Clearance::Agreed);
    let text = "Three clients wrote.";
    assert_eq!(
        cleared(&studio, &run, Act { text, ..act }),
        needs(Why::Content)
    );
}

/// 0010: a scenario adds no question that the product does not have.
#[test]
fn a_product_that_asks_for_nothing_is_asked_nothing() {
    let mut open = desk();
    for tool in open.tools.values_mut() {
        tool.asks = false;
    }
    let mut studio = Studio::default();
    turn_on(&mut studio, friday());
    let run = studio.begin("friday-mail", &open).unwrap();
    let act = mail(&["anyone@else.example"]);
    assert_eq!(studio.clear(&run, act, &open), Ok(Clearance::Open));
    // An agreement takes questions away. It never brings one.
    let terms = to(&["me@desk.example"]);
    studio.agree("friday-mail", "send", &terms).unwrap();
    assert_eq!(studio.clear(&run, act, &open), Ok(Clearance::Open));
}

/// done_when: nothing goes out during a dry run.
#[test]
fn a_dry_run_hands_over_no_tool_that_writes_sends_or_acts() {
    let mut definition = friday();
    definition.tools.extend(set(&["bank.pay", "file.save"]));
    definition.steps.extend([
        step("pay", Some("bank.pay"), &["digest"]),
        step("save", Some("file.save"), &["digest"]),
        step("recap", None, &["save", "inbox"]),
    ]);
    let mut studio = Studio::default();
    studio.draft(definition).unwrap();
    // Even with an agreement the delivery stays at home.
    let terms = to(&["me@desk.example"]);
    studio.agree("friday-mail", "send", &terms).unwrap();
    let probe = Desk::default();
    let rehearsal = now(studio.dry_run("friday-mail", &desk(), &probe)).unwrap();
    assert!(rehearsal.passed());

    let asked = probe.asked.into_inner().unwrap();
    let asked: Vec<_> = asked
        .iter()
        .map(|(step, tool)| (step.as_str(), tool.as_deref()))
        .collect();
    assert_eq!(
        asked,
        [
            ("inbox", Some("mail.read")),
            ("digest", None),
            ("recap", None)
        ]
    );
    let result = |id: &str| {
        let found = rehearsal.steps.iter().find(|tried| tried.step == id);
        &found.unwrap().result
    };
    for (id, effect) in [
        ("send", Effect::Sends),
        ("pay", Effect::Acts),
        ("save", Effect::Writes),
    ] {
        let Trial::Withheld {
            effect: withheld,
            inputs,
            delivery,
            ..
        } = result(id)
        else {
            panic!("{id} was not withheld");
        };
        assert_eq!(*withheld, effect);
        // The person sees what would have gone out, and to whom.
        assert_eq!(inputs["digest"], "digest(inbox())");
        assert_eq!(delivery.is_some(), id == "send");
    }
    assert!(matches!(result("recap"), Trial::Found(text) if text == "recap(inbox())"));
}

#[test]
fn only_a_dry_run_of_this_version_that_reached_its_end_turns_it_on() {
    let mut studio = Studio::default();
    studio.draft(friday()).unwrap();
    let broken = Desk {
        broken: true,
        ..Desk::default()
    };
    let failed = now(studio.dry_run("friday-mail", &desk(), &broken)).unwrap();
    let results: Vec<_> = failed.steps.iter().map(|tried| &tried.result).collect();
    let locked = Trial::Failed("the mailbox is locked".into());
    assert_eq!(results, [&locked, &Trial::NotReached, &Trial::NotReached]);
    let refused = studio.activate("friday-mail", &desk(), &failed);
    assert_eq!(refused, Err(Refused::Failed("friday-mail".into())));

    let old = tried(&studio, "friday-mail");
    let mut revised = friday();
    revised.steps[1].task = "Write a longer digest".into();
    studio.revise(revised).unwrap();
    let refused = studio.activate("friday-mail", &desk(), &old);
    assert_eq!(refused, Err(Refused::Untried("friday-mail".into())));
    assert!(matches!(
        studio.get("friday-mail").unwrap().state(),
        State::Draft
    ));
    let new = tried(&studio, "friday-mail");
    studio.activate("friday-mail", &desk(), &new).unwrap();
}

/// done_when: a scenario with a connection that is not there stays off and
/// says what is missing.
#[test]
fn what_is_missing_is_named_and_keeps_the_scenario_off() {
    let mut studio = Studio::default();
    studio.draft(friday()).unwrap();
    let rehearsal = tried(&studio, "friday-mail");
    let mut poor = desk();
    poor.connections.remove("mail");
    poor.tools.remove("mail.read");
    let missing = |part, name: &str| Problem::Missing {
        part,
        name: name.into(),
    };
    let wanted = vec![
        missing(Part::Connection, "mail"),
        missing(Part::Tool, "mail.read"),
    ];
    assert_eq!(studio.validate("friday-mail", &poor).unwrap(), wanted);
    let refused = studio
        .activate("friday-mail", &poor, &rehearsal)
        .unwrap_err();
    assert_eq!(
        refused.to_string(),
        r#"there is no connection "mail"; there is no tool "mail.read""#
    );
    assert!(studio.begin("friday-mail", &desk()).is_err());
    let probe = Desk::default();
    assert!(now(studio.dry_run("friday-mail", &poor, &probe)).is_err());
    assert!(probe.asked.into_inner().unwrap().is_empty());

    // A connection that goes away later stops the next run, by name.
    studio.activate("friday-mail", &desk(), &rehearsal).unwrap();
    let refused = studio.begin("friday-mail", &poor).unwrap_err();
    assert_eq!(refused, Refused::Problems(wanted));
    assert!(studio.begin("friday-mail", &desk()).is_ok());

    let mut general = friday();
    general.packs = set(&["general", "harbour"]);
    let problems = general.problems(&desk());
    assert_eq!(problems, [missing(Part::Pack, "harbour")]);
}

/// done_when: a scenario that was turned off is not started again, and the
/// others go on.
#[test]
fn a_scenario_turned_off_does_not_start_again_and_the_others_do() {
    let mut studio = Studio::default();
    turn_on(&mut studio, friday());
    let monday = Definition {
        id: "monday-mail".into(),
        ..friday()
    };
    turn_on(&mut studio, monday);
    studio.retire("friday-mail").unwrap();
    for _next in 0..2 {
        let refused = studio.begin("friday-mail", &desk()).unwrap_err();
        assert_eq!(refused, Refused::Off("friday-mail".into()));
        assert!(studio.begin("monday-mail", &desk()).is_ok());
    }
    let rehearsal = tried(&studio, "friday-mail");
    studio.activate("friday-mail", &desk(), &rehearsal).unwrap();
    assert!(studio.begin("friday-mail", &desk()).is_ok());
}

#[test]
fn a_definition_that_cannot_run_says_where() {
    let found = |edit: &dyn Fn(&mut Definition)| {
        let mut definition = friday();
        edit(&mut definition);
        definition.problems(&desk())
    };
    assert_eq!(found(&|_| {}), []);
    let cycle = found(&|d| {
        d.steps[2].needs = set(&["digest"]);
    });
    // The step that only waits for the cycle is not part of it.
    let names = vec!["digest".into(), "inbox".into()];
    assert_eq!(cycle, [Problem::Cycle(names)]);
    assert_eq!(
        found(&|d| d.steps[2].needs = set(&["inbox"])),
        [Problem::Cycle(vec!["inbox".into()])]
    );
    assert_eq!(
        found(&|d| d.steps[2].needs = set(&["post"])),
        [Problem::UnknownStep {
            step: "inbox".into(),
            names: "post".into()
        }]
    );
    let many = |n: usize| {
        found(&|d| {
            let more = (d.steps.len()..n).map(|i| step(&format!("s{i}"), None, &[]));
            let more: Vec<_> = more.collect();
            d.steps.extend(more);
        })
    };
    // Neither the number of steps nor a limit is a fault.
    assert_eq!(many(200), []);
    assert_eq!(found(&|d| d.limits.rounds = 1_000), []);
    assert_eq!(found(&|d| d.limits = Limits::default()), []);
    let empty = found(&|d| {
        d.steps.clear();
        d.until = vec![Check::Judgment("it is good".into())];
    });
    assert_eq!(empty, [Problem::NoSteps]);
    assert_eq!(found(&|d| d.until.clear()), [Problem::NoEnd]);
    assert_eq!(
        found(&|d| d.until = vec![Check::Artifact("film".into())]),
        [Problem::NoArtifact("film".into())]
    );
    assert_eq!(
        found(&|d| d.steps.push(step("inbox", None, &[]))),
        [Problem::Twice("inbox".into())]
    );
    assert_eq!(
        found(&|d| {
            d.tools.remove("mail.read");
        }),
        [Problem::Unlisted {
            step: "inbox".into(),
            tool: "mail.read".into()
        }]
    );
    // Only a message can be agreed beforehand, never a payment.
    assert_eq!(
        found(&|d| {
            d.tools.insert("bank.pay".into());
            d.steps[0].uses = Some("bank.pay".into());
        }),
        [Problem::NotSending("send".into())]
    );
    assert_eq!(
        found(&|d| d.steps[0].needs = set(&["inbox"])),
        [Problem::NotWaiting {
            step: "send".into(),
            source_step: "digest".into()
        }]
    );
    assert_eq!(
        found(&|d| d.steps[0].delivery.as_mut().unwrap().to.clear()),
        [Problem::NoRecipient("send".into())]
    );
}

#[test]
fn a_scenario_without_limits_loads_and_runs_until_its_end() {
    /// The rounds a core goes through when the result is good in round `good`.
    fn rounds(limits: &Limits, good: u32) -> u32 {
        let mut used = Limits::default();
        while used.rounds < good && !limits.reached(&used) {
            used.rounds += 1;
            used.minutes += 60;
            used.tokens += 1_000_000;
        }
        used.rounds
    }
    let mut stored = serde_json::to_value(friday()).unwrap();
    for limits in [
        Some(serde_json::json!({"rounds":0,"minutes":0,"tokens":0})),
        Some(serde_json::json!({})),
        None,
    ] {
        let fields = stored.as_object_mut().unwrap();
        fields.remove("limits");
        fields.extend(limits.map(|limits| ("limits".into(), limits)));
        let definition: Definition = serde_json::from_value(stored.clone()).unwrap();
        assert_eq!(definition.limits, Limits::default());
        let mut studio = Studio::default();
        studio.draft(definition).unwrap();
        let rehearsal = tried(&studio, "friday-mail");
        studio.activate("friday-mail", &desk(), &rehearsal).unwrap();
        let run = studio.begin("friday-mail", &desk()).unwrap();
        // Zero neither ends a run before its first round nor at any later one.
        assert_eq!(rounds(&run.version().definition.limits, 500), 500);
    }
    // A limit that the person set still holds.
    let only = |rounds, minutes, tokens| Limits {
        rounds,
        minutes,
        tokens,
    };
    assert_eq!(rounds(&only(3, 0, 0), 500), 3);
    assert_eq!(rounds(&only(0, 120, 0), 500), 2);
    assert_eq!(rounds(&only(0, 0, 4_000_000), 500), 4);
}

#[test]
fn a_finished_run_becomes_a_draft_without_its_dead_ends_or_approvals() {
    let traced = |step: Step, done| Traced { step, done };
    let mut send = friday().steps[0].clone();
    send.needs = set(&["polish"]);
    let mut polish = step("polish", Some("file.save"), &["digest"]);
    polish.task = "This never worked".into();
    let mut trace = Trace {
        finished: true,
        connections: set(&["mail"]),
        packs: set(&[]),
        limits: friday().limits,
        steps: vec![
            traced(step("inbox", Some("mail.read"), &[]), false),
            traced(step("inbox", Some("mail.read"), &[]), true),
            traced(step("digest", None, &["inbox"]), true),
            traced(polish, false),
            traced(send, true),
        ],
        until: friday().until,
    };
    let mut studio = Studio::default();
    let kept = studio.from_run("friday-mail", "Mail", &trace).unwrap();
    assert!(matches!(kept.state(), State::Draft));
    assert!(kept.agreed().is_empty());
    let definition = &kept.latest().definition;
    assert_eq!(definition.tools, set(&["mail.read", "mail.send"]));
    let steps: Vec<_> = definition
        .steps
        .iter()
        .map(|step| (step.id.as_str(), step.needs.clone()))
        .collect();
    let wanted = [
        ("inbox", set(&[])),
        ("digest", set(&["inbox"])),
        ("send", set(&["digest"])),
    ];
    assert_eq!(steps, wanted);
    assert_eq!(studio.validate("friday-mail", &desk()).unwrap(), []);

    let again = studio.from_run("friday-mail", "Mail", &trace).unwrap_err();
    assert_eq!(again, Refused::Taken("friday-mail".into()));
    trace.finished = false;
    let unfinished = studio.from_run("other", "Mail", &trace).unwrap_err();
    assert_eq!(unfinished, Refused::Unfinished);
}

#[test]
fn a_saved_studio_opens_as_it_was_and_an_empty_one_stays_empty() {
    assert!(Packs::default().scenarios().unwrap().is_empty());
    assert_eq!(Studio::default().list().count(), 0);

    let mut studio = Studio::default();
    turn_on(&mut studio, friday());
    let terms = to(&["me@desk.example"]);
    studio.agree("friday-mail", "send", &terms).unwrap();
    let rows: Vec<String> = studio
        .list()
        .map(|kept| serde_json::to_string(kept).unwrap())
        .collect();
    let rows = rows
        .iter()
        .map(|row| serde_json::from_str::<Kept>(row).unwrap());
    let studio: Studio = rows.collect();
    let run = studio.begin("friday-mail", &desk()).unwrap();
    let act = mail(&["me@desk.example"]);
    assert_eq!(cleared(&studio, &run, act), Clearance::Agreed);
    let definition = &run.version().definition;
    assert_eq!(
        definition.checks(),
        [kit::Check::NonEmptyArtifact("digest")]
    );

    let mut studio = studio;
    let named = Definition {
        id: "on Friday".into(),
        ..friday()
    };
    assert_eq!(
        studio.draft(named).unwrap_err(),
        Refused::Name("on Friday".into())
    );
}

/// An agreement only takes questions away: for every act, tool and rule of the
/// product, and for every agreement that a person can give or take back.
#[test]
fn no_agreement_ever_adds_a_question() {
    let names: [&[&str]; 4] = [
        &[],
        &["me@desk.example"],
        &["else@far.example"],
        &["me@desk.example", "else@far.example"],
    ];
    let sources: [&[&str]; 3] = [&[], &["digest"], &["inbox"]];
    let effects = [Effect::Reads, Effect::Writes, Effect::Sends, Effect::Acts];
    let terms = to(&["me@desk.example"]);
    let mut seen = BTreeSet::new();
    for (effect, asks) in effects.iter().flat_map(|e| [(*e, false), (*e, true)]) {
        let mut rules = desk();
        for tool in rules.tools.values_mut() {
            *tool = Tool { effect, asks };
        }
        let mut plain = Studio::default();
        turn_on(&mut plain, friday());
        let mut agreed = plain.clone();
        agreed.agree("friday-mail", "send", &terms).unwrap();
        let run = plain.begin("friday-mail", &desk()).unwrap();
        for tool in ["mail.read", "file.save", "mail.send", "bank.pay"] {
            for step in ["send", "digest", "inbox"] {
                for (to, from) in names.iter().flat_map(|to| sources.map(|from| (*to, from))) {
                    let act = Act {
                        step,
                        tool,
                        to,
                        text: "Two clients wrote.",
                        from,
                    };
                    let before = plain.clear(&run, act, &rules).unwrap();
                    let after = agreed.clear(&run, act, &rules).unwrap();
                    let question = |clearance| matches!(clearance, Clearance::NeedsApproval(_));
                    assert_eq!(question(before), asks, "{act:?}");
                    assert!(question(before) || after == before, "{act:?}: {after:?}");
                    // Only the delivery itself, to those and with that content.
                    let same = effect == Effect::Sends && step == "send" && tool == "mail.send";
                    let fits = same && to == ["me@desk.example"] && from == ["digest"];
                    assert_eq!(
                        after == Clearance::Agreed,
                        asks && fits,
                        "{act:?}: {after:?}"
                    );
                    seen.insert(format!("{after:?}"));
                }
            }
        }
    }
    assert_eq!(seen.len(), 5, "{seen:?}");
}
