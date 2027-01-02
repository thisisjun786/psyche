// SPDX-License-Identifier: AGPL-3.0-only
//! One test for each rule of the gate. Removing or turning around a rule must
//! fail here, in the crate that owns it.
use super::*;
use psys_types::{Act, Owner};
use std::sync::{Mutex, MutexGuard};

/// What the host answers now. A test changes it between a decision and release.
#[derive(Clone)]
struct Policy {
    may: fn(&SessionKey, &Call, bool) -> Option<bool>,
    program: Option<bool>,
    personal: fn(&SessionKey) -> bool,
    standing: bool,
    resume: bool,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            may: |_, _, _| Some(true),
            program: Some(true),
            personal: |_| false,
            standing: false,
            resume: false,
        }
    }
}

#[derive(Clone, Default)]
struct Host(Arc<Mutex<Policy>>);

impl Host {
    fn now(&self) -> MutexGuard<'_, Policy> {
        self.0.lock().unwrap()
    }
}

impl Rules for Host {
    fn may(&self, who: &SessionKey, call: &Call, said_yes: bool) -> Option<bool> {
        let may = self.now().may;
        may(who, call, said_yes)
    }
    fn may_program(&self, _: &SessionKey, _: &Call) -> Option<bool> {
        self.now().program
    }
    fn in_persons_name(&self, who: &SessionKey, _: &Call) -> bool {
        (self.now().personal)(who)
    }
    fn standing_grant(&self, _: &SessionKey, _: &Call) -> bool {
        self.now().standing
    }
    fn may_resume(&self, _: &SessionKey, _: &Call) -> bool {
        self.now().resume
    }
}

/// Every default of the trait, over a policy that allows what was confirmed.
struct Plain(fn(bool) -> Option<bool>);

impl Rules for Plain {
    fn may(&self, _: &SessionKey, _: &Call, said_yes: bool) -> Option<bool> {
        (self.0)(said_yes)
    }
}

const RUN: RunId = RunId(3);

fn gate(policy: Policy) -> (Gate, Host) {
    let host = Host(Arc::new(Mutex::new(policy)));
    (Gate::new(Box::new(host.clone())), host)
}

fn key(person: &str, name: &str) -> SessionKey {
    SessionKey {
        owner: Owner::new("desk", person, "agent").unwrap(),
        name: name.into(),
    }
}

fn parent() -> SessionKey {
    key("ann", "parent")
}

fn child() -> SessionKey {
    key("ann", "child")
}

fn call(kind: Kind) -> Call {
    Call {
        act: Act {
            id: 1,
            rev: 2,
            kind,
        },
        tool: "send".into(),
        args: "{\"to\":\"Mina\"}".into(),
    }
}

fn outward() -> Call {
    call(Kind::Outward)
}

/// `Some(allowed)`, or `None` for a question to the person.
fn said(decision: &Decision) -> Option<bool> {
    match decision {
        Decision::Allowed(_) => Some(true),
        Decision::Denied => Some(false),
        Decision::Ask => None,
    }
}

fn token(decision: Decision) -> Allowed {
    match decision {
        Decision::Allowed(token) => token,
        other => panic!("not allowed: {other:?}"),
    }
}

/// Only a confirmed act may run. Anything else is a question.
fn confirmed(_: &SessionKey, _: &Call, said_yes: bool) -> Option<bool> {
    said_yes.then_some(true)
}

#[test]
fn the_digest_covers_the_run_the_kind_the_tool_and_the_arguments() {
    let usual = fingerprint(RUN, &outward());
    assert_eq!(usual, fingerprint(RUN, &outward()));
    let mut others = vec![fingerprint(RunId(4), &outward())];
    for kind in [Kind::Read, Kind::Child] {
        others.push(fingerprint(RUN, &call(kind)));
    }
    for (tool, args) in [
        ("mail", "{\"to\":\"Mina\"}"),
        ("send", "{\"to\":\"Minji\"}"),
        // The same bytes with the border elsewhere.
        ("send{", "\"to\":\"Mina\"}"),
    ] {
        others.push(fingerprint(
            RUN,
            &Call {
                tool: tool.into(),
                args: args.into(),
                ..outward()
            },
        ));
    }
    others.push(usual);
    let all = others.len();
    others.sort();
    others.dedup();
    assert_eq!(others.len(), all);
    // The act number and revision are checked apart from it.
    let mut later = outward();
    (later.act.id, later.act.rev) = (8, 9);
    assert_eq!(fingerprint(RUN, &later), usual);
}

#[test]
fn the_policy_decides_and_a_token_says_what_it_is_for() {
    for answer in [Some(true), Some(false), None] {
        let (gate, host) = gate(Policy::default());
        host.now().may = match answer {
            Some(true) => |_, _, _| Some(true),
            Some(false) => |_, _, _| Some(false),
            None => |_, _, _| None,
        };
        let decision = gate.decide(&parent(), RUN, outward(), None);
        assert_eq!(said(&decision), answer);
    }
    let (gate, _) = gate(Policy::default());
    let token = token(gate.decide(&parent(), RUN, outward(), None));
    assert_eq!(token.gate(), gate.id());
    assert_eq!(token.session(), &parent());
    assert_eq!(token.run(), RUN);
    assert_eq!(token.call(), &outward());
}

#[test]
fn an_answer_confirms_only_the_exact_act_it_was_given_for() {
    let (gate, host) = gate(Policy {
        may: confirmed,
        ..Policy::default()
    });
    let given = Answer::new(&parent(), RUN, &outward());
    let decide = |answer: &Answer| {
        let decision = gate.decide(&parent(), RUN, outward(), Some(answer));
        said(&decision)
    };
    assert_eq!(said(&gate.decide(&parent(), RUN, outward(), None)), None);
    assert_eq!(decide(&given), Some(true));

    let wrong = [
        Answer {
            session: child(),
            ..given.clone()
        },
        Answer {
            session: key("bob", "parent"),
            ..given.clone()
        },
        Answer {
            run: RunId(4),
            ..given.clone()
        },
        Answer {
            id: 7,
            ..given.clone()
        },
        Answer {
            rev: 7,
            ..given.clone()
        },
        Answer {
            print: [0; 32],
            ..given.clone()
        },
    ];
    for answer in &wrong {
        assert_eq!(decide(answer), None, "{answer:?}");
    }
    // Nor does a blanket grant stand in for the answer that did not fit.
    host.now().may = |_, _, _| Some(true);
    for answer in &wrong {
        assert_eq!(decide(answer), None, "{answer:?}");
    }
    assert_eq!(decide(&given), Some(true));
    // A refusal stays one, whatever was answered.
    host.now().may = |_, _, _| Some(false);
    assert_eq!(decide(&given), Some(false));
    assert_eq!(decide(&wrong[0]), Some(false));
}

#[test]
fn an_act_in_the_persons_name_needs_the_answer_to_its_final_draft() {
    let (gate, host) = gate(Policy {
        personal: |_| true,
        standing: true,
        resume: true,
        ..Policy::default()
    });
    // The policy allows everything, and it still asks.
    assert_eq!(said(&gate.decide(&parent(), RUN, outward(), None)), None);
    let given = Answer::new(&parent(), RUN, &outward());
    let allowed = token(gate.decide(&parent(), RUN, outward(), Some(&given)));

    // Release needs the draft that the worker holds, and it must be the same.
    let release = gate.recheck(&allowed, None);
    assert!(release(Some(&outward())));
    assert!(!release(None));
    let mut changed = outward();
    changed.args = "{\"to\":\"Minji\"}".into();
    assert!(!release(Some(&changed)));

    // No restart, child or program can supply that answer.
    assert!(!gate.may_resume(&parent(), &outward()));
    assert_eq!(said(&gate.resume(&parent(), RUN, outward())), None);
    for personal in [
        (|who| who.name == "parent") as fn(&SessionKey) -> bool,
        |who| who.name == "child",
    ] {
        host.now().personal = personal;
        let (parent, child) = (&parent(), &child());
        let child_call = gate.decide_child(parent, child, RUN, outward());
        assert_eq!(said(&child_call), Some(false));
        let program = gate.decide_program(parent, child, RUN, outward());
        assert_eq!(said(&program), Some(false));
        let resumed = gate.resume_child(parent, child, RUN, outward());
        assert_eq!(said(&resumed), Some(false));
    }
    // A refusal is no question.
    host.now().personal = |_| true;
    host.now().may = |_, _, _| Some(false);
    let refused = gate.decide(&parent(), RUN, outward(), None);
    assert_eq!(said(&refused), Some(false));
}

#[test]
fn an_earlier_approval_goes_on_only_with_a_grant_to_resume() {
    let (gate, host) = gate(Policy {
        may: confirmed,
        ..Policy::default()
    });
    assert!(!gate.may_resume(&parent(), &outward()));
    assert_eq!(said(&gate.resume(&parent(), RUN, outward())), None);
    // Not even if the policy would allow it without an answer.
    host.now().may = |_, _, _| Some(true);
    assert_eq!(said(&gate.resume(&parent(), RUN, outward())), None);

    // And the policy never hears of a yes that nobody gave.
    host.now().may = |_, _, said_yes| Some(!said_yes);
    assert_eq!(said(&gate.resume(&parent(), RUN, outward())), None);

    host.now().may = confirmed;
    host.now().resume = true;
    assert!(gate.may_resume(&parent(), &outward()));
    let resumed = token(gate.resume(&parent(), RUN, outward()));
    let release = gate.recheck(&resumed, None);
    assert!(release(None));
    // The grant can lapse before the worker starts.
    host.now().resume = false;
    assert!(!release(None));
    host.now().resume = true;
    host.now().may = |_, _, _| Some(false);
    assert_eq!(said(&gate.resume(&parent(), RUN, outward())), Some(false));
}

#[test]
fn a_release_asks_the_policy_again_and_takes_only_its_own_gate() {
    let (gate, host) = gate(Policy::default());
    let allowed = token(gate.decide(&parent(), RUN, outward(), None));
    let release = gate.recheck(&allowed, None);
    assert!(release(None));
    assert!(release(Some(&outward())));
    let mut changed = outward();
    changed.act.rev = 3;
    assert!(!release(Some(&changed)));
    for may in [
        (|_, _, _| Some(false)) as fn(&SessionKey, &Call, bool) -> Option<bool>,
        |_, _, _| None,
    ] {
        host.now().may = may;
        assert!(!release(None));
    }
    host.now().may = |_, _, _| Some(true);
    assert!(release(None));

    let other = Gate::new(Box::new(host.clone()));
    assert_ne!(other.id(), gate.id());
    assert!(!other.recheck(&allowed, None)(None));
    // A copy of the gate is the same gate.
    assert!(gate.clone().recheck(&allowed, None)(None));
    // An answer is still one at release.
    host.now().may = confirmed;
    assert!(!release(None));
    let given = Answer::new(&parent(), RUN, &outward());
    let allowed = token(gate.decide(&parent(), RUN, outward(), Some(&given)));
    assert!(gate.recheck(&allowed, None)(None));
}

#[test]
fn a_child_needs_its_own_right_and_its_parents() {
    type May = fn(&SessionKey, &Call, bool) -> Option<bool>;
    let (gate, host) = gate(Policy::default());
    let decide = || said(&gate.decide_child(&parent(), &child(), RUN, outward()));
    assert_eq!(decide(), Some(true));
    let refusing: [(May, Option<bool>); 4] = [
        (|who, _, _| Some(who.name != "child"), Some(false)),
        (|who, _, _| Some(who.name != "parent"), Some(false)),
        // What only the person could allow is a question, and nobody is there
        // to answer a child.
        (|who, _, _| (who.name != "child").then_some(true), None),
        (|who, _, _| (who.name != "parent").then_some(true), None),
    ];
    for (may, expected) in refusing {
        host.now().may = may;
        assert_eq!(decide(), expected);
    }
}

#[test]
fn nobody_lends_a_right_to_itself_another_owner_or_a_grandchild() {
    let (gate, _) = gate(Policy {
        resume: true,
        ..Policy::default()
    });
    let refused = |parent: &SessionKey, child: &SessionKey, call: Call| {
        let decisions = [
            gate.decide_child(parent, child, RUN, call.clone()),
            gate.decide_program(parent, child, RUN, call.clone()),
            gate.resume_child(parent, child, RUN, call),
        ];
        decisions.iter().all(|one| said(one) == Some(false))
    };
    assert!(!refused(&parent(), &child(), outward()));
    assert!(!refused(&parent(), &child(), call(Kind::Read)));
    assert!(refused(&parent(), &parent(), outward()));
    assert!(refused(&parent(), &key("bob", "child"), outward()));
    assert!(refused(&parent(), &child(), call(Kind::Child)));
}

#[test]
fn a_child_goes_on_after_a_restart_only_with_a_grant_to_resume() {
    let (gate, host) = gate(Policy::default());
    let resume = || gate.resume_child(&parent(), &child(), RUN, outward());
    assert_eq!(said(&resume()), Some(false));
    host.now().resume = true;
    let allowed = token(resume());
    assert_eq!(allowed.session(), &child());
    let release = gate.recheck(&allowed, Some(&parent()));
    assert!(release(None));
    host.now().resume = false;
    assert!(!release(None));
    host.now().resume = true;
    // The grant takes the place of no permission.
    host.now().may = |who, _, _| Some(who.name != "parent");
    assert_eq!(said(&resume()), Some(false));
    assert!(!release(None));
}

#[test]
fn a_release_for_a_child_checks_both_rights_again() {
    let (gate, host) = gate(Policy::default());
    let allowed = token(gate.decide_child(&parent(), &child(), RUN, outward()));
    let release = gate.recheck(&allowed, Some(&parent()));
    assert!(release(None));
    host.now().may = |who, _, _| Some(who.name != "parent");
    assert!(!release(None));
    host.now().may = |who, _, _| Some(who.name != "child");
    assert!(!release(None));
    host.now().may = |_, _, _| Some(true);
    assert!(release(None));
    assert!(!gate.recheck(&allowed, Some(&key("bob", "parent")))(None));
}

#[test]
fn a_program_is_judged_by_its_own_rule_also_at_release() {
    let (gate, host) = gate(Policy {
        // A delegated child may not do this. A program may.
        may: |who, _, _| Some(who.name != "child"),
        ..Policy::default()
    });
    let decide = || gate.decide_program(&parent(), &child(), RUN, outward());
    let as_child = gate.decide_child(&parent(), &child(), RUN, outward());
    assert_eq!(said(&as_child), Some(false));
    let allowed = token(decide());
    let release = gate.recheck(&allowed, Some(&parent()));
    assert!(release(None));
    for program in [Some(false), None] {
        host.now().program = program;
        assert_eq!(said(&decide()), program);
        assert!(!release(None));
    }
    // The parent's rules decide as well.
    host.now().program = Some(true);
    host.now().may = |_, _, _| Some(false);
    assert_eq!(said(&decide()), Some(false));
}

#[test]
fn a_parent_lends_what_it_would_ask_about_only_under_a_standing_grant() {
    let (gate, host) = gate(Policy {
        may: |who, _, said_yes| (who.name == "child" || said_yes).then_some(true),
        ..Policy::default()
    });
    let decide = || said(&gate.decide_child(&parent(), &child(), RUN, outward()));
    assert_eq!(decide(), None);
    host.now().standing = true;
    assert_eq!(decide(), Some(true));
    // The grant stands for a yes. It does not overrule a no.
    host.now().may = |who, _, said_yes| match who.name.as_str() {
        "child" => Some(true),
        _ => said_yes.then_some(false),
    };
    assert_eq!(decide(), Some(false));
    host.now().may = |who, _, said_yes| Some(who.name == "child" || said_yes);
    assert_eq!(decide(), Some(false));
}

#[test]
fn a_host_that_says_nothing_more_grants_nothing_more() {
    let plain = Plain(|said_yes| said_yes.then_some(true));
    let (who, act) = (parent(), outward());
    assert!(!plain.in_persons_name(&who, &act));
    assert!(!plain.standing_grant(&who, &act));
    assert!(!plain.may_resume(&who, &act));
    // A program and a borrowed right have no answer of the person.
    assert_eq!(plain.may_program(&who, &act), None);
    assert_eq!(plain.may_lend(&who, &child(), &act), None);
    for answer in [Some(true), Some(false)] {
        let plain = Plain(match answer {
            Some(true) => |_| Some(true),
            _ => |_| Some(false),
        });
        assert_eq!(plain.may_program(&who, &act), answer);
        assert_eq!(plain.may_lend(&who, &child(), &act), answer);
    }
}
