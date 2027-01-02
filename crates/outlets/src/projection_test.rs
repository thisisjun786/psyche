// SPDX-License-Identifier: AGPL-3.0-only
//! The public test of a seat with its projections. A file seat in memory and
//! PostgreSQL run the same ledger and have to end at the same [`EXPECTED`] rows.
pub mod oracle;
use crate::{
    At, Owner,
    canon::{
        Address, Aspect, Basis, Contact, Decay, Ending, Event, Feeling, Growth, LifeSetting,
        Reality, Register, Rule, RuleEnded, RuleScope, Shade, Shift, SpaceEnded, SpaceEvent,
        SpaceOpened, Withdrawal,
    },
    commit::{Claimed, Committed, Proposal, Refusal, Step, StepKey},
    outlets::SourceRef,
    projection::{ProjectionStore, Section, sync},
    seat_test::Bench,
    stream::{EngineId, Scope},
};
use std::fmt::Write;

/// What stands once the talk behind most of the ledger is forgotten.
pub const EXPECTED: &str = r#"mara rules tone {"approved_at":1,"text":"Answer briefly","version":1}
mara levels mood {"amounts":[0,57600000,0,0],"at":2000,"decay":1}
mara persona preference/tests "small, tested changes"
@project:harbor rules branches {"approved_at":5,"text":null,"version":1}
@project:harbor rules commits {"approved_at":4,"text":"Write commits in English","version":2}
@contact contacts promise-1 1000
@relation:4:mara:rin levels closeness {"amounts":[864000000],"at":1000,"decay":1}
@relation:4:mara:rin address address {"name":"Rin","register":"casual"}
@space:village setting life_setting {"places":["quay \u0000"],"scale":100.0,"tide":5.004840702404788e-8}
@space:village space space {"reality":"fiction","withdrawal":"keep"}
@space:village events 00000000000000000017 {"at":1,"reality":"fiction","text":"Mara saw a heron"}
@space:room space space {"reality":"real","withdrawal":"remove_derived"}
@space:room events 00000000000000000020 {"at":1,"reality":"real","text":"The pier needs one more check"}
"#;

const TALK: &str = "talk";

/// The seat owner of a stream of the test product.
///
/// # Panics
/// On an invalid name.
pub fn stream(scope: Scope<'_>) -> Owner {
    scope.owner("app", "user").expect("a valid stream")
}

/// Commit one batch of records of Lachesis or Clotho in the name of `engine`.
///
/// # Panics
/// If the seat cannot confirm.
pub fn write(
    b: &impl Bench,
    engine: &str,
    owner: &Owner,
    key: &str,
    proposals: Vec<Proposal>,
) -> Committed {
    let step = Step {
        engine: engine.into(),
        owner: owner.clone(),
        key: StepKey(key.into()),
        basis: vec![],
        seen: None,
    };
    let Claimed::Yours(claim) = b.block(b.seat().claim(step, At(0), 1_000, 3)).unwrap() else {
        panic!("{key} is not free")
    };
    let cleanup =
        crate::commit::Claim::issue(claim.step().clone(), claim.generation(), claim.fence());
    let done = b.block(b.seat().commit(claim, proposals)).unwrap();
    if matches!(done, Committed::Refused(_)) {
        b.block(b.seat().release(cleanup)).unwrap();
    }
    done
}

fn source(id: &str) -> SourceRef {
    SourceRef {
        id: id.into(),
        revision: 1,
    }
}

fn basis(id: &str) -> Vec<Basis> {
    vec![Basis::from(&source(id))]
}

/// A change of mood, or of closeness without a shade.
fn shift(shade: Option<Shade>, steps: i8) -> Event {
    Event::Shift(Shift {
        feeling: shade.map_or(Feeling::Closeness, |_| Feeling::Mood),
        shade,
        steps,
        decay: Decay::V1,
        basis: vec![],
    })
}

fn rule(id: &str, version: u64, scope: RuleScope, text: &str) -> Event {
    Event::Rule(Rule {
        id: id.into(),
        version,
        scope,
        text: text.into(),
        basis: basis(TALK),
        held: false,
        terms: None,
    })
}

fn space_event(reality: Reality, text: &str) -> Event {
    Event::SpaceEvent(SpaceEvent {
        reality,
        withdrawal: reality.usual(),
        text: text.into(),
        matter: None,
        basis: basis("record:2"),
    })
}

/// Write the ledger, bring both views up to date on the way, forget the talk
/// and return the rows. Compare them with [`EXPECTED`].
///
/// # Panics
/// If the seat refuses a record.
pub fn ledger(
    b: &impl Bench,
    lachesis: &dyn ProjectionStore,
    clotho: &dyn ProjectionStore,
) -> String {
    for engine in EngineId::ALL {
        b.block(b.seat().start(engine.name())).unwrap();
    }
    b.put(&source(TALK));
    b.put(&source("other"));
    let from = |id: &str| vec![source(id)];
    let add = |engine: EngineId, scope: Scope<'_>, key: &str, rows: Vec<Proposal>| {
        let done = write(b, engine.name(), &stream(scope), key, rows);
        assert!(matches!(done, Committed::Written(_)), "{key}: {done:?}");
    };
    use EngineId::{Clotho, Lachesis};
    let mara = Scope::Conversation { agent: "mara" };
    let harbor = Scope::Project { project: "harbor" };
    let close = Scope::Relation {
        observer: "mara",
        target: "rin",
    };
    let village = Scope::Space { space: "village" };
    let room = Scope::Space { space: "room" };
    let commits = |version, text| rule("commits", version, RuleScope::Project, text);

    let tone = rule("tone", 1, RuleScope::Conversation, "Answer briefly");
    add(Lachesis, mara, "tone", vec![tone.proposal(At(1))]);
    let felt = vec![
        shift(Some(Shade::Low), 1).proposal(At(2_000)),
        shift(Some(Shade::Low), 1).derived(At(3_000), from(TALK)),
    ];
    add(Lachesis, mara, "mood", felt);
    let taste = Event::Growth(Growth {
        aspect: Aspect::Preference,
        topic: "tests".into(),
        text: "small, tested changes".into(),
        basis: basis(TALK),
    });
    add(Lachesis, mara, "taste", vec![taste.proposal(At(1))]);
    let first = commits(1, "Write commits in Korean").proposal(At(3));
    add(Lachesis, harbor, "commits", vec![first]);
    // The first view is filled before the rest arrives.
    let _ = snapshot(b, lachesis, clotho);
    let more = vec![
        commits(2, "Write commits in English").proposal(At(4)),
        commits(1, "A late older wording").proposal(At(5)),
        rule("branches", 1, RuleScope::Project, "One branch per fix").proposal(At(4)),
        Event::RuleEnded(RuleEnded {
            id: "branches".into(),
            version: 1,
            recipient: None,
        })
        .proposal(At(5)),
    ];
    add(Lachesis, harbor, "more", more);
    let reached = Event::Contact(Contact {
        id: "promise-1".into(),
    });
    let twice = vec![reached.proposal(At(1_000)), reached.proposal(At(2_000))];
    add(Lachesis, Scope::Contact, "reached", twice);
    let near = vec![
        shift(None, 1).proposal(At(1_000)),
        Event::Address(Address {
            name: Some("Rin".into()),
            asked: true,
            ..Address::default()
        })
        .proposal(At(1_000)),
        Event::Address(Address {
            register: Some(Register::Casual),
            ..Address::default()
        })
        .proposal(At(1_000)),
    ];
    add(Lachesis, close, "near", near);
    let opened = |reality, withdrawal| {
        Event::SpaceOpened(SpaceOpened {
            reality,
            withdrawal,
        })
        .proposal(At(1))
    };
    // PostgreSQL's own JSON type would change the number and refuse the character.
    let life = serde_json::json!({"places": ["quay \u{0}"], "scale": 1e2, "tide": 0.000_000_050_048_407_024_047_88});
    let life = Event::LifeSetting(LifeSetting { setting: life }).proposal(At(1));
    let heron = space_event(Reality::Fiction, "Mara saw a heron").proposal(At(1));
    let fiction = opened(Reality::Fiction, Withdrawal::Keep);
    add(Clotho, village, "begin", vec![life, fiction]);
    add(Clotho, village, "heron", vec![heron]);
    let advice = |text, id| space_event(Reality::Real, text).derived(At(1), from(id));
    let talks = vec![
        opened(Reality::Real, Withdrawal::RemoveDerived),
        advice("Rin is tired of the pier", TALK),
        advice("The pier needs one more check", "other"),
    ];
    add(Clotho, room, "round", talks);
    let before = snapshot(b, lachesis, clotho);
    assert!(
        before.contains("Rin is tired") && before.contains(r#""amounts":[0,115199000,0,0]"#),
        "{before}"
    );
    b.withdraw(TALK);
    snapshot(b, lachesis, clotho)
}

/// Bring both views up to date and return every row of the test's streams.
///
/// # Panics
/// If the seat or a store cannot confirm.
pub fn snapshot(
    b: &impl Bench,
    lachesis: &dyn ProjectionStore,
    clotho: &dyn ProjectionStore,
) -> String {
    use Section::{Address, Contacts, Events, Levels, Persona, Rules, Setting, Space};
    let relation = Scope::Relation {
        observer: "mara",
        target: "rin",
    };
    let streams = [
        (lachesis, Scope::Conversation { agent: "mara" }),
        (lachesis, Scope::Project { project: "harbor" }),
        (lachesis, Scope::Project { project: "other" }),
        (lachesis, Scope::Contact),
        (lachesis, relation),
        (clotho, Scope::Space { space: "village" }),
        (clotho, Scope::Space { space: "room" }),
    ];
    let mut out = String::new();
    for (store, scope) in streams {
        let owner = stream(scope);
        b.block(Box::pin(sync(b.seat(), store, &owner))).unwrap();
        for section in [
            Rules, Levels, Address, Contacts, Persona, Setting, Space, Events,
        ] {
            for (key, value) in b.block(store.rows(&owner, section)).unwrap() {
                let _ = writeln!(out, "{} {} {key} {value}", owner.agent(), section.name());
            }
        }
    }
    out
}

/// Records that a seat must refuse, by name. Returns those it let through.
///
/// # Panics
/// If the seat cannot confirm.
pub fn admitted(b: &impl Bench) -> Vec<&'static str> {
    for engine in EngineId::ALL {
        b.block(b.seat().start(engine.name())).unwrap();
    }
    b.put(&source(TALK));
    let mara = stream(Scope::Conversation { agent: "mara" });
    let harbor = stream(Scope::Project { project: "harbor" });
    let village = stream(Scope::Space { space: "village" });
    let fact = Proposal {
        kind: "fact".into(),
        at: At(1),
        body: crate::Json("{}".into()),
        made_from: vec![],
    };
    let Committed::Written(fact) = write(b, "atropos", &mara, "fact", vec![fact]) else {
        panic!("a plain record is refused")
    };
    let known = vec![source(&format!("record:{}", fact[0]))];
    let tone = rule("tone", 1, RuleScope::Conversation, "Answer briefly");
    let mood = shift(Some(Shade::Low), 1);
    let broken = Proposal {
        body: crate::Json("{}".into()),
        ..tone.proposal(At(1))
    };
    let unseen_decay = Proposal {
        body: crate::Json(r#"{"feeling":"mood","shade":"low","steps":1,"decay":2}"#.into()),
        ..mood.proposal(At(1))
    };
    let real_that_stays = Event::SpaceOpened(SpaceOpened {
        reality: Reality::Real,
        withdrawal: Withdrawal::Keep,
    });
    let kept_supposition = Event::SpaceOpened(SpaceOpened {
        reality: Reality::Hypothetical,
        withdrawal: Withdrawal::Keep,
    });
    let forgotten = Event::SpaceEnded(SpaceEnded {
        how: Ending::Forgotten,
        matter: None,
    });
    let heron = space_event(Reality::Fiction, "Mara saw a heron");
    let room = stream(Scope::Space { space: "room" });
    let fiction = Event::SpaceOpened(SpaceOpened {
        reality: Reality::Fiction,
        withdrawal: Withdrawal::Keep,
    });
    let real = Event::SpaceOpened(SpaceOpened {
        reality: Reality::Real,
        withdrawal: Withdrawal::RemoveDerived,
    });
    let supposed = Event::SpaceOpened(SpaceOpened {
        reality: Reality::Hypothetical,
        withdrawal: Withdrawal::RemoveDerived,
    });
    let plan = stream(Scope::Space { space: "plan" });
    let opened = write(b, "clotho", &plan, "opened", vec![supposed.proposal(At(1))]);
    assert!(matches!(opened, Committed::Written(_)), "{opened:?}");
    let again = vec![fiction.proposal(At(1)), fiction.proposal(At(2))];
    let begun = write(b, "clotho", &village, "opened", again);
    assert!(matches!(begun, Committed::Written(_)), "{begun:?}");
    use Refusal::{Invalid, NotAllowed};
    let cases = [
        (
            "a rule that falls with its talk",
            "lachesis",
            &mara,
            tone.derived(At(1), vec![source(TALK)]),
            NotAllowed,
        ),
        (
            "a feeling made from another engine's record",
            "lachesis",
            &mara,
            mood.derived(At(1), known.clone()),
            NotAllowed,
        ),
        (
            "an event made from another engine's record",
            "clotho",
            &village,
            heron.derived(At(1), known),
            NotAllowed,
        ),
        (
            "a rule in another engine's name",
            "clotho",
            &mara,
            tone.proposal(At(1)),
            NotAllowed,
        ),
        (
            "an agent's rule in the project stream",
            "lachesis",
            &harbor,
            tone.proposal(At(1)),
            Invalid,
        ),
        (
            "closeness without a target",
            "lachesis",
            &mara,
            shift(None, 1).proposal(At(1)),
            Invalid,
        ),
        ("a rule without words", "lachesis", &mara, broken, Invalid),
        (
            "an unknown decay rule",
            "lachesis",
            &mara,
            unseen_decay,
            Invalid,
        ),
        (
            "a real event in a fictional space",
            "clotho",
            &village,
            space_event(Reality::Real, "The pier is closed").proposal(At(1)),
            Invalid,
        ),
        (
            "a space that changes its reality",
            "clotho",
            &village,
            real.proposal(At(1)),
            NotAllowed,
        ),
        (
            "an event in a space nobody opened",
            "clotho",
            &room,
            heron.proposal(At(1)),
            Invalid,
        ),
        (
            "a supposition that becomes a real event",
            "clotho",
            &plan,
            space_event(Reality::Real, "The pier is closed").proposal(At(1)),
            Invalid,
        ),
        (
            "a supposed space that turns real",
            "clotho",
            &plan,
            real.proposal(At(1)),
            NotAllowed,
        ),
        (
            "a supposition that keeps withdrawn words",
            "clotho",
            &plan,
            kept_supposition.proposal(At(1)),
            Invalid,
        ),
        (
            "the end of a space nobody opened",
            "clotho",
            &room,
            forgotten.proposal(At(1)),
            Invalid,
        ),
        (
            "a real space that keeps withdrawn words",
            "clotho",
            &village,
            real_that_stays.proposal(At(1)),
            Invalid,
        ),
    ];
    let mut out = vec![];
    for (name, engine, owner, proposal, why) in cases {
        if write(b, engine, owner, name, vec![proposal]) != Committed::Refused(why) {
            out.push(name);
        }
    }

    // The policy may change, and events follow the last one.
    let summary = Event::SpaceEvent(SpaceEvent {
        reality: Reality::Fiction,
        withdrawal: Withdrawal::RemoveDerived,
        text: "A summary of the fair".into(),
        matter: None,
        basis: vec![],
    });
    let strict = Event::SpaceOpened(SpaceOpened {
        reality: Reality::Fiction,
        withdrawal: Withdrawal::RemoveDerived,
    });
    let rows = vec![strict.proposal(At(3)), summary.proposal(At(3))];
    let Committed::Written(last) = write(b, "clotho", &village, "policy", rows) else {
        panic!("a new policy is refused")
    };
    let heron = heron.proposal(At(4));
    if write(b, "clotho", &village, "old", vec![heron]) != Committed::Refused(Invalid) {
        out.push("an event of the former policy");
    }
    // Without any opening left, nobody can tell what the space was.
    let Committed::Written(openings) = begun else {
        unreachable!("checked above")
    };
    for seq in openings.into_iter().chain(last) {
        b.withdraw(&format!("record:{seq}"));
    }
    for (name, event) in [("as fiction", &fiction), ("as real", &real)] {
        let rows = vec![event.proposal(At(5))];
        if write(b, "clotho", &village, name, rows) != Committed::Refused(NotAllowed) {
            out.push("a forgotten space opened again");
        }
    }
    out
}
