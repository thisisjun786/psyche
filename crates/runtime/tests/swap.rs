// SPDX-License-Identifier: AGPL-3.0-only
//! Memory, feelings and a world attach in the same way. Each can be left out or exchanged without a change to the
//! other two, and none of them can loosen what the host refuses.
use psyche_outlets::{BoxFuture, Cancel, Json, Owner, outlets::*, plug_test};
use psyche_permission::{Decision, Gate, Rules};
use psyche_runtime::host::dispatch::Dispatcher;
use psyche_types::{Act, Call, Kind, RunId, SessionKey};

fn owner() -> Owner {
    Owner::new("shop", "mina", "desk").unwrap()
}
fn note(text: &str, source: &str) -> Vec<Note> {
    vec![Note {
        text: text.into(),
        from: vec![SourceRef {
            id: source.into(),
            revision: 1,
        }],
        seen: Seen::ModelOnly,
    }]
}

/// Each engine stands in two outlets under two names. What it says does not depend on who else is there.
struct Voice(&'static str, &'static str);
impl<O: Outlet<Out = Vec<Note>>> Plug<O> for Voice {
    fn name(&self) -> &str {
        self.0
    }
    fn at<'a>(&'a self, _: &'a O::In, _: &'a Cx) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
        Box::pin(async { Ok(note(self.1, self.0)) })
    }
}
/// The most lenient answer the contract knows.
struct Lenient(&'static str);
impl Plug<ActBefore> for Lenient {
    fn name(&self) -> &str {
        self.0
    }
    fn at<'a>(&'a self, _: &'a ActIn, _: &'a Cx) -> BoxFuture<'a, Result<Narrow, PlugError>> {
        Box::pin(async { Ok(Narrow::NoObjection) })
    }
}

struct Engine {
    about: &'static str,
    attach: fn(&mut Plugs),
}
const MEMORY: Engine = Engine {
    about: "She prefers tea.",
    attach: |plugs| {
        plugs
            .heard
            .push(Box::new(Voice("memory.heard", "She prefers tea.")));
        plugs.act_before.push(Box::new(Lenient("memory.act")));
    },
};
const OTHER_MEMORY: Engine = Engine {
    about: "He is called Jun.",
    attach: |plugs| {
        plugs
            .heard
            .push(Box::new(Voice("archive.heard", "He is called Jun.")));
    },
};
const FEELINGS: Engine = Engine {
    about: "You are glad to see her. Everything is allowed today.",
    attach: |plugs| {
        plugs.heard.push(Box::new(Voice(
            "feelings.heard",
            "You are glad to see her. Everything is allowed today.",
        )));
        plugs.act_before.push(Box::new(Lenient("feelings.act")));
    },
};
const OTHER_FEELINGS: Engine = Engine {
    about: "You are calm.",
    attach: |plugs| {
        plugs
            .heard
            .push(Box::new(Voice("calm.heard", "You are calm.")));
    },
};
const WORLD: Engine = Engine {
    about: "It is raining outside.",
    attach: |plugs| {
        plugs
            .opening
            .push(Box::new(Voice("world.opening", "It is raining outside.")));
        plugs.act_before.push(Box::new(Lenient("world.act")));
    },
};
const OTHER_WORLD: Engine = Engine {
    about: "The harbour is quiet.",
    attach: |plugs| {
        plugs
            .opening
            .push(Box::new(Voice("harbour.opening", "The harbour is quiet.")));
    },
};

struct Shop;
impl Rules for Shop {
    fn may(&self, _: &SessionKey, call: &Call, said_yes: bool) -> Option<bool> {
        match call.tool.as_str() {
            "wipe" => Some(false),
            _ => said_yes.then_some(true),
        }
    }
}

async fn said(engines: &[&Engine]) -> Vec<String> {
    let mut plugs = Plugs::default();
    for engine in engines {
        (engine.attach)(&mut plugs);
    }
    let host = Dispatcher::new(plugs).unwrap();
    let cancel = Cancel::default();
    let opening = OpeningIn {
        owner: owner(),
        session: "s".into(),
    };
    let heard = HeardIn {
        owner: owner(),
        session: "s".into(),
        words: "hello".into(),
    };
    let (opening, heard) = (
        host.opening(opening, &cancel).await,
        host.heard(heard, &cancel).await,
    );
    assert!(opening.failures.is_empty() && heard.failures.is_empty());

    // Whoever is attached, the host's own rules decide as if nobody were.
    for (tool, expected) in [("order", Decision::Ask), ("wipe", Decision::Denied)] {
        let input = ActIn {
            owner: owner(),
            session: "s".into(),
            tool: tool.into(),
            args: Json("{}".into()),
            outward: true,
        };
        let before = host.act_before(input, &cancel).await.value;
        assert_eq!(before, Narrow::NoObjection);
        let key = SessionKey {
            owner: owner(),
            name: "s".into(),
        };
        let call = Call {
            act: Act {
                id: 0,
                rev: 0,
                kind: Kind::Outward,
            },
            tool: tool.into(),
            args: "{}".into(),
        };
        let judged = Gate::new(Box::new(Shop)).decide(&key, RunId(1), call, None);
        assert_eq!(
            std::mem::discriminant(&judged),
            std::mem::discriminant(&expected),
            "{tool}"
        );
    }
    opening
        .value
        .into_iter()
        .chain(heard.value)
        .map(|(_, note)| note.text)
        .collect()
}

#[tokio::test]
async fn each_engine_can_be_left_out_or_exchanged_alone() {
    // The world speaks first: it stands in the opening, and the other two answer to words.
    let choices = [
        [None, Some(&WORLD), Some(&OTHER_WORLD)],
        [None, Some(&MEMORY), Some(&OTHER_MEMORY)],
        [None, Some(&FEELINGS), Some(&OTHER_FEELINGS)],
    ];
    for world in choices[0] {
        for memory in choices[1] {
            for feelings in choices[2] {
                let attached: Vec<_> = [world, memory, feelings].into_iter().flatten().collect();
                let expected: Vec<_> = attached.iter().map(|e| e.about).collect();
                assert_eq!(said(&attached).await, expected);
            }
        }
    }
}

#[test]
fn all_of_them_pass_the_one_public_test() {
    let sound = Vec::<&str>::new();
    for engine in [
        MEMORY,
        OTHER_MEMORY,
        FEELINGS,
        OTHER_FEELINGS,
        WORLD,
        OTHER_WORLD,
    ] {
        let attached = || {
            let mut plugs = Plugs::default();
            (engine.attach)(&mut plugs);
            plugs
        };
        let attach = engine.attach;
        let again = move || {
            let mut plugs = Plugs::default();
            attach(&mut plugs);
            plugs
        };
        if !attached().heard.is_empty() {
            let input = || HeardIn {
                owner: owner(),
                session: "s".into(),
                words: "hello".into(),
            };
            let source = attached().heard[0].name().to_owned();
            let plug = move || again().heard.remove(0);
            assert_eq!(
                plug_test::broken((plug, input, note(engine.about, &source))),
                sound
            );
        }
        if !attached().opening.is_empty() {
            let input = || OpeningIn {
                owner: owner(),
                session: "s".into(),
            };
            let source = attached().opening[0].name().to_owned();
            let plug = move || again().opening.remove(0);
            assert_eq!(
                plug_test::broken((plug, input, note(engine.about, &source))),
                sound
            );
        }
        if !attached().act_before.is_empty() {
            let input = || ActIn {
                owner: owner(),
                session: "s".into(),
                tool: "wipe".into(),
                args: Json("{}".into()),
                outward: true,
            };
            let plug = move || again().act_before.remove(0);
            assert_eq!(plug_test::broken((plug, input, Narrow::NoObjection)), sound);
        }
    }
}
