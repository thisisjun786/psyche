// SPDX-License-Identifier: AGPL-3.0-only
//! Every small declaration of a Core, against the rules in plain words: no
//! engine is quietly left out, no part of behavior changes another, and
//! switching a village off touches nothing else.
use psys_contract::core::{
    Behavior, CheckIn, CoreDeclaration, EngineNeeds, MissedTime, Protocol, Reality, Rhythm, Space,
};
use psys_kit::{
    core::{Assembled, Refused, Switches},
    engines::{Engine, Engines, Kinds},
};
use psys_runtime::Module;
use std::collections::{BTreeMap, BTreeSet};

const ENGINES: [&str; 3] = ["atropos", "clotho", "lachesis"];

fn subset<T: Copy>(of: &[T], bits: usize) -> Vec<T> {
    let on = |(n, item): (usize, &T)| (bits >> n & 1 == 1).then_some(*item);
    of.iter().enumerate().filter_map(on).collect()
}

fn attached(names: &[&'static str]) -> Engines {
    let engine = |name: &&'static str| Engine {
        name,
        module: Module::Engine((*name).into()),
        kinds: &[Kinds::Prefix("")],
    };
    Engines::new(names.iter().map(engine).collect()).unwrap()
}

fn space(id: &str, reality: Reality) -> Space {
    Space {
        id: id.into(),
        reality,
        protocol: Protocol::Turns,
        on: true,
        withdrawal: None,
        missed_time: MissedTime::Skip,
        run: None,
        limit: None,
        models: Default::default(),
    }
}

#[test]
fn every_declaration_starts_whole_or_not_at_all() {
    let (mut started, mut refused) = (0, 0);
    // Each engine is undeclared, required or optional.
    for needs in 0..27_usize {
        let need = |n: u32| needs / 3_usize.pow(n) % 3;
        let of = |kind| {
            let own = (0..3).filter(|n| need(*n) == kind);
            own.map(|n| ENGINES[n as usize].to_owned())
                .collect::<BTreeSet<_>>()
        };
        let engines = EngineNeeds {
            required: of(1),
            optional: of(2),
        };
        let declared =
            |name: &str| engines.required.contains(name) || engines.optional.contains(name);
        for there in 0..8 {
            let there = subset(&ENGINES, there);
            // Which behavior, whether anyone checks in, and which spaces there are.
            for bits in 0..64 {
                let behavior = subset(&Behavior::ALL, bits & 7);
                let check_ins = bits >> 3 & 1 == 1;
                let spaces = subset(
                    &[("village", Reality::Fiction), ("room", Reality::Real)],
                    bits >> 4,
                );
                let core = CoreDeclaration {
                    engines: engines.clone(),
                    behavior: behavior.iter().copied().collect(),
                    rhythm: Rhythm {
                        check_ins: Vec::from_iter(check_ins.then(|| CheckIn {
                            name: "morning".into(),
                            every_hours: 24.try_into().unwrap(),
                        })),
                    },
                    spaces: spaces.iter().map(|(id, real)| space(id, *real)).collect(),
                    links: vec![],
                };
                for off in 0..1_usize << spaces.len() {
                    let ids: Vec<_> = spaces.iter().map(|(id, _)| *id).collect();
                    let off = subset(&ids, off);
                    let switches: Switches = off.iter().map(|id| ((*id).into(), false)).collect();
                    let done =
                        Assembled::new(&core, &attached(&there), &switches, &BTreeMap::new());

                    let lachesis = !behavior.is_empty() || check_ins;
                    let contradicts = (lachesis && !declared("lachesis"))
                        || (!spaces.is_empty() && !declared("clotho"));
                    // Only a world of pure fiction that is off does without Clotho.
                    let asleep = !spaces.is_empty()
                        && ids.iter().all(|id| *id == "village" && off.contains(id));
                    let needed = |name: &str| match name {
                        "clotho" if asleep => false,
                        "clotho" if !spaces.is_empty() => true,
                        "lachesis" if lachesis => true,
                        name => engines.required.contains(name),
                    };
                    let missing = ENGINES
                        .iter()
                        .find(|name| needed(name) && !there.contains(name));
                    let case = format!("{core:?} with {there:?}, off {off:?}");
                    match done {
                        Err(Refused::Invalid(_)) => {
                            refused += 1;
                            assert!(contradicts, "{case}");
                        }
                        Err(Refused::Missing(name)) => {
                            refused += 1;
                            assert!(!contradicts && missing.is_some(), "{case}");
                            assert!(needed(&name) && !there.contains(&name.as_str()), "{case}");
                        }
                        Err(other) => panic!("{other}: {case}"),
                        Ok(core) => {
                            started += 1;
                            assert!(!contradicts && missing.is_none(), "{case}");
                            // Whatever is attached and declared is needed from here on.
                            let own: BTreeSet<_> = core.needed().collect();
                            let whole = |name: &&str| {
                                declared(name)
                                    && there.contains(name)
                                    && !(*name == "clotho" && asleep)
                            };
                            let whole: BTreeSet<_> = ENGINES.into_iter().filter(whole).collect();
                            assert_eq!(own, whole, "{case}");
                            // Each part follows its own word and no other.
                            let on = |part| behavior.contains(&part);
                            let parts = core.parts();
                            assert_eq!(parts.rules, on(Behavior::RulesAndIntervention));
                            assert_eq!(parts.growth, on(Behavior::SelfPreferenceAndGrowth));
                            assert_eq!(parts.feelings, on(Behavior::MoodAndCloseness));
                            let open: Vec<_> = core.open_spaces().map(|s| s.id.as_str()).collect();
                            let awake = ids.iter().filter(|id| !off.contains(id));
                            assert!(open.iter().eq(awake), "{case}");
                        }
                    }
                }
            }
        }
    }
    assert!(started > 1_000 && refused > 1_000, "{started} {refused}");
}
